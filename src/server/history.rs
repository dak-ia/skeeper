use std::collections::VecDeque;

use crate::vt_mode::ESC;

use super::vt_filter::{C1_LEAD, PASSTHROUGH_OPENER, is_c1_second};

pub(super) const DEFAULT_SCROLLBACK_LINES: usize = 10_000;
/// 改行なしで出力され続ける場合の安全弁。巨大なSQLログが並んでも収まる大きさにしてある
pub(super) const DEFAULT_SCROLLBACK_BYTES: usize = 64 * 1024 * 1024;
/// 再接続時に続きを送るための生出力の保持量の下限
pub(super) const RAW_LOG_BYTES: usize = 8 * 1024 * 1024;
/// 改行の無い出力が続くと、pushのたびに履歴全体を走査することになるため探す範囲を絞る
const BOUNDARY_SEARCH_BYTES: usize = 64 * 1024;

/// attach時に再生する通常画面の履歴。行数(`\n`の数)とbyte数の両方で上限を持つ
#[derive(Debug)]
pub(super) struct History {
    buf: VecDeque<u8>,
    newlines: usize,
    max_lines: usize,
    max_bytes: usize,
}

impl History {
    pub(super) fn new(max_lines: usize, max_bytes: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            newlines: 0,
            max_lines,
            max_bytes,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.buf.extend(bytes);
        self.newlines += count_newlines(bytes.iter().copied());
        while self.newlines > self.max_lines {
            let Some(i) = self.buf.iter().position(|b| *b == b'\n') else {
                break;
            };
            self.drop_front(i + 1);
        }
        if self.buf.len() > self.max_bytes {
            self.trim_to_byte_limit();
        }
    }

    pub(super) fn clear(&mut self) {
        self.buf.clear();
        self.newlines = 0;
    }

    pub(super) fn contents(&self) -> Vec<u8> {
        self.buf.iter().copied().collect()
    }

    /// 行の途中やescape sequenceの途中から再生しないよう、次の`\n`/`\r`の後で切る
    fn trim_to_byte_limit(&mut self) {
        let excess = self.buf.len() - self.max_bytes;
        let boundary = self
            .buf
            .range(excess - 1..)
            .take(BOUNDARY_SEARCH_BYTES)
            .position(|b| matches!(b, b'\n' | b'\r'))
            .map(|p| p + excess - 1);
        if let Some(i) = boundary {
            let crlf = self.buf[i] == b'\r' && self.buf.get(i + 1) == Some(&b'\n');
            self.drop_front(if crlf { i + 2 } else { i + 1 });
        } else {
            self.drop_front(excess);
            let continuation = self
                .buf
                .iter()
                .take_while(|b| (0x80..=0xbf).contains(*b))
                .count();
            self.drop_front(continuation);
        }
    }

    fn drop_front(&mut self, n: usize) {
        let dropped_newlines = count_newlines(self.buf.drain(..n));
        self.newlines -= dropped_newlines;
    }
}

#[allow(clippy::naive_bytecount)] // bytecount crateを足すほどの量ではない
fn count_newlines(bytes: impl IntoIterator<Item = u8>) -> usize {
    bytes.into_iter().filter(|b| *b == b'\n').count()
}

/// 生のPTY出力の直近分。位置はサーバ起動からの通算byte数
#[derive(Debug)]
pub(super) struct RawLog {
    buf: VecDeque<u8>,
    start: u64,
    max_bytes: usize,
}

impl RawLog {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            start: 0,
            max_bytes,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.buf.extend(bytes);
        if self.buf.len() > self.max_bytes {
            let excess = self.buf.len() - self.max_bytes;
            self.buf.drain(..excess);
            self.start += excess as u64;
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    /// `offset`の直前`len`bytesのうち、後ろから2つ目のsequenceの始まりか最後のtmux passthroughの始まりの早い方以降
    pub(super) fn tail_from_escapes(&self, offset: u64, len: usize) -> Vec<u8> {
        let Ok(end) = usize::try_from(offset.saturating_sub(self.start)) else {
            return Vec::new();
        };
        if offset < self.start || end > self.buf.len() {
            return Vec::new();
        }
        let starts = |i: usize| {
            self.buf[i] == ESC
                || (self.buf[i] == C1_LEAD && (i + 1 == end || is_c1_second(self.buf[i + 1])))
        };
        let window = end.saturating_sub(len)..end;
        let from = window.clone().rev().filter(|&i| starts(i)).take(2).last();
        let passthrough = window.rev().find(|&i| {
            self.buf
                .range(i..end)
                .take(PASSTHROUGH_OPENER.len())
                .eq(PASSTHROUGH_OPENER)
        });
        let from = match (from, passthrough) {
            (Some(f), Some(p)) => Some(f.min(p)),
            (f, p) => f.or(p),
        };
        from.map_or_else(Vec::new, |f| self.buf.range(f..end).copied().collect())
    }

    /// `offset`以降のbytes。押し出された位置や未来の位置ならNone
    pub(super) fn since(&self, offset: u64) -> Option<Vec<u8>> {
        if offset < self.start || offset > self.end() {
            return None;
        }
        let skip = usize::try_from(offset - self.start).ok()?;
        Some(self.buf.range(skip..).copied().collect())
    }
}

/// 環境変数の値を上限として解釈する。正の整数でなければ既定値
pub(super) fn parse_limit(value: Option<&str>, default: usize) -> usize {
    value
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

pub(super) fn history_from_env() -> History {
    let lines = parse_limit(
        std::env::var("SKEEPER_SCROLLBACK_LINES").ok().as_deref(),
        DEFAULT_SCROLLBACK_LINES,
    );
    let bytes = parse_limit(
        std::env::var("SKEEPER_SCROLLBACK_BYTES").ok().as_deref(),
        DEFAULT_SCROLLBACK_BYTES,
    );
    History::new(lines, bytes)
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
