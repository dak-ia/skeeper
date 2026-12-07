use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use super::redraw::RedrawEvent;
use super::stream::{SizeQuery, StreamState};
use super::{ClientEvent, ClientHandle, Foreground, Output, PTY_BUF_SIZE};

/// PTYの出力を読むthreadが使うもの
pub(super) struct PtyReader {
    pub(super) active_clients: Arc<Mutex<HashMap<u32, ClientHandle>>>,
    pub(super) output: Output,
    pub(super) redraw_tx: mpsc::Sender<RedrawEvent>,
    /// 最後に入力したclientのpid。問い合わせを受け取るclientを決める
    pub(super) last_stdin: &'static AtomicU32,
    pub(super) answer_size: Box<dyn FnMut(SizeQuery) + Send>,
    pub(super) foreground: Foreground,
}

/// ptyのstdoutを読み続けるバックグラウンドスレッド。状態の更新と全clientへのfanoutを担う
#[allow(clippy::needless_pass_by_value)] // スレッド生存期間 = 所有期間として意図的
pub(super) fn pty_reader_loop(mut reader: Box<dyn Read + Send>, mut ctx: PtyReader) {
    let mut buf = [0u8; PTY_BUF_SIZE];
    let mut pinned = None;
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                // attachの登録と同じロックの中でfanoutするので、生出力の位置とlive chunkがずれない
                let foreground = (ctx.foreground)();
                let mut out = ctx.output.lock().unwrap();
                out.set_foreground(foreground);
                let screen_cleared = out.feed(&buf[..n]);
                let size_queries = out.take_size_queries();
                let mut guard = ctx.active_clients.lock().unwrap();
                fan_out(
                    &out,
                    &mut guard,
                    &buf[..n],
                    ctx.last_stdin.load(Ordering::Acquire),
                    &mut pinned,
                );
                drop(guard);
                drop(out);
                for query in size_queries {
                    (ctx.answer_size)(query);
                }
                let _ = ctx.redraw_tx.send(RedrawEvent::Output { screen_cleared });
            }
        }
    }
}

/// サーバが代わりにPTYへ返す応答
pub(super) fn size_answer(query: SizeQuery, cols: u16, rows: u16) -> Vec<u8> {
    let kind = match query {
        SizeQuery::TextArea => 8,
        SizeQuery::Screen => 9,
    };
    format!("\x1b[{kind};{rows};{cols}t").into_bytes()
}

/// 途中のtmux passthroughと、その始まりを受け取ったclient
#[derive(Debug, Clone, Copy)]
pub(super) struct PinnedTarget {
    start: u64,
    /// 始まりを持つclientがいなければNone
    pid: Option<u32>,
}

/// 問い合わせを受け取るclient。最後に入力したclient、いなければ最後にattachしたclient
pub(super) fn query_target(
    clients: &HashMap<u32, ClientHandle>,
    last_stdin: u32,
    excluded: &[u32],
) -> Option<u32> {
    let usable =
        |pid: &u32, h: &ClientHandle| !excluded.contains(pid) && !h.kicked.load(Ordering::Acquire);
    if let Some(h) = clients.get(&last_stdin)
        && usable(&last_stdin, h)
    {
        return Some(last_stdin);
    }
    clients
        .iter()
        .filter(|(pid, h)| usable(pid, h))
        .max_by_key(|(_, h)| h.attach_id)
        .map(|(pid, _)| *pid)
}

/// 最新の`chunk`(`out`へfeed済み)を配る。問い合わせは1つのclientにだけ届け、応答が1つになるようにする
pub(super) fn fan_out(
    out: &StreamState,
    clients: &mut HashMap<u32, ClientHandle>,
    chunk: &[u8],
    last_stdin: u32,
    pinned: &mut Option<PinnedTarget>,
) {
    if clients.is_empty() {
        *pinned = None;
        return;
    }
    let end = out.end();
    let start = end - chunk.len() as u64;
    let may_strip = out.may_need_stripping(chunk);
    let shared_raw = (!may_strip).then(|| Arc::new(chunk.to_vec()));
    // passthroughの始まりは問い合わせを受け取るclientにしか送っていないので、終わるまで同じclientに送る
    let open_passthrough = may_strip.then(|| out.passthrough_open_at(start)).flatten();
    let pinned_now = pinned.filter(|p| Some(p.start) == open_passthrough);
    let holder = pinned_now.and_then(|p| p.pid).filter(|pid| {
        clients
            .get(pid)
            .is_some_and(|h| !h.kicked.load(Ordering::Acquire))
    });
    // RawLogはchunkより大きいので続きは取れる前提で、取れなければchunkだけで除く
    let raw_for_target = || {
        Arc::new(
            out.since_for_target(start)
                .unwrap_or_else(|| StreamState::clean_for_target(chunk)),
        )
    };

    // Full=slow client(kickedで切断、後始末はそのclientのthreadが行う)、Disconnected=attached_loop終了
    let mut failed: Vec<u32> = Vec::new();
    let mut gone: Vec<(u32, u64)> = Vec::new();
    let mut send = |pid: u32, handle: &ClientHandle, data: &Arc<Vec<u8>>| -> bool {
        let event = ClientEvent::PtyChunk {
            data: Arc::clone(data),
            end,
        };
        match handle.event_tx.try_send(event) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                handle.kicked.store(true, Ordering::Release);
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                gone.push((pid, handle.attach_id));
                false
            }
        }
    };

    let mut target = None;
    // 途中のpassthroughの残りを生で受け取れるのは、始まりを持つclientだけ
    if let Some(pid) = holder {
        let data = shared_raw.clone().unwrap_or_else(raw_for_target);
        if send(pid, &clients[&pid], &data) {
            target = Some(pid);
        } else {
            failed.push(pid);
        }
    }
    let headless = pinned_now.is_some() && target.is_none();
    let for_target = if headless {
        out.since_for_target_without_passthrough_head(start)
            .map(Arc::new)
    } else {
        Some(shared_raw.clone().unwrap_or_else(raw_for_target))
    };
    if target.is_none()
        && let Some(data) = for_target
    {
        target = loop {
            let Some(pid) = query_target(clients, last_stdin, &failed) else {
                break None;
            };
            if send(pid, &clients[&pid], &data) {
                break Some(pid);
            }
            failed.push(pid);
        };
    }
    let open_at_end = may_strip.then(|| out.passthrough_open_at(end)).flatten();
    *pinned = open_at_end.map(|start| PinnedTarget { start, pid: target });
    let mut for_others: Option<Arc<Vec<u8>>> = None;
    for (pid, handle) in clients.iter() {
        if Some(*pid) == target || failed.contains(pid) {
            continue;
        }
        let data = for_others.get_or_insert_with(|| {
            shared_raw.clone().unwrap_or_else(|| {
                Arc::new(
                    out.since(start)
                        .unwrap_or_else(|| out.clean_for_others(chunk)),
                )
            })
        });
        send(*pid, handle, data);
    }
    // 同一pidで新規attachが割り込むと別slot所有者を誤削除するのでattach_idで判定
    for (pid, expected_aid) in gone {
        if clients.get(&pid).map(|h| h.attach_id) == Some(expected_aid) {
            clients.remove(&pid);
        }
    }
}

#[cfg(test)]
#[path = "pty_io_tests.rs"]
mod tests;
