use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{MasterPty, PtySize};

/// pixelだけ変えた後、画面消去が来なければ1行縮めに進むまでの時間
const PIXEL_WAIT: Duration = Duration::from_millis(150);
/// これより早い画面消去なしの出力は定期描画かもしれず、戻すとアプリが縮んだサイズを読みそこねる
const ROW_MIN_HOLD: Duration = Duration::from_millis(150);
/// ssh先などサイズ変更の伝わりが遅いアプリも、これだけ待てば縮んだサイズで描き直せる
const ROW_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    NudgePixel,
    ShrinkRow,
    Restore,
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Idle,
    WaitPixel { since: Instant },
    WaitRow { since: Instant },
}

/// PTYサイズを一時的に変えてアプリに描き直させる手順。時刻は呼び出し側が渡す
#[derive(Debug)]
pub(super) struct RedrawMachine {
    phase: Phase,
    rerun: bool,
}

impl RedrawMachine {
    pub(super) fn new() -> Self {
        Self {
            phase: Phase::Idle,
            rerun: false,
        }
    }

    pub(super) fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Idle => None,
            Phase::WaitPixel { since } => Some(since + PIXEL_WAIT),
            Phase::WaitRow { since } => Some(since + ROW_WAIT),
        }
    }

    pub(super) fn request(&mut self, now: Instant) -> Vec<Action> {
        if self.is_idle() {
            self.phase = Phase::WaitPixel { since: now };
            vec![Action::NudgePixel]
        } else {
            self.rerun = true;
            Vec::new()
        }
    }

    pub(super) fn on_output(&mut self, now: Instant, screen_cleared: bool) -> Vec<Action> {
        match self.phase {
            Phase::WaitPixel { .. } if screen_cleared => self.finish(now),
            Phase::WaitRow { since } if screen_cleared || now >= since + ROW_MIN_HOLD => {
                self.finish(now)
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn tick(&mut self, now: Instant, can_shrink: bool) -> Vec<Action> {
        match self.phase {
            Phase::WaitPixel { since } if now >= since + PIXEL_WAIT => {
                if can_shrink {
                    self.phase = Phase::WaitRow { since: now };
                    vec![Action::ShrinkRow]
                } else {
                    self.finish(now)
                }
            }
            Phase::WaitRow { since } if now >= since + ROW_WAIT => self.finish(now),
            _ => Vec::new(),
        }
    }

    fn finish(&mut self, now: Instant) -> Vec<Action> {
        self.phase = Phase::Idle;
        let mut actions = vec![Action::Restore];
        if std::mem::take(&mut self.rerun) {
            actions.extend(self.request(now));
        }
        actions
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Nudge {
    None,
    Pixel,
    Row,
}

/// 全clientの最小サイズ(base)と一時変更から、PTYに設定するサイズを決める
#[derive(Debug, Clone, Copy)]
pub(super) struct SizeState {
    cols: u16,
    rows: u16,
    nudge: Nudge,
}

impl SizeState {
    pub(super) fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            nudge: Nudge::None,
        }
    }

    pub(super) fn base(self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    pub(super) fn set_base(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;
    }

    pub(super) fn set_nudge(&mut self, nudge: Nudge) {
        self.nudge = nudge;
    }

    pub(super) fn can_shrink(self) -> bool {
        self.rows > 1
    }

    pub(super) fn effective(self) -> PtySize {
        let (rows, pixel) = match self.nudge {
            Nudge::Pixel => (self.rows, 1),
            Nudge::Row if self.can_shrink() => (self.rows - 1, 0),
            Nudge::None | Nudge::Row => (self.rows, 0),
        };
        PtySize {
            cols: self.cols,
            rows,
            pixel_width: pixel,
            pixel_height: pixel,
        }
    }
}

/// サイズ変更で実際のresizeが起きるなら、アプリはSIGWINCHで自分から描き直す
pub(super) fn needs_forced_redraw(in_alt: bool, before: (u16, u16), after: (u16, u16)) -> bool {
    in_alt && before == after
}

/// 再描画の一時変更とclientのresizeがぶつからないよう、PTYのresizeはすべてここを通す
pub(super) struct PtySizer {
    state: SizeState,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    applied: Option<PtySize>,
}

pub(super) type Sizer = Arc<Mutex<PtySizer>>;

impl PtySizer {
    pub(super) fn new(master: Arc<Mutex<Box<dyn MasterPty + Send>>>, cols: u16, rows: u16) -> Self {
        Self {
            state: SizeState::new(cols, rows),
            master,
            applied: None,
        }
    }

    pub(super) fn base(&self) -> (u16, u16) {
        self.state.base()
    }

    /// 再描画で一時的に変えている間はその大きさ(cols, rows)
    pub(super) fn current(&self) -> (u16, u16) {
        let size = self.state.effective();
        (size.cols, size.rows)
    }

    pub(super) fn set_base(&mut self, cols: u16, rows: u16) {
        self.state.set_base(cols, rows);
        self.apply();
    }

    fn set_nudge(&mut self, nudge: Nudge) {
        self.state.set_nudge(nudge);
        self.apply();
    }

    fn apply(&mut self) {
        let size = self.state.effective();
        if self.applied == Some(size) {
            return;
        }
        if self.master.lock().unwrap().resize(size).is_ok() {
            self.applied = Some(size);
        }
    }
}

pub(super) enum RedrawEvent {
    Request,
    Output { screen_cleared: bool },
}

/// 再描画要求とPTY出力の通知を受けて、状態機械に従ってPTYサイズを変える。送信側が全部dropしたら終わる
#[allow(clippy::needless_pass_by_value)] // スレッド生存期間 = 所有期間
pub(super) fn redraw_loop(rx: Receiver<RedrawEvent>, sizer: Sizer) {
    let mut machine = RedrawMachine::new();
    loop {
        let event = match machine.deadline() {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let now = Instant::now();
        let mut actions = match event {
            Ok(RedrawEvent::Request) => machine.request(now),
            Ok(RedrawEvent::Output { screen_cleared }) => machine.on_output(now, screen_cleared),
            Err(RecvTimeoutError::Timeout) => Vec::new(),
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // 出力が途切れず届き続けてもtimeoutを取りこぼさないよう、毎回期限を確認する
        let can_shrink = sizer.lock().unwrap().state.can_shrink();
        actions.extend(machine.tick(now, can_shrink));
        let mut s = sizer.lock().unwrap();
        for action in actions {
            s.set_nudge(match action {
                Action::NudgePixel => Nudge::Pixel,
                Action::ShrinkRow => Nudge::Row,
                Action::Restore => Nudge::None,
            });
        }
    }
    // 途中で終わっても一時サイズのまま残さない
    sizer.lock().unwrap().set_nudge(Nudge::None);
}

#[cfg(test)]
#[path = "redraw_tests.rs"]
mod tests;
