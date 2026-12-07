use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;
use time::OffsetDateTime;

use crate::ipc::{self, ClientMsg, ServerMsg};
use crate::session;

use super::guards::AttachStateGuard;
use super::redraw::{RedrawEvent, needs_forced_redraw};
use super::stream::Replay;
use super::{
    ATTACH_ID_COUNTER, ClientEvent, ClientHandle, HANDSHAKE_READ_TIMEOUT, HandleOutcome,
    LAST_STDIN_CLIENT, POLL_INTERVAL, PTY_BUF_SIZE, SOCKET_WRITE_TIMEOUT, SessionShared,
    TERM_REQUESTED, reaggregate,
};

const MAX_CATCHUP_REGISTER_BYTES: usize = 256 * 1024;
/// 再生中に生出力の保持分より多く出力された場合に、再生をやり直す回数の上限
const MAX_REPLAY_ROUNDS: u32 = 5;

/// fanoutに登録した後で送る差分の目安。多く送るとその間にqueueがあふれやすい
fn catchup_register_bytes() -> usize {
    (super::attach_buffer_capacity() * PTY_BUF_SIZE / 4)
        .clamp(PTY_BUF_SIZE, MAX_CATCHUP_REGISTER_BYTES)
}

#[allow(clippy::too_many_lines)]
pub(super) fn handle_client(stream: UnixStream, shared: &SessionShared) -> Result<HandleOutcome> {
    // shutdown_handleはMutex外からshutdownする用の独立clone(join deadlock回避)
    let mut read_stream = stream.try_clone()?;
    let shutdown_handle = stream.try_clone()?;
    stream.set_write_timeout(Some(SOCKET_WRITE_TIMEOUT))?;
    let write_stream = Arc::new(Mutex::new(stream));

    // ---- ここからhandshake ----
    read_stream.set_nonblocking(false)?;
    read_stream.set_read_timeout(Some(HANDSHAKE_READ_TIMEOUT))?;

    let Ok(hello) = ipc::read_client_msg(&mut read_stream) else {
        let _ = shutdown_handle.shutdown(Shutdown::Both);
        return Ok(HandleOutcome::Disconnected);
    };

    // プロトコル違反(最初のメッセージがHelloではない)は無言でshutdownする
    let ClientMsg::Hello {
        client_pid,
        cols,
        rows,
        tty,
        ssh_connection,
        resume,
    } = hello
    else {
        let _ = shutdown_handle.shutdown(Shutdown::Both);
        return Ok(HandleOutcome::Disconnected);
    };

    // ---- 順序の要: HelloOkを送信してからactive_clientsに登録する ----
    //   ・HelloOk送信失敗ならmeta/active_clientsは触らずreturn(状態リーク無し)
    let (session_id, name) = {
        let m = shared.meta.lock().unwrap();
        (m.id, m.name.clone())
    };
    if ipc::write_server_msg(
        &mut *write_stream.lock().unwrap(),
        &ServerMsg::HelloOk { session_id, name },
    )
    .is_err()
    {
        let _ = shutdown_handle.shutdown(Shutdown::Both);
        return Ok(HandleOutcome::Disconnected);
    }

    let should_detach = Arc::new(AtomicBool::new(false));
    let kicked = Arc::new(AtomicBool::new(false));
    // client読み取り・pty出力の両方をこのchannelに集めてattached_loopで処理する。
    // slow client検出のためbounded sync_channel(fullでtry_send失敗→切断経路)
    let (event_tx, event_rx) = mpsc::sync_channel::<ClientEvent>(super::attach_buffer_capacity());
    // このattach一意のid。cleanup時にslot所有者かどうかの判定に使う(pid再利用/同一pid再attach対策)
    let attach_id = ATTACH_ID_COUNTER.fetch_add(1, Ordering::AcqRel);
    let handle = ClientHandle {
        attach_id,
        cols,
        rows,
        should_detach: Arc::clone(&should_detach),
        kicked: Arc::clone(&kicked),
        event_tx,
    };

    // ---- 再生 → 差分の追いかけ → 登録 ----
    // 登録してから大きな再生を送ると、送っている間にqueueがあふれて切られる
    let resume_from = resume
        .filter(|r| r.session_id == session_id)
        .map(|r| r.offset);
    let Some(registered) = replay_and_register(
        &write_stream,
        shared,
        resume_from,
        handle,
        client_pid,
        tty,
        ssh_connection,
    ) else {
        let _ = shutdown_handle.shutdown(Shutdown::Both);
        return Ok(HandleOutcome::Disconnected);
    };
    let mut attach_guard = AttachStateGuard {
        client_pid,
        attach_id,
        active_clients: &shared.active_clients,
        meta: &shared.meta,
        meta_path: &shared.meta_path,
        sizer: Some(&shared.sizer),
        armed: true,
    };

    // 登録後に届いたlive chunkはevent_rxに積まれているので、最後の差分とReplayEndを先に送れば順序が保たれる
    {
        let mut w = write_stream.lock().unwrap();
        let sent = send_frames(&mut w, &registered.final_diff).and_then(|()| {
            ipc::write_server_msg(
                &mut *w,
                &ServerMsg::ReplayEnd {
                    offset: registered.end_offset,
                },
            )
        });
        if sent.is_err() {
            drop(w);
            let _ = shutdown_handle.shutdown(Shutdown::Both);
            return Ok(HandleOutcome::Disconnected);
        }
    }
    if needs_forced_redraw(
        registered.in_alt,
        registered.size_before,
        registered.size_after,
    ) {
        let _ = shared.redraw_tx.send(RedrawEvent::Request);
    }

    // ---- attach中の読み取りは別スレッド、attached_loopがeventを一元処理する ----
    read_stream.set_read_timeout(None)?;
    let reader_tx = registered.reader_tx;
    let reader_handle = thread::spawn(move || {
        let mut r = read_stream;
        loop {
            match ipc::read_client_msg(&mut r) {
                Ok(m) => {
                    if reader_tx.send(ClientEvent::ClientMsg(Ok(m))).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = reader_tx.send(ClientEvent::ClientMsg(Err(e)));
                    break;
                }
            }
        }
    });

    let outcome = attached_loop(
        shared,
        &write_stream,
        &event_rx,
        &should_detach,
        &kicked,
        client_pid,
    );

    // ---- 順序の要: 先にactive_clientsから外してpty_readerのfanout先を絞る ----
    attach_guard.disarm();
    let is_still_current = {
        let mut acl = shared.active_clients.lock().unwrap();
        let owned = matches!(acl.get(&client_pid), Some(h) if h.attach_id == attach_id);
        if owned {
            acl.remove(&client_pid);
            reaggregate(&acl, &shared.sizer);
        }
        owned
    };
    if is_still_current {
        let mut m = shared.meta.lock().unwrap();
        m.attached_clients.retain(|c| c.pid != client_pid);
        let _ = session::write_meta_atomic(&shared.meta_path, &m);
    }

    // ---- 最後にDetachAck / SessionEndedを送る(絶対に最後のメッセージになる) ----
    let final_msg = match outcome {
        HandleOutcome::Detached => Some(ServerMsg::DetachAck),
        HandleOutcome::ChildExited => Some(ServerMsg::SessionEnded {
            exit_status: *shared.child_status.lock().unwrap(),
        }),
        HandleOutcome::Disconnected => None,
    };
    if let Some(msg) = final_msg {
        let _ = ipc::write_server_msg(&mut *write_stream.lock().unwrap(), &msg);
    }

    // Mutex外からshutdownして、reader threadを起こす(joinがdeadlockしない)
    let _ = shutdown_handle.shutdown(Shutdown::Both);
    let _ = reader_handle.join();

    Ok(outcome)
}

/// fanoutに登録した時点の情報
struct Registered {
    /// 登録時点までの未送信分
    final_diff: Vec<u8>,
    end_offset: u64,
    in_alt: bool,
    size_before: (u16, u16),
    size_after: (u16, u16),
    reader_tx: mpsc::SyncSender<ClientEvent>,
}

/// 再生を送り、差分を追いかけて十分小さくなったらfanoutに登録する。送信に失敗したらNone
fn replay_and_register(
    write_stream: &Mutex<UnixStream>,
    shared: &SessionShared,
    resume_from: Option<u64>,
    handle: ClientHandle,
    client_pid: u32,
    tty: Option<String>,
    ssh_connection: Option<String>,
) -> Option<Registered> {
    let catchup_limit = catchup_register_bytes();
    let foreground = (shared.foreground)();
    let mut replay = {
        let mut out = shared.output.lock().unwrap();
        out.set_foreground(foreground);
        out.replay_for(resume_from)
    };
    for _ in 0..MAX_REPLAY_ROUNDS {
        send_replay(write_stream, &replay).ok()?;
        let mut sent = replay.offset;
        loop {
            let out = shared.output.lock().unwrap();
            let Some(diff) = out.since(sent) else {
                // 送っている間に保持分より多く出力された。全体を送り直す
                replay = out.replay_for(None);
                break;
            };
            if diff.len() > catchup_limit {
                sent = out.end();
                drop(out);
                send_frames(&mut write_stream.lock().unwrap(), &diff).ok()?;
                continue;
            }
            let end_offset = out.end();
            let in_alt = out.in_alt_screen();
            let reader_tx = handle.event_tx.clone();
            let mut acl = shared.active_clients.lock().unwrap();
            if let Some(old) = acl.remove(&client_pid) {
                old.should_detach.store(true, Ordering::Release);
            }
            acl.insert(client_pid, handle);
            drop(out);
            let (size_before, size_after) = reaggregate(&acl, &shared.sizer);
            let mut m = shared.meta.lock().unwrap();
            m.attached_clients.retain(|c| c.pid != client_pid);
            let attached_at = OffsetDateTime::now_utc();
            m.last_attached_at = Some(attached_at);
            m.attached_clients.push(session::ClientInfo {
                pid: client_pid,
                tty,
                ssh_connection,
                attached_at,
            });
            let _ = session::write_meta_atomic(&shared.meta_path, &m);
            return Some(Registered {
                final_diff: diff,
                end_offset,
                in_alt,
                size_before,
                size_after,
                reader_tx,
            });
        }
    }
    None
}

fn send_replay(write_stream: &Mutex<UnixStream>, replay: &Replay) -> io::Result<()> {
    let mut w = write_stream.lock().unwrap();
    ipc::write_server_msg(&mut *w, &ServerMsg::ReplayStart { full: replay.full })?;
    send_frames(&mut w, &replay.data)
}

fn send_frames(w: &mut UnixStream, data: &[u8]) -> io::Result<()> {
    for frame in ipc::replay_frames(data) {
        ipc::write_server_msg(w, &ServerMsg::Stdout(frame.to_vec()))?;
    }
    Ok(())
}

/// attach中のイベントdispatch。event_rxからClientMsg / PtyChunkを受けて処理する。
/// 最終メッセージ送信・active_clients解除はここではやらない
/// (handle_client側で「先に登録解除→最後にDetachAck/SessionEnded」の順序を守るため)
fn attached_loop(
    shared: &SessionShared,
    write_stream: &Arc<Mutex<UnixStream>>,
    event_rx: &mpsc::Receiver<ClientEvent>,
    should_detach: &AtomicBool,
    kicked: &AtomicBool,
    self_pid: u32,
) -> HandleOutcome {
    loop {
        if shared.child_exited.load(Ordering::Acquire) || TERM_REQUESTED.load(Ordering::Acquire) {
            return HandleOutcome::ChildExited;
        }
        if kicked.load(Ordering::Acquire) {
            return HandleOutcome::Disconnected;
        }
        // 制御ソケット経由のdetach要求。ここでフラグを消費して次周に持ち越さない
        if should_detach.swap(false, Ordering::AcqRel) {
            return HandleOutcome::Detached;
        }

        match event_rx.recv_timeout(POLL_INTERVAL) {
            Ok(ClientEvent::ClientMsg(Ok(ClientMsg::Stdin(bytes)))) => {
                LAST_STDIN_CLIENT.store(self_pid, Ordering::Release);
                let mut w = shared.writer.lock().unwrap();
                if w.write_all(&bytes).is_err() {
                    return HandleOutcome::Disconnected;
                }
                let _ = w.flush();
            }
            Ok(ClientEvent::ClientMsg(Ok(ClientMsg::Resize { cols, rows }))) => {
                handle_resize(shared, self_pid, cols, rows);
            }
            Ok(ClientEvent::ClientMsg(Ok(ClientMsg::Detach))) => {
                return HandleOutcome::Detached;
            }
            Ok(ClientEvent::PtyChunk { data, end }) => {
                // 遅延は当該clientだけに影響(bounded sync_channelで他clientやpty_readerに波及しない)
                let mut w = write_stream.lock().unwrap();
                let msg = ServerMsg::Output {
                    data: (*data).clone(),
                    end,
                };
                if ipc::write_server_msg(&mut *w, &msg).is_err() {
                    return HandleOutcome::Disconnected;
                }
            }
            Ok(ClientEvent::SwitchToRequested(target_socket_path)) => {
                // clientに送出後にDetachedで抜ける(client側でSwitchTo受信→再attach)
                let mut w = write_stream.lock().unwrap();
                let _ = ipc::write_server_msg(&mut *w, &ServerMsg::SwitchTo { target_socket_path });
                return HandleOutcome::Detached;
            }
            Ok(ClientEvent::ClientMsg(Err(_))) | Err(RecvTimeoutError::Disconnected) => {
                return HandleOutcome::Disconnected;
            }
            // handshake後の予期しないHelloとタイムアウトは同じ扱い:
            // ループ先頭の子プロセス終了/detachチェックへ戻るだけ
            Ok(ClientEvent::ClientMsg(Ok(ClientMsg::Hello { .. })))
            | Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// 最小サイズが変わらず代替画面中なら、resizeしたこのclientのために描き直させる
fn handle_resize(shared: &SessionShared, self_pid: u32, cols: u16, rows: u16) {
    let in_alt = shared.output.lock().unwrap().in_alt_screen();
    let mut acl = shared.active_clients.lock().unwrap();
    let Some(h) = acl.get_mut(&self_pid) else {
        return;
    };
    let changed = (h.cols, h.rows) != (cols, rows);
    h.cols = cols;
    h.rows = rows;
    let (before, after) = reaggregate(&acl, &shared.sizer);
    drop(acl);
    if changed && needs_forced_redraw(in_alt, before, after) {
        let _ = shared.redraw_tx.send(RedrawEvent::Request);
    }
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod tests;
