pub(super) use crate::vt_mode::SizeQuery;
use crate::vt_mode::{BEL, CAN, ESC, HistoryOp, ModeTracker, SUB};

use super::history::{History, RawLog};
use super::vt_filter::{
    Allow, C1_LEAD, PASSTHROUGH_OPENER, ST, keep_allowed, may_change, open_sequence_tail,
    passthrough_rest_scan, sequence_kind_of, string_end, strip_in_band_resize_enables,
    strip_server_answered,
};

/// 途中になっているsequenceを探す範囲。kittyの画像は4096bytesずつ分けて送られるので、それより十分長くする
const OPEN_SEQUENCE_LOOKBACK: usize = 64 * 1024;
/// 覚えておく文字列の数。chunkをまたぐ文字列はkittyの画像では毎chunk積まれるので、古い位置からの再接続にも足りる数にする
const KEPT_STRINGS: usize = 256;

/// PTY出力から作るサーバ側の状態。fanoutとattachの登録が同じロックの中で行われるよう1つにまとめる
#[derive(Debug)]
pub(super) struct StreamState {
    tracker: ModeTracker,
    history: History,
    raw: RawLog,
    /// 最新のchunkの直前で、出力がescape sequence(UTF-8で書いたC1を含む)の途中だったか
    open_before_chunk: bool,
    /// 最新のchunkの末尾で、出力がescape sequenceの途中か
    open_after_chunk: bool,
    /// 最近始まった文字列。探す範囲より長くなっても続きを正しく扱うため、始まりで判断しておく
    strings: Vec<LongString>,
}

#[derive(Debug, Clone, Copy)]
struct LongString {
    /// 生出力での始まりの位置
    start: u64,
    /// 終わりを含むchunkの末尾と、文字列が終わった後の位置。まだ続いていればNone
    ended: Option<(u64, u64)>,
    kind: StringKind,
    /// 問い合わせを受け取らないclientに送ってよいものか
    keep: bool,
    /// passthroughで、これまでの出力が重ねる前のESCで終わっているか
    esc_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringKind {
    /// BELでも終わる
    Osc,
    Other,
    /// tmuxのpassthrough。終わるまで問い合わせを受け取らないclientには送らない
    Passthrough,
}

impl LongString {
    /// `chunk`の中で終わる位置(`chunk`の先頭から)。直前のESCで終わっていたなら-1にあたる位置を0とする
    fn end_in(&mut self, chunk: &[u8]) -> Option<(usize, bool)> {
        match self.kind {
            StringKind::Osc => string_end(chunk, true).map(|e| (e, false)),
            StringKind::Other => string_end(chunk, false).map(|e| (e, false)),
            StringKind::Passthrough => {
                let pending = self.esc_pending;
                let mut data = Vec::with_capacity(chunk.len() + 1);
                if pending {
                    data.push(ESC);
                }
                data.extend_from_slice(chunk);
                match passthrough_rest_scan(&data) {
                    Ok(e) => Some((e, pending)),
                    Err(p) => {
                        self.esc_pending = p;
                        None
                    }
                }
            }
        }
    }
}

/// attach時にclientへ最初に送る内容
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Replay {
    /// trueなら履歴全体の再生。falseなら受信済み位置からの続き
    pub(super) full: bool,
    pub(super) data: Vec<u8>,
    /// `data`を受け取った後のclientが生出力のどこまで持っているか
    pub(super) offset: u64,
}

impl StreamState {
    pub(super) fn new(history: History, raw: RawLog) -> Self {
        Self {
            tracker: ModeTracker::new(),
            history,
            raw,
            open_before_chunk: false,
            open_after_chunk: false,
            strings: Vec::new(),
        }
    }

    fn unended_string(&mut self) -> Option<&mut LongString> {
        self.strings.last_mut().filter(|s| s.ended.is_none())
    }

    fn update_strings(&mut self, chunk: &[u8]) {
        let end = self.raw.end();
        let chunk_start = end - chunk.len() as u64;
        // 文字列の中身は外側のsequenceと区別がつかないので、続いている文字列の終わりはchunkを順に読んで探す
        if let Some(s) = self.unended_string() {
            let Some((e, esc_before)) = s.end_in(chunk) else {
                return;
            };
            s.ended = Some((end, chunk_start + e as u64 - u64::from(esc_before)));
        }
        if !chunk.iter().any(|b| matches!(*b, ESC | C1_LEAD)) {
            return;
        }
        let mut open = self.open_sequence_before(end);
        if open.is_empty() {
            // 1つのchunkが探す範囲より長くても、そのchunkで始まった文字列は見つける
            open = open_sequence_tail(chunk).to_vec();
        }
        let kind = sequence_kind_of(&open);
        let start = end - open.len() as u64;
        if !matches!(kind, Some(b']' | b'P' | b'_' | b'^' | b'X' | b'k'))
            || self.strings.last().is_some_and(|s| s.start >= start)
        {
            return;
        }
        let (kind, esc_pending) = if open.starts_with(PASSTHROUGH_OPENER) {
            let rest = &open[PASSTHROUGH_OPENER.len()..];
            (
                StringKind::Passthrough,
                passthrough_rest_scan(rest) == Err(true),
            )
        } else if kind == Some(b']') {
            (StringKind::Osc, false)
        } else {
            (StringKind::Other, false)
        };
        let mut ended = open.clone();
        ended.extend_from_slice(if kind == StringKind::Osc { b"\x07" } else { ST });
        self.strings.push(LongString {
            start,
            ended: None,
            kind,
            keep: kind != StringKind::Passthrough
                && !keep_allowed(&ended, Allow::DisplayAndInput { focus_on: true }).is_empty(),
            esc_pending,
        });
        if self.strings.len() > KEPT_STRINGS {
            self.strings.remove(0);
        }
    }

    /// `offset`で途中になっている文字列
    fn long_string_at(&self, offset: u64) -> Option<LongString> {
        self.strings
            .iter()
            .rev()
            .find(|s| s.start < offset && s.ended.is_none_or(|(chunk_end, _)| offset < chunk_end))
            .copied()
    }

    /// 今PTYの前面にいるプロセスグループ。入力のモードを復元するかの判断に使う
    pub(super) fn set_foreground(&mut self, pgrp: Option<i32>) {
        self.tracker.set_foreground(pgrp);
    }

    /// 戻り値は画面全体の消去を含んでいたか
    pub(super) fn feed(&mut self, chunk: &[u8]) -> bool {
        self.open_before_chunk = self.open_after_chunk;
        for op in self.tracker.feed(chunk) {
            match op {
                HistoryOp::Append(bytes) => self.history.push(&bytes),
                HistoryOp::ClearHistory => self.history.clear(),
            }
        }
        self.raw.push(chunk);
        self.update_strings(chunk);
        self.open_after_chunk = self.tracker.in_sequence()
            || !open_sequence_tail(chunk).is_empty()
            || self.strings.last().is_some_and(|s| s.ended.is_none());
        self.tracker.take_screen_cleared()
    }

    pub(super) fn in_alt_screen(&self) -> bool {
        self.tracker.alt_screen().is_some()
    }

    pub(super) fn end(&self) -> u64 {
        self.raw.end()
    }

    pub(super) fn take_size_queries(&mut self) -> Vec<SizeQuery> {
        self.tracker.take_size_queries()
    }

    /// 問い合わせを受け取らないclient向けの、`offset`以降の続き。直前の途中のsequenceは届いている前提
    pub(super) fn since(&self, offset: u64) -> Option<Vec<u8>> {
        let open = self.open_sequence_before(offset);
        // 始まりが探す範囲の中にあれば、下の続きの処理で扱える
        if let Some(s) = self.long_string_at(offset)
            && offset - open.len() as u64 != s.start
        {
            let Some((_, after)) = s.ended else {
                let data = self.raw.since(offset)?;
                return Some(if s.keep { data } else { Vec::new() });
            };
            let mut out = if s.keep {
                let mut body = self.raw.since(offset)?;
                body.truncate(usize::try_from(after.saturating_sub(offset)).ok()?);
                let terminated = body.last().is_some_and(|b| matches!(*b, BEL | CAN | SUB))
                    || body.ends_with(ST)
                    || body.ends_with(&[C1_LEAD, 0x9c]);
                if !terminated {
                    // 次のsequenceのESCで終わった文字列は、そのsequenceを捨てても閉じるようにする
                    body.extend_from_slice(ST);
                }
                body
            } else if s.kind == StringKind::Passthrough {
                Vec::new()
            } else {
                // 前半だけ届いている文字列を端末に読み捨てさせる
                vec![CAN]
            };
            out.extend(self.clean_for_others(&self.raw.since(after)?));
            return Some(out);
        }
        if open.starts_with(PASSTHROUGH_OPENER) {
            // 途中のpassthroughは送っていないので、終わったものを丸ごと送る
            let mut joined = open;
            joined.extend(self.raw.since(offset)?);
            return Some(self.clean_for_others(&joined));
        }
        self.continuation(offset, |joined| self.clean_for_others(joined))
    }

    /// `offset`の時点で途中になっているtmux passthroughの始まり
    pub(super) fn passthrough_open_at(&self, offset: u64) -> Option<u64> {
        let open = self.open_sequence_before(offset);
        if open.starts_with(PASSTHROUGH_OPENER) {
            return Some(offset - open.len() as u64);
        }
        self.long_string_at(offset)
            .filter(|s| s.kind == StringKind::Passthrough)
            .map(|s| s.start)
    }

    /// 問い合わせを受け取るclient向けの続き。誰にも答えさせないものだけを除く
    pub(super) fn since_for_target(&self, offset: u64) -> Option<Vec<u8>> {
        self.continuation(offset, Self::clean_for_target)
    }

    /// 問い合わせを受け取らないclientには、表示と入力のモードだけを送る
    pub(super) fn clean_for_others(&self, bytes: &[u8]) -> Vec<u8> {
        keep_allowed(
            bytes,
            Allow::DisplayAndInput {
                focus_on: self.tracker.focus_reporting(),
            },
        )
    }

    /// 問い合わせを受け取るclientにも送らないもの(サーバが答える問い合わせと2048のon)を除く
    pub(super) fn clean_for_target(bytes: &[u8]) -> Vec<u8> {
        strip_in_band_resize_enables(&strip_server_answered(bytes))
    }

    /// 最新の`chunk`に、除くものが入りうるか
    pub(super) fn may_need_stripping(&self, chunk: &[u8]) -> bool {
        self.open_before_chunk || may_change(chunk)
    }

    fn continuation(&self, offset: u64, clean: impl Fn(&[u8]) -> Vec<u8>) -> Option<Vec<u8>> {
        let data = self.raw.since(offset)?;
        let open = self.open_sequence_before(offset);
        // 前半は途中のC0を除いた形で送ってある
        let sent = clean(&open);
        let mut joined = open;
        joined.extend(data);
        let mut cleaned = clean(&joined);
        if cleaned.starts_with(&sent) {
            cleaned.drain(..sent.len());
        } else {
            // 前半だけ届いていて、送らないことにしたsequenceを端末に読み捨てさせる
            cleaned.insert(0, CAN);
        }
        Some(cleaned)
    }

    pub(super) fn replay_for(&self, resume_from: Option<u64>) -> Replay {
        if let Some(data) = resume_from.and_then(|o| self.since(o)) {
            return Replay {
                full: false,
                data,
                offset: self.end(),
            };
        }
        let open = self.open_sequence_before(self.end());
        let mut history = self.history.contents();
        if history.ends_with(&open) {
            history.truncate(history.len() - open.len());
        }
        let clean = |h: &[u8]| keep_allowed(h, Allow::Display);
        let mut data = if open.is_empty() {
            clean(&history)
        } else {
            // 履歴の末尾は`open`の始まりで終わっているので、その2bytesまで含めて残すかを判定する
            let marker = &open[..open.len().min(2)];
            history.extend_from_slice(marker);
            let mut d = clean(&history);
            let sent_marker = clean(marker);
            if d.ends_with(&sent_marker) {
                d.truncate(d.len() - sent_marker.len());
            }
            d
        };
        let unfinished = open_sequence_tail(&data).len();
        let moved = if unfinished == 0 {
            // 代替画面の出力は履歴にないので、続きを送る長い文字列の始まりを生出力から足す
            self.long_string_at(self.end())
                .filter(|s| s.keep && open.is_empty())
                .and_then(|s| self.raw.since(s.start))
                .unwrap_or_default()
        } else if open.is_empty() {
            // 探す範囲より長い文字列の途中。restoreのESCで切られないよう後ろへ移す
            data.split_off(data.len() - unfinished)
        } else {
            // `open`のESCで実行された文字列なので、restoreの前に終えておく
            data.extend_from_slice(ST);
            Vec::new()
        };
        data.extend(self.tracker.restore_sequence());
        data.extend(moved);
        // restoreのESCで切られないよう、途中のsequenceは最後に置いてsinceの前提とそろえる
        data.extend(clean(&open));
        Replay {
            full: true,
            data,
            offset: self.end(),
        }
    }

    fn open_sequence_before(&self, offset: u64) -> Vec<u8> {
        open_sequence_tail(&self.raw.tail_from_escapes(offset, OPEN_SEQUENCE_LOOKBACK)).to_vec()
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
