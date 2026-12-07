use super::*;

fn state() -> StreamState {
    StreamState::new(History::new(100, 1024), RawLog::new(1024))
}

#[test]
fn full_replay_is_history_then_restore_then_pending() {
    let mut s = state();
    s.feed(b"a\x1b[?1049h\x1b[?2");
    let replay = s.replay_for(None);
    assert!(replay.full);
    assert_eq!(replay.data, b"a\x1b[?1049h\x1b[?2");
    // 続くlive chunkと連結するとsequenceが壊れない
    let mut joined = replay.data.clone();
    joined.extend_from_slice(b"5lX");
    assert!(joined.ends_with(b"\x1b[?25lX"));
}

#[test]
fn full_replay_offset_is_the_raw_end_including_pending_bytes() {
    let mut s = state();
    s.feed(b"a\x1b[?2");
    let replay = s.replay_for(None);
    assert_eq!(replay.offset, 5);
    s.feed(b"5lX");
    assert_eq!(s.since(replay.offset), Some(b"5lX".to_vec()));
}

#[test]
fn neither_full_replay_nor_resume_enables_color_scheme_reports() {
    let mut s = state();
    s.feed(b"a");
    s.feed(b"\x1b[?2031hb");
    assert_eq!(s.replay_for(None).data, b"ab");
    assert_eq!(s.replay_for(Some(1)).data, b"b");
}

#[test]
fn full_replay_does_not_enable_in_band_resize_reports() {
    let mut s = state();
    s.feed(b"a\x1b[?2048hb");
    assert_eq!(s.replay_for(None).data, b"ab");
}

#[test]
fn full_replay_does_not_repeat_notifications_bells_or_clipboard_writes() {
    let mut s = state();
    s.feed(b"x\x1b]9;done\x07\x07\x1b]52;c;aGk=\x07y");
    assert_eq!(s.replay_for(None).data, b"xy");
}

#[test]
fn resume_does_not_deliver_notifications_missed_while_disconnected() {
    let mut s = state();
    s.feed(b"x");
    s.feed(b"\x1b]9;done\x07\x07y");
    let replay = s.replay_for(Some(1));
    assert!(!replay.full);
    assert_eq!(replay.data, b"y");
}

#[test]
fn full_replay_drops_a_notification_ended_by_the_pending_sequence() {
    let mut s = state();
    s.feed(b"x\x1b]9;done\x1b[");
    let expected = [&b"x"[..], &s.tracker.restore_sequence(), b"\x1b["].concat();
    assert_eq!(s.replay_for(None).data, expected);
}

#[test]
fn full_replay_strips_a_tmux_passthrough_ended_by_the_pending_sequence() {
    let mut s = state();
    s.feed(b"a\x1bPtmux;\x1b\x1b]52;c;aGk=\x1b[1");
    let expected = [&b"a"[..], &s.tracker.restore_sequence(), b"\x1b[1"].concat();
    assert_eq!(s.replay_for(None).data, expected);
}

#[test]
fn full_replay_keeps_the_output_after_a_clipboard_copy_without_end() {
    let mut s = state();
    s.feed(b"x\x1b[1m\x1b]1337;CopyToClipboard=\x07abc\x1b[");
    let expected = [&b"x\x1b[1mabc"[..], &s.tracker.restore_sequence(), b"\x1b["].concat();
    assert_eq!(s.replay_for(None).data, expected);
}

#[test]
fn continuation_ends_the_string_the_client_has_when_the_next_sequence_is_dropped() {
    let mut s = state();
    s.feed(b"\x1b]0;t");
    s.feed(b"\x1b[cX");
    assert_eq!(s.since(5), Some(b"\x1b\\X".to_vec()));
}

#[test]
fn full_replay_ends_a_kept_string_ended_by_the_pending_sequence() {
    let mut s = state();
    s.feed(b"x\x1b]0;t\x1b[");
    let expected = [
        &b"x\x1b]0;t\x1b\\"[..],
        &s.tracker.restore_sequence(),
        b"\x1b[",
    ]
    .concat();
    assert_eq!(s.replay_for(None).data, expected);
}

#[test]
fn full_replay_strips_terminal_queries_from_history() {
    let mut s = state();
    s.feed(b"x\x1b[c\x1b]11;?\x07y");
    s.feed(b"\x1b[>0q\x1b[?u\x1b[?2026$p\x1b[16t\x1b[?1016$pz");
    assert_eq!(s.replay_for(None).data, b"xyz");
}

#[test]
fn full_replay_does_not_switch_focus_reporting_until_restore() {
    let mut s = state();
    s.feed(b"x\x1b[?1004hy\x1b[?1004lz");
    assert_eq!(s.replay_for(None).data, b"xyz\x1b[?1004l");
}

#[test]
fn full_replay_enables_focus_reporting_only_at_the_end_when_left_on() {
    let mut s = state();
    s.feed(b"x\x1b[?1004hy");
    assert_eq!(s.replay_for(None).data, b"xy\x1b[?1004h");
}

#[test]
fn resume_sends_only_the_continuation() {
    let mut s = state();
    s.feed(b"first");
    let offset = s.replay_for(None).offset;
    s.feed(b"second");
    let replay = s.replay_for(Some(offset));
    assert!(!replay.full);
    assert_eq!(replay.data, b"second");
    assert_eq!(replay.offset, 11);
}

#[test]
fn resume_strips_terminal_queries_from_the_continuation() {
    let mut s = state();
    s.feed(b"first");
    s.feed(b"a\x1b[c\x1b]11;?\x07b\x1b[>0q\x1b[?u\x1b[?2026$p\x1b[16t");
    let replay = s.replay_for(Some(5));
    assert!(!replay.full);
    assert_eq!(replay.data, b"ab");
}

#[test]
fn resume_does_not_enable_focus_reporting_that_is_off_now() {
    let mut s = state();
    s.feed(b"first");
    s.feed(b"a\x1b[?1004hb\x1b[?1004lc");
    assert_eq!(s.replay_for(Some(5)).data, b"ab\x1b[?1004lc");
}

#[test]
fn resume_keeps_focus_reporting_enable_that_is_still_on() {
    let mut s = state();
    s.feed(b"first");
    s.feed(b"a\x1b[?1004hb");
    assert_eq!(s.replay_for(Some(5)).data, b"a\x1b[?1004hb");
}

#[test]
fn resume_cancels_a_query_whose_head_was_already_sent() {
    let mut s = state();
    s.feed(b"x\x1b[>");
    s.feed(b"0qy");
    assert_eq!(s.replay_for(Some(3)).data, b"\x18y");

    let mut s = state();
    s.feed(b"\x1b]11;");
    s.feed(b"?\x07z");
    assert_eq!(s.replay_for(Some(5)).data, b"\x18z");
}

#[test]
fn resume_cancels_a_report_switch_whose_head_was_already_sent() {
    let mut s = state();
    s.feed(b"x\x1b[?100");
    s.feed(b"4hy\x1b[?1004l");
    assert_eq!(s.replay_for(Some(7)).data, b"\x18y\x1b[?1004l");
}

#[test]
fn resume_cancels_a_string_query_split_across_the_offset() {
    let mut s = state();
    s.feed(b"\x1bP$");
    s.feed(b"qm\x1b\\z");
    assert_eq!(s.replay_for(Some(3)).data, b"\x18z");
}

#[test]
fn resume_continues_after_a_stripped_query_when_the_rest_still_starts_with_the_head() {
    let mut s = state();
    s.feed(b"\x1b[");
    s.feed(b"c\x1b[31m");
    assert_eq!(s.replay_for(Some(2)).data, b"31m");
}

#[test]
fn full_replay_sends_an_unfinished_string_after_the_restore() {
    let mut s = state();
    s.feed(b"\x1b[?25la\x1b]0;ti");
    let replay = s.replay_for(None);
    assert_eq!(replay.data, b"\x1b[?25la\x1b[?25l\x1b]0;ti");
    s.feed(b"tle\x07b");
    assert_eq!(s.since(replay.offset), Some(b"tle\x07b".to_vec()));
}

#[test]
fn full_replay_sends_an_unfinished_string_in_the_alt_screen() {
    let mut s = state();
    s.feed(b"\x1b[?1049h\x1b]0;ti");
    let replay = s.replay_for(None);
    assert!(replay.data.ends_with(b"\x1b[?1049h\x1b]0;ti"));
    s.feed(b"tle\x07");
    assert_eq!(s.since(replay.offset), Some(b"tle\x07".to_vec()));
}

#[test]
fn full_replay_then_catch_up_cancels_an_unfinished_string_query() {
    let mut s = state();
    s.feed(b"\x1b[?25la\x1b]11;");
    let replay = s.replay_for(None);
    assert_eq!(replay.data, b"\x1b[?25la\x1b[?25l\x1b]11;");
    s.feed(b"?\x07z");
    assert_eq!(s.since(replay.offset), Some(b"\x18z".to_vec()));
}

#[test]
fn full_replay_strips_a_query_interrupted_by_the_unfinished_sequence() {
    let mut s = state();
    s.feed(b"\x1b]11;?\x1b[3");
    let replay = s.replay_for(None);
    assert_eq!(replay.data, b"\x1b[3");
    s.feed(b"1mx");
    assert_eq!(s.since(replay.offset), Some(b"1mx".to_vec()));
}

#[test]
fn full_replay_terminates_a_setting_interrupted_by_the_unfinished_sequence() {
    let mut s = state();
    s.feed(b"\x1b]0;t\x1b[3");
    assert_eq!(s.replay_for(None).data, b"\x1b]0;t\x1b\\\x1b[3");
}

#[test]
fn full_replay_moves_a_string_longer_than_the_lookback_after_the_restore() {
    let mut s = StreamState::new(History::new(100, 1 << 20), RawLog::new(1 << 20));
    let mut head = b"\x1b[?25l\x1b]52;c;".to_vec();
    head.extend(std::iter::repeat_n(b'A', 70_000));
    s.feed(&head);
    let replay = s.replay_for(None);
    assert!(replay.data.starts_with(b"\x1b[?25l\x1b[?25l\x1b]52;c;AAA"));
    assert_eq!(replay.data.len(), head.len() + 6);
    s.feed(b"\x07z");
    assert_eq!(s.since(replay.offset), Some(b"\x18z".to_vec()));
}

#[test]
fn full_replay_keeps_only_display_output_and_restores_modes_at_the_end() {
    let mut s = state();
    s.feed(b"x\x1b[?1000hy\x1b[6nz\x07");
    let expected = [&b"xyz"[..], &s.tracker.restore_sequence()].concat();
    assert_eq!(s.replay_for(None).data, expected);
    assert!(
        s.tracker
            .restore_sequence()
            .windows(8)
            .any(|w| w == b"\x1b[?1000h")
    );
}

#[test]
fn full_replay_does_not_leave_synchronized_output_on() {
    let mut s = state();
    s.feed(b"x\x1b[?2026h");
    let data = s.replay_for(None).data;
    assert!(!data.windows(8).any(|w| w == b"\x1b[?2026h"), "{data:?}");
}

#[test]
fn full_replay_restores_input_modes_only_while_their_process_is_in_front() {
    let mut s = state();
    s.set_foreground(Some(10));
    s.feed(b"\x1b[?1000h");
    s.set_foreground(Some(20));
    let data = s.replay_for(None).data;
    assert!(!data.windows(8).any(|w| w == b"\x1b[?1000h"), "{data:?}");
    s.set_foreground(Some(10));
    let data = s.replay_for(None).data;
    assert!(data.windows(8).any(|w| w == b"\x1b[?1000h"), "{data:?}");
}

#[test]
fn others_receive_a_tmux_passthrough_split_across_chunks_only_when_it_ends() {
    let mut s = state();
    s.feed(b"x");
    let first = s.end();
    s.feed(b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\x1b[c");
    let second = s.end();
    s.feed(b"\x1b\\z");
    assert_eq!(
        s.since(first),
        Some(b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\z".to_vec())
    );
    assert_eq!(
        s.since(second),
        Some(b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\z".to_vec())
    );
}

#[test]
fn full_replay_does_not_send_an_unfinished_tmux_passthrough() {
    let mut s = state();
    s.feed(b"x\x1bPtmux;\x1b\x1b[6n");
    let replay = s.replay_for(None);
    assert!(
        !replay.data.windows(3).any(|w| w == b"[6n"),
        "{:?}",
        replay.data
    );
    s.feed(b"\x1b\\y");
    assert_eq!(s.since(replay.offset), Some(b"y".to_vec()));
}

#[test]
fn a_long_string_followed_by_a_new_string_in_the_same_chunk_is_still_cancelled() {
    let (mut s, offset) = long_string_state(b"\x1b]52;c;");
    s.feed(b"A\x07z\x1b]0;t");
    assert_eq!(s.since(offset), Some(b"\x18z\x1b]0;t".to_vec()));
}

#[test]
fn others_cancel_a_long_utf8_c1_clipboard_write() {
    let (mut s, offset) = long_string_state(b"\xc2\x9d52;c;");
    s.feed(b"A\x07z");
    assert_eq!(s.since(offset), Some(b"\x18z".to_vec()));
}

#[test]
fn full_replay_in_the_alt_screen_sends_the_head_of_a_long_image() {
    let mut s = StreamState::new(History::new(100, 1 << 20), RawLog::new(1 << 20));
    s.feed(b"\x1b[?1049h");
    let mut head = b"\x1b]1337;File=inline=1:".to_vec();
    head.extend(std::iter::repeat_n(b'A', 70_000));
    s.feed(&head);
    let replay = s.replay_for(None);
    assert!(replay.data.ends_with(&head));
    s.feed(b"\x07z");
    assert_eq!(s.since(replay.offset), Some(b"\x07z".to_vec()));
}

#[test]
fn others_skip_a_tmux_passthrough_longer_than_the_lookback() {
    let mut s = StreamState::new(History::new(100, 1 << 20), RawLog::new(1 << 20));
    let mut head = b"\x1bPtmux;\x1b\x1bPq".to_vec();
    head.extend(std::iter::repeat_n(b'#', 4_000));
    s.feed(&head);
    for _ in 0..20 {
        let offset = s.end();
        s.feed(&[b'~'; 4_000]);
        assert_eq!(s.since(offset), Some(Vec::new()));
    }
    let offset = s.end();
    s.feed(b"~\x1b\x1b\\\x1b\\z");
    assert_eq!(s.since(offset), Some(b"z".to_vec()));
}

fn state_with_room() -> StreamState {
    StreamState::new(History::new(100, 1 << 20), RawLog::new(1 << 20))
}

fn long_passthrough_state() -> StreamState {
    let mut s = state_with_room();
    let mut head = b"\x1bPtmux;\x1b\x1bPq".to_vec();
    head.extend(std::iter::repeat_n(b'#', 4_000));
    s.feed(&head);
    for _ in 0..20 {
        s.feed(&[b'~'; 4_000]);
    }
    s
}

/// `chunks`を順にfeedし、問い合わせを受け取らないclientへ送る分をつなげたもの
fn others_receive(s: &mut StreamState, chunks: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in chunks {
        let offset = s.end();
        s.feed(chunk);
        out.extend(s.since(offset).unwrap());
    }
    out
}

#[test]
fn others_skip_a_long_tmux_passthrough_split_inside_its_escapes() {
    let splits: [&[&[u8]]; 3] = [
        &[b"~\x1b", b"\x1b\\\x1b\\z"],
        &[b"~\x1b\x1b\\\x1b", b"\\z"],
        &[b"~\x1b\x1b[6", b"~~~\x1b\\z"],
    ];
    for chunks in splits {
        let mut s = long_passthrough_state();
        assert_eq!(others_receive(&mut s, chunks), b"z", "{chunks:?}");
    }
}

#[test]
fn the_target_stays_pinned_while_a_long_passthrough_is_split_inside_its_escapes() {
    let mut s = long_passthrough_state();
    let start = s.passthrough_open_at(s.end());
    assert!(start.is_some());
    s.feed(b"~\x1b");
    assert_eq!(s.passthrough_open_at(s.end()), start);
    s.feed(b"\x1b[6");
    assert_eq!(s.passthrough_open_at(s.end()), start);
    s.feed(b"\x1b\\z");
    assert_eq!(s.passthrough_open_at(s.end()), None);
}

#[test]
fn others_skip_a_long_dropped_string_split_inside_a_character() {
    let (mut s, _) = long_string_state(b"\x1b]777;notify;t;");
    assert_eq!(
        others_receive(&mut s, &[b"A\xc2", b"\xb0A", b"\x07z"]),
        b"\x18z"
    );
}

#[test]
fn a_long_string_split_before_its_command_is_judged_by_the_whole_command() {
    let mut s = state_with_room();
    let mut chunk2 = b"2;c;".to_vec();
    chunk2.extend(std::iter::repeat_n(b'A', 100_000));
    others_receive(&mut s, &[b"x\x1b]5", &chunk2]);
    assert_eq!(others_receive(&mut s, &[b"A\x07z"]), b"\x18z");
}

#[test]
fn a_long_tmux_passthrough_split_inside_its_opener_is_still_skipped() {
    let mut s = state_with_room();
    let mut chunk2 = b"ux;\x1b\x1bPq".to_vec();
    chunk2.extend(std::iter::repeat_n(b'#', 100_000));
    let out = others_receive(&mut s, &[b"\x1bPtm", &chunk2]);
    assert!(!out.contains(&b'#'));
    assert!(s.passthrough_open_at(s.end()).is_some());
    assert_eq!(others_receive(&mut s, &[b"\x1b\x1b\\\x1b\\z"]), b"z");
}

#[test]
fn a_long_dropped_string_with_controls_after_its_escape_is_cancelled() {
    let (mut s, _) = long_string_state(b"\x1b\x08]52;c;");
    assert_eq!(others_receive(&mut s, &[b"A\x07z"]), b"\x18z");
}

#[test]
fn a_long_string_ended_by_an_st_split_across_chunks_is_ended() {
    let (mut s, _) = long_string_state(b"\x1b]777;notify;t;");
    assert_eq!(others_receive(&mut s, &[b"A\xc2", b"\x9cz"]), b"\x18z");
}

#[test]
fn a_long_kept_string_ended_by_a_dropped_sequence_is_closed_for_others() {
    let (mut s, offset) = long_string_state(b"\x1bPq");
    s.feed(b"A\x1b[6nz");
    assert_eq!(s.since(offset), Some(b"A\x1b\\z".to_vec()));
}

#[test]
fn a_control_inside_a_split_sequence_runs_once_for_others() {
    let mut s = state();
    assert_eq!(
        others_receive(&mut s, &[b"x\x1b[1\n", b"mb"]),
        b"x\x1b[1\x18\n\x1b[1mb"
    );
    let mut s = state();
    assert_eq!(
        others_receive(&mut s, &[b"a\x1b\n", b"[1mb"]),
        b"a\x1b\x18\n\x1b[1mb"
    );
}

#[test]
fn a_bell_inside_an_unfinished_sequence_does_not_reach_others_or_the_replay() {
    let mut s = state();
    assert_eq!(others_receive(&mut s, &[b"x\x1b[1\x07", b"m"]), b"x\x1b[1m");
    let mut s = state();
    s.feed(b"x\x1b[1\x07");
    assert!(!s.replay_for(None).data.contains(&0x07));
}

#[test]
fn full_replay_does_not_send_a_tmux_passthrough_longer_than_the_lookback() {
    let mut s = StreamState::new(History::new(100, 1 << 20), RawLog::new(1 << 20));
    s.feed(b"x");
    let mut head = b"\x1bPtmux;\x1b\x1bPq".to_vec();
    head.extend(std::iter::repeat_n(b'#', 4_000));
    s.feed(&head);
    for _ in 0..20 {
        s.feed(&[b'~'; 4_000]);
    }
    let replay = s.replay_for(None);
    assert!(!replay.data.contains(&b'~'));
    s.feed(b"~\x1b\x1b\\\x1b\\z");
    assert_eq!(s.since(replay.offset), Some(b"z".to_vec()));
}

#[test]
fn a_resume_inside_a_long_string_survives_many_later_strings() {
    let (mut s, offset) = long_string_state(b"\x1b]52;c;");
    s.feed(b"A\x07");
    for _ in 0..10 {
        s.feed(b"\x1b_Ga=T,m=1;AAAA");
        s.feed(b"\x1b\\");
    }
    let rest = s.since(offset).unwrap();
    assert!(rest.starts_with(b"\x18"), "{rest:?}");
}

fn long_string_state(head: &[u8]) -> (StreamState, u64) {
    let mut s = StreamState::new(History::new(100, 1 << 20), RawLog::new(1 << 20));
    let mut data = head.to_vec();
    data.extend(std::iter::repeat_n(b'A', 70_000));
    s.feed(&data);
    let offset = s.end();
    (s, offset)
}

#[test]
fn others_receive_the_rest_of_a_long_image_with_its_terminator() {
    let (mut s, offset) = long_string_state(b"\x1b]1337;File=inline=1:");
    s.feed(b"AA");
    assert_eq!(s.since(offset), Some(b"AA".to_vec()));
    let offset = s.end();
    s.feed(b"A\x07z\x1b[6n");
    assert_eq!(s.since(offset), Some(b"A\x07z".to_vec()));
}

#[test]
fn others_receive_the_rest_of_a_long_sixel_with_its_terminator() {
    let (mut s, offset) = long_string_state(b"\x1bPq");
    s.feed(b"A\x1b\\z");
    assert_eq!(s.since(offset), Some(b"A\x1b\\z".to_vec()));
}

#[test]
fn others_cancel_a_long_clipboard_write_and_skip_its_rest() {
    let (mut s, offset) = long_string_state(b"\x1b]52;c;");
    s.feed(b"AA");
    assert_eq!(s.since(offset), Some(Vec::new()));
    let offset = s.end();
    s.feed(b"A\x07z");
    assert_eq!(s.since(offset), Some(b"\x18z".to_vec()));
}

#[test]
fn output_after_a_long_string_is_filtered_as_usual() {
    let (mut s, _) = long_string_state(b"\x1b]52;c;");
    s.feed(b"\x07");
    let offset = s.end();
    s.feed(b"a\x07b");
    assert_eq!(s.since(offset), Some(b"ab".to_vec()));
}

#[test]
fn resume_cancels_a_query_when_only_the_escape_of_its_terminator_was_sent() {
    let mut s = state();
    s.feed(b"\x1b]11;?\x1b");
    s.feed(b"\\z");
    assert_eq!(s.replay_for(Some(7)).data, b"\x18z");
}

#[test]
fn resume_rewrites_a_kitty_image_whose_head_was_already_sent() {
    let mut s = state();
    s.feed(b"\x1b_Gi=1,a=");
    s.feed(b"T;eA==\x1b\\");
    assert_eq!(s.replay_for(Some(9)).data, b"T,q=2;eA==\x1b\\");
}

#[test]
fn resume_cancels_a_color_request_with_a_query_whose_head_was_already_sent() {
    let mut s = state();
    s.feed(b"\x1b]1");
    s.feed(b"0;?;blue\x07");
    assert_eq!(s.replay_for(Some(3)).data, b"\x18");
}

#[test]
fn resume_continues_a_normal_sequence_whose_head_was_already_sent() {
    let mut s = state();
    s.feed(b"x\x1b[3");
    s.feed(b"1my");
    assert_eq!(s.replay_for(Some(4)).data, b"1my");
}

#[test]
fn target_continuation_keeps_queries_but_not_what_nobody_should_answer() {
    let mut s = state();
    s.feed(b"first");
    s.feed(b"a\x1b[>0q\x1b[?2048h\x1b[18tb");
    assert_eq!(s.since_for_target(5), Some(b"a\x1b[>0qb".to_vec()));
}

#[test]
fn target_continuation_keeps_focus_reporting_switches() {
    let mut s = state();
    s.feed(b"first");
    s.feed(b"\x1b[?1004hx\x1b[?1004l");
    assert_eq!(
        s.since_for_target(5),
        Some(b"\x1b[?1004hx\x1b[?1004l".to_vec())
    );
}

#[test]
fn target_continuation_cancels_a_size_query_whose_head_was_already_sent() {
    let mut s = state();
    s.feed(b"x\x1b[1");
    s.feed(b"8ty");
    assert_eq!(s.since_for_target(4), Some(b"\x18y".to_vec()));
}

#[test]
fn feed_collects_text_area_size_queries() {
    let mut s = state();
    s.feed(b"\x1b[18t");
    assert_eq!(s.take_size_queries(), vec![SizeQuery::TextArea]);
    assert!(s.take_size_queries().is_empty());
}

#[test]
fn resume_from_unknown_offset_falls_back_to_full_replay() {
    let mut s = state();
    s.feed(b"abc");
    let replay = s.replay_for(Some(99));
    assert!(replay.full);
    assert_eq!(replay.data, b"abc");
}

#[test]
fn feed_reports_screen_clears() {
    let mut s = state();
    assert!(!s.feed(b"abc"));
    assert!(s.feed(b"\x1b[2J"));
}

#[test]
fn clear_history_from_output_empties_the_replay_history() {
    let mut s = state();
    s.feed(b"old\n\x1b[3Jnew");
    assert_eq!(s.replay_for(None).data, b"new");
}
