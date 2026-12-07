use crate::vt_mode::ModeTracker;

/// attach中に手元の端末へ出したものを追跡し、attach・切替・終了のときに出す前置きと後置きを決める
#[derive(Debug)]
pub(super) struct Screen {
    tracker: ModeTracker,
    /// 何か出力した後か。初回attachでは復帰sequenceを出さない
    dirty: bool,
    offset: Option<u64>,
}

impl Screen {
    pub(super) fn new() -> Self {
        Self {
            tracker: ModeTracker::new(),
            dirty: false,
            offset: None,
        }
    }

    /// 再接続時にサーバへ伝える受信済み位置。再生の途中で切れた場合はNone
    pub(super) fn offset(&self) -> Option<u64> {
        self.offset
    }

    pub(super) fn replay_start(&mut self, full: bool, rows: u16) -> Vec<u8> {
        self.offset = None;
        if !full {
            return Vec::new();
        }
        let mut out = if self.dirty {
            self.tracker.reset_sequence()
        } else {
            Vec::new()
        };
        self.tracker = ModeTracker::new();
        self.dirty = false;
        // 手元の表示をスクロールバックへ押し上げ、押し上げられた場合だけ残ったカーソルより下も消す
        out.extend("\r\n".repeat(usize::from(rows)).as_bytes());
        out.extend_from_slice(b"\x1b[H");
        if rows > 0 {
            out.extend_from_slice(b"\x1b[J");
        }
        out
    }

    /// 手元の端末に書いたサーバの出力を記録する。受信済み位置は変えない
    pub(super) fn record_output(&mut self, bytes: &[u8]) {
        self.tracker.track(bytes);
        self.dirty = true;
    }

    /// 再生後の出力を記録し、受信済み位置を生出力の`end`に合わせる
    pub(super) fn record_live(&mut self, bytes: &[u8], end: u64) {
        self.record_output(bytes);
        self.offset = Some(end);
    }

    pub(super) fn replay_end(&mut self, offset: u64) {
        self.offset = Some(offset);
    }

    pub(super) fn switch_session(&mut self) -> Vec<u8> {
        let out = self.tracker.reset_sequence();
        *self = Self::new();
        out
    }

    pub(super) fn exit(&self) -> Vec<u8> {
        let mut out = self.tracker.reset_sequence();
        out.extend_from_slice(b"\r\n");
        out
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
