use super::*;

use std::time::{Duration, Instant};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Idleから要求してWaitPixelに入った状態と、その時刻
fn waiting_pixel() -> (RedrawMachine, Instant) {
    let t0 = Instant::now();
    let mut m = RedrawMachine::new();
    assert_eq!(m.request(t0), vec![Action::NudgePixel]);
    (m, t0)
}

/// WaitPixelから150ms経ってWaitRowに入った状態と、WaitRowに入った時刻
fn waiting_row() -> (RedrawMachine, Instant) {
    let (mut m, t0) = waiting_pixel();
    let t1 = t0 + ms(150);
    assert_eq!(m.tick(t1, true), vec![Action::ShrinkRow]);
    (m, t1)
}

// ---- 再描画の状態機械 ----

#[test]
fn request_while_idle_nudges_pixel_size() {
    let (m, _) = waiting_pixel();
    assert!(!m.is_idle());
}

#[test]
fn screen_clear_while_waiting_pixel_restores() {
    let (mut m, t0) = waiting_pixel();
    assert_eq!(m.on_output(t0 + ms(10), true), vec![Action::Restore]);
    assert!(m.is_idle());
}

#[test]
fn output_without_screen_clear_while_waiting_pixel_keeps_waiting() {
    let (mut m, t0) = waiting_pixel();
    assert_eq!(m.on_output(t0 + ms(10), false), vec![]);
    assert!(!m.is_idle());
}

#[test]
fn waiting_pixel_does_nothing_before_150ms() {
    let (mut m, t0) = waiting_pixel();
    assert_eq!(m.tick(t0 + ms(149), true), vec![]);
}

#[test]
fn waiting_pixel_shrinks_one_row_after_150ms() {
    let (mut m, t0) = waiting_pixel();
    assert_eq!(m.tick(t0 + ms(150), true), vec![Action::ShrinkRow]);
}

#[test]
fn output_without_screen_clear_does_not_extend_the_pixel_wait() {
    let (mut m, t0) = waiting_pixel();
    m.on_output(t0 + ms(100), false);
    m.on_output(t0 + ms(140), false);
    assert_eq!(m.tick(t0 + ms(150), true), vec![Action::ShrinkRow]);
}

#[test]
fn screen_clear_while_waiting_row_restores() {
    let (mut m, t1) = waiting_row();
    assert_eq!(m.on_output(t1 + ms(10), true), vec![Action::Restore]);
    assert!(m.is_idle());
}

#[test]
fn early_output_without_clear_while_waiting_row_is_ignored() {
    let (mut m, t1) = waiting_row();
    assert_eq!(m.on_output(t1 + ms(149), false), vec![]);
    assert!(!m.is_idle());
}

#[test]
fn later_output_without_clear_while_waiting_row_restores() {
    let (mut m, t1) = waiting_row();
    assert_eq!(m.on_output(t1 + ms(150), false), vec![Action::Restore]);
}

#[test]
fn waiting_row_does_nothing_before_one_second() {
    let (mut m, t1) = waiting_row();
    assert_eq!(m.tick(t1 + ms(999), true), vec![]);
}

#[test]
fn waiting_row_restores_after_one_second() {
    let (mut m, t1) = waiting_row();
    assert_eq!(m.tick(t1 + ms(1000), true), vec![Action::Restore]);
    assert!(m.is_idle());
}

#[test]
fn requests_during_pixel_wait_rerun_once_after_finishing() {
    let (mut m, t0) = waiting_pixel();
    assert_eq!(m.request(t0 + ms(10)), vec![]);
    assert_eq!(m.request(t0 + ms(20)), vec![]);
    assert_eq!(
        m.on_output(t0 + ms(30), true),
        vec![Action::Restore, Action::NudgePixel]
    );
    assert_eq!(m.on_output(t0 + ms(40), true), vec![Action::Restore]);
    assert!(m.is_idle());
}

#[test]
fn request_during_row_wait_reruns_after_finishing() {
    let (mut m, t1) = waiting_row();
    assert_eq!(m.request(t1 + ms(10)), vec![]);
    assert_eq!(
        m.tick(t1 + ms(1000), true),
        vec![Action::Restore, Action::NudgePixel]
    );
}

#[test]
fn output_while_idle_does_nothing() {
    let mut m = RedrawMachine::new();
    assert_eq!(m.on_output(Instant::now(), true), vec![]);
    assert!(m.is_idle());
}

#[test]
fn skips_row_shrink_when_screen_cannot_shrink() {
    let (mut m, t0) = waiting_pixel();
    assert_eq!(m.tick(t0 + ms(150), false), vec![Action::Restore]);
    assert!(m.is_idle());
}

#[test]
fn deadline_follows_the_current_phase() {
    let mut m = RedrawMachine::new();
    assert_eq!(m.deadline(), None);
    let t0 = Instant::now();
    m.request(t0);
    assert_eq!(m.deadline(), Some(t0 + ms(150)));
    m.tick(t0 + ms(150), true);
    assert_eq!(m.deadline(), Some(t0 + ms(1150)));
}

// ---- PTYに設定するサイズ ----

fn size(s: SizeState) -> (u16, u16, u16, u16) {
    let p = s.effective();
    (p.cols, p.rows, p.pixel_width, p.pixel_height)
}

#[test]
fn effective_size_without_nudge_is_the_base() {
    let s = SizeState::new(80, 24);
    assert_eq!(size(s), (80, 24, 0, 0));
}

#[test]
fn pixel_nudge_changes_only_the_pixel_size() {
    let mut s = SizeState::new(80, 24);
    s.set_nudge(Nudge::Pixel);
    assert_eq!(size(s), (80, 24, 1, 1));
}

#[test]
fn row_nudge_shrinks_one_row() {
    let mut s = SizeState::new(80, 24);
    s.set_nudge(Nudge::Row);
    assert_eq!(size(s), (80, 23, 0, 0));
}

#[test]
fn one_row_screen_cannot_shrink() {
    let mut s = SizeState::new(80, 1);
    assert!(!s.can_shrink());
    s.set_nudge(Nudge::Row);
    assert_eq!(size(s), (80, 1, 0, 0));
    assert!(!SizeState::new(80, 0).can_shrink());
    assert!(SizeState::new(80, 2).can_shrink());
}

#[test]
fn base_change_during_row_nudge_is_followed_on_restore() {
    let mut s = SizeState::new(80, 24);
    s.set_nudge(Nudge::Row);
    s.set_base(100, 30);
    assert_eq!(size(s), (100, 29, 0, 0));
    s.set_nudge(Nudge::None);
    assert_eq!(size(s), (100, 30, 0, 0));
}

fn real_pty(cols: u16, rows: u16) -> (Sizer, Arc<Mutex<Box<dyn MasterPty + Send>>>) {
    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let master = Arc::new(Mutex::new(pair.master));
    let sizer = Arc::new(Mutex::new(PtySizer::new(Arc::clone(&master), cols, rows)));
    (sizer, master)
}

fn pty_size(master: &Mutex<Box<dyn MasterPty + Send>>) -> (u16, u16, u16, u16) {
    let p = master.lock().unwrap().get_size().expect("get_size");
    (p.cols, p.rows, p.pixel_width, p.pixel_height)
}

#[test]
fn row_shrink_is_undone_even_after_all_clients_left() {
    let (sizer, master) = real_pty(80, 24);
    sizer.lock().unwrap().set_nudge(Nudge::Row);
    assert_eq!(pty_size(&master), (80, 23, 0, 0));
    crate::server::reaggregate(&std::collections::HashMap::new(), &sizer);
    sizer.lock().unwrap().set_nudge(Nudge::None);
    assert_eq!(pty_size(&master), (80, 24, 0, 0));
}

#[test]
fn redraw_loop_leaves_no_temporary_size_when_it_stops() {
    let (sizer, master) = real_pty(80, 24);
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = {
        let sizer = Arc::clone(&sizer);
        std::thread::spawn(move || redraw_loop(rx, sizer))
    };
    tx.send(RedrawEvent::Request).unwrap();
    // 1行縮めた状態になるまで待つ。戻すまでの1秒より前に確かめる
    let deadline = Instant::now() + ms(800);
    while pty_size(&master) != (80, 23, 0, 0) {
        assert!(Instant::now() < deadline, "row shrink did not happen");
        std::thread::sleep(ms(10));
    }
    drop(tx);
    handle.join().unwrap();
    assert_eq!(pty_size(&master), (80, 24, 0, 0));
}

// ---- 強制再描画が要るか ----

#[test]
fn forced_redraw_needed_only_in_alt_screen_without_size_change() {
    assert!(needs_forced_redraw(true, (80, 24), (80, 24)));
    assert!(!needs_forced_redraw(true, (80, 24), (100, 30)));
    assert!(!needs_forced_redraw(false, (80, 24), (80, 24)));
}
