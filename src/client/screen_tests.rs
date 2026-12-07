use super::*;

const ALWAYS_RESET: &[u8] = b"\x1b[0m\x1b(B\x0f";

fn in_vim() -> Vec<u8> {
    b"\x1b[?1049h\x1b[?1000h".to_vec()
}

fn vim_reset() -> Vec<u8> {
    let mut v = b"\x1b[?1000l\x1b[?1049l".to_vec();
    v.extend_from_slice(ALWAYS_RESET);
    v
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

#[test]
fn first_attach_pushes_the_screen_up_and_moves_home() {
    let mut s = Screen::new();
    assert_eq!(s.replay_start(true, 3), b"\r\n\r\n\r\n\x1b[H\x1b[J");
}

#[test]
fn zero_rows_only_moves_home() {
    let mut s = Screen::new();
    // 押し上げられないので、手元の表示は消さない
    assert_eq!(s.replay_start(true, 0), b"\x1b[H");
}

#[test]
fn exit_from_default_state_resets_attributes_and_breaks_the_line() {
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.record_output(b"hello");
    assert_eq!(s.exit(), cat(&[ALWAYS_RESET, b"\r\n"]));
}

#[test]
fn exit_inside_vim_leaves_its_modes() {
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.record_output(&in_vim());
    assert_eq!(s.exit(), cat(&[&vim_reset(), b"\r\n"]));
}

#[test]
fn resumed_replay_writes_nothing_extra_and_keeps_modes() {
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.record_output(&in_vim());
    s.replay_end(10);
    assert_eq!(s.replay_start(false, 3), b"");
    assert_eq!(s.exit(), cat(&[&vim_reset(), b"\r\n"]));
}

#[test]
fn full_replay_after_reconnect_resets_then_pushes_the_screen_up() {
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.record_output(&in_vim());
    s.replay_end(10);
    assert_eq!(
        s.replay_start(true, 3),
        cat(&[&vim_reset(), b"\r\n\r\n\r\n\x1b[H\x1b[J"])
    );
    // 送り直しの後は新しい状態から数える
    assert_eq!(s.exit(), cat(&[ALWAYS_RESET, b"\r\n"]));
}

#[test]
fn switching_sessions_resets_and_next_attach_only_pushes_up() {
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.record_output(&in_vim());
    assert_eq!(s.switch_session(), vim_reset());
    assert_eq!(s.offset(), None);
    assert_eq!(s.replay_start(true, 3), b"\r\n\r\n\r\n\x1b[H\x1b[J");
}

#[test]
fn offset_follows_the_raw_end_sent_with_live_output() {
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.record_output(b"snapshot-and-restore");
    assert_eq!(s.offset(), None);
    s.replay_end(100);
    assert_eq!(s.offset(), Some(100));
    // 問い合わせを除かれて生出力より短くても、生出力の位置に合わせる
    s.record_live(b"12345", 108);
    assert_eq!(s.offset(), Some(108));
}

#[test]
fn full_replay_restarted_in_the_middle_of_a_replay_resets_and_pushes_up_again() {
    // サーバは差分を追いかける間に生出力の保持分を超えると、全体の再生をやり直す
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.record_output(&in_vim());
    assert_eq!(
        s.replay_start(true, 3),
        cat(&[&vim_reset(), b"\r\n\r\n\r\n\x1b[H\x1b[J"])
    );
    assert_eq!(s.offset(), None);
    s.replay_end(42);
    assert_eq!(s.offset(), Some(42));
}

#[test]
fn offset_is_dropped_when_cut_in_the_middle_of_a_replay() {
    let mut s = Screen::new();
    s.replay_start(true, 3);
    s.replay_end(100);
    s.replay_start(false, 3);
    s.record_output(b"partial");
    assert_eq!(s.offset(), None);
}
