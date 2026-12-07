use super::*;

fn display(input: &[u8]) -> Vec<u8> {
    keep_allowed(input, Allow::Display)
}

fn others(input: &[u8]) -> Vec<u8> {
    keep_allowed(input, Allow::DisplayAndInput { focus_on: false })
}

fn assert_kept(f: fn(&[u8]) -> Vec<u8>, input: &[u8]) {
    assert_eq!(f(input), input, "{}", String::from_utf8_lossy(input));
}

fn assert_dropped(f: fn(&[u8]) -> Vec<u8>, input: &[u8]) {
    assert_eq!(f(input), b"", "{}", String::from_utf8_lossy(input));
}

#[test]
fn display_keeps_text_and_line_breaks() {
    assert_kept(display, b"hello\r\n");
    assert_kept(display, "あ😀".as_bytes());
    assert_kept(display, b"\xc2\xa0");
}

#[test]
fn display_drops_control_characters_that_do_not_draw() {
    for input in [
        &b"a\x07b"[..],
        b"a\x05b",
        b"a\x00b",
        b"a\x18b",
        b"a\x1ab",
        b"a\x7fb",
    ] {
        assert_eq!(display(input), b"ab", "{input:?}");
    }
}

#[test]
fn display_keeps_control_characters_that_move_the_cursor_or_switch_charsets() {
    assert_kept(display, b"\x08\t\x0b\x0c\x0e\x0f");
}

#[test]
fn display_parses_utf8_encoded_c1_controls() {
    assert_eq!(display(b"a\xc2\x9b6nb"), b"ab");
    assert_eq!(display(b"a\xc2\x9d52;c;aGk=\x07b"), b"ab");
    assert_eq!(display(b"\xc2\x9b1m"), b"\x1b[1m");
}

#[test]
fn display_keeps_escape_sequences_that_move_the_cursor_or_switch_charsets() {
    assert_kept(
        display,
        b"\x1b7\x1b8\x1b6\x1b9\x1bD\x1bE\x1bM\x1bH\x1bn\x1bo\x1b~\x1b}\x1b|",
    );
    assert_kept(display, b"\x1b(0\x1b)B\x1b*A\x1b+<\x1b(%5");
    assert_kept(display, b"\x1b#8\x1b#6");
}

#[test]
fn display_drops_other_escape_sequences() {
    for input in [&b"\x1bZ"[..], b"\x1b%G", b"\x1bc", b"\x1b=", b"\x1b>"] {
        assert_dropped(display, input);
    }
}

#[test]
fn display_keeps_a_lone_string_terminator() {
    assert_kept(display, b"a\x1b\\b");
}

#[test]
fn display_drops_iterm2_clipboard_copy_commands_but_keeps_the_text() {
    assert_eq!(
        display(b"x\x1b]1337;CopyToClipboard=\x07text\x1b]1337;EndCopy\x07y"),
        b"xtexty"
    );
}

#[test]
fn a_dropped_string_followed_by_a_lone_escape_leaves_the_escape() {
    assert_eq!(display(b"\x1b]52;c;?\x1b"), b"\x1b");
    assert_kept(display, b"\x1b]0;t\x1b");
}

#[test]
fn string_rest_scan_is_the_position_after_the_terminator() {
    let open = RestScan::Open { pending: false };
    assert_eq!(string_rest_scan(b"AAA\x07z", true), RestScan::Ended(4));
    assert_eq!(string_rest_scan(b"AAA\x07z", false), open);
    assert_eq!(string_rest_scan(b"AAA\x1b\\z", false), RestScan::Ended(5));
    assert_eq!(string_rest_scan(b"AAA\x1b[1m", false), RestScan::Ended(3));
    assert_eq!(string_rest_scan(b"AAA\x18z", false), RestScan::Ended(4));
    assert_eq!(string_rest_scan(b"AAA", true), open);
    assert_eq!(string_rest_scan(b"A\xc2\x9cz", false), RestScan::Ended(3));
    assert_eq!(
        string_rest_scan(b"AAA\xc2", false),
        RestScan::Open { pending: true }
    );
}

#[test]
fn display_drops_screen_window_names_with_their_text() {
    assert_eq!(display(b"\x1bkname\x1b\\X"), b"X");
}

#[test]
fn display_keeps_sgr_including_colon_forms() {
    assert_kept(display, b"\x1b[1;31mX\x1b[0m");
    assert_kept(display, b"\x1b[38:2::255:0:0m\x1b[4:3m\x1b[58:5:1m");
}

#[test]
fn display_keeps_cursor_movement_and_erasing() {
    assert_kept(
        display,
        b"\x1b[2J\x1b[H\x1b[K\x1b[10;20H\x1b[3A\x1b[5G\x1b[2d\x1b[@\x1b[P\x1b[L\x1b[M\x1b[X\x1b[S\x1b[T\x1b[b\x1b[3J",
    );
    assert_kept(display, b"\x1b[5;20r\x1b[r");
    assert_kept(display, b"\x1b[?J\x1b[?K");
}

#[test]
fn display_keeps_cursor_save_and_left_right_margins() {
    assert_kept(display, b"\x1b[s\x1b[u\x1b[2;30s");
    assert_dropped(display, b"\x1b[1u");
}

#[test]
fn display_keeps_only_insert_mode_among_ansi_modes() {
    assert_kept(display, b"\x1b[4h\x1b[4l");
    assert_dropped(display, b"\x1b[20h");
    assert_eq!(display(b"\x1b[4;20h"), b"\x1b[4h");
}

#[test]
fn display_keeps_display_dec_modes() {
    assert_kept(
        display,
        b"\x1b[?25l\x1b[?25h\x1b[?7l\x1b[?6h\x1b[?5h\x1b[?12h\x1b[?45h\x1b[?69h",
    );
    assert_kept(display, b"\x1b[?1049h\x1b[?1047l\x1b[?47h\x1b[?1048h");
}

#[test]
fn display_drops_input_report_and_unknown_dec_modes() {
    for input in [
        &b"\x1b[?1000h"[..],
        b"\x1b[?1006h",
        b"\x1b[?2004h",
        b"\x1b[?1h",
        b"\x1b[?1004h",
        b"\x1b[?2031h",
        b"\x1b[?2048h",
        b"\x1b[?3h",
        b"\x1b[?2026h",
    ] {
        assert_dropped(display, input);
    }
}

#[test]
fn display_keeps_only_allowed_modes_from_a_mixed_list() {
    assert_eq!(display(b"\x1b[?25;1000h"), b"\x1b[?25h");
}

#[test]
fn display_keeps_cursor_shape_soft_reset_protection_and_shifts() {
    assert_kept(
        display,
        b"\x1b[2 q\x1b[!p\x1b[1\"q\x1b[2 @\x1b[2 A\x1b[2'}\x1b[2'~",
    );
}

#[test]
fn display_keeps_rectangular_area_operations() {
    assert_kept(
        display,
        b"\x1b[1;1;5;5$x\x1b[1;1;5;5$z\x1b[1;1;5;5${\x1b[1;1;5;5;1;1;1$v\x1b[1;1;5;5;1$r\x1b[1;1;5;5;1$t",
    );
}

#[test]
fn display_keeps_only_title_stack_window_operations() {
    assert_kept(display, b"\x1b[22;0t\x1b[23;0t");
    assert_dropped(display, b"\x1b[8;24;80t\x1b[18t\x1b[1t");
}

#[test]
fn display_drops_queries() {
    assert_dropped(
        display,
        b"\x1b[c\x1b[>c\x1b[6n\x1b[?6n\x1b[>0q\x1b[?u\x1b[?2026$p\x1b[?996n\x1b[?1;1;0S\x1b[x\x1b[1;1;1;1;1;1*y",
    );
}

#[test]
fn display_drops_keyboard_protocols() {
    assert_dropped(
        display,
        b"\x1b[>1u\x1b[<u\x1b[=1u\x1b[>4;1m\x1b[>4m\x1b[>m\x1b[>4n",
    );
}

#[test]
fn display_drops_unknown_and_malformed_csi() {
    for input in [&b"\x1b[99z"[..], b"\x1b[>5;6Q", b"\x1b[1?m"] {
        assert_dropped(display, input);
    }
}

#[test]
fn display_runs_control_characters_inside_csi_separately() {
    assert_eq!(display(b"\x1b[1\x07m"), b"\x1b[1m");
    assert_eq!(display(b"\x1b[1\x08m"), b"\x08\x1b[1m");
    assert_eq!(display(b"\x1b[1\x7fm"), b"\x1b[1m");
}

#[test]
fn display_keeps_titles_links_text_sizing_and_prompt_marks() {
    assert_kept(
        display,
        b"\x1b]0;t\x07\x1b]2;t\x1b\\\x1b]8;;http://x\x07L\x1b]8;;\x07\x1b]133;A\x07\x1b]66;s=2;x\x07",
    );
}

#[test]
fn display_drops_cwd_and_vscode_shell_integration() {
    assert_dropped(display, b"\x1b]7;file:///x\x07\x1b]633;A\x07");
}

#[test]
fn display_keeps_color_settings_but_not_color_queries() {
    assert_kept(
        display,
        b"\x1b]11;#000000\x07\x1b]4;1;red\x07\x1b]104\x07\x1b]110\x07\x1b]5;0;red\x07",
    );
    assert_dropped(display, b"\x1b]11;?\x07");
    assert_dropped(display, b"\x1b]4;1;?\x07");
}

#[test]
fn display_drops_notifications_clipboard_and_progress() {
    assert_dropped(
        display,
        b"\x1b]9;x\x07\x1b]99;;x\x07\x1b]777;notify;a;b\x07\x1b]52;c;aGk=\x07\x1b]9;4;1;50\x07",
    );
}

#[test]
fn display_keeps_only_inline_iterm2_images() {
    assert_kept(display, b"\x1b]1337;File=inline=1:aGk=\x07");
    assert_kept(display, b"\x1b]1337;File=name=eA==;inline=1:aGk=\x07");
    for input in [
        &b"\x1b]1337;File=name=eA==:aGk=\x07"[..],
        b"\x1b]1337;SetUserVar=a=Yg==\x07",
        b"\x1b]1337;ClearScrollback\x07",
        b"\x1b]1337;MultipartFile=size=2\x07",
    ] {
        assert_dropped(display, input);
    }
}

#[test]
fn display_keeps_multipart_inline_images_and_file_parts() {
    assert_kept(
        display,
        b"\x1b]1337;MultipartFile=inline=1\x07\x1b]1337;FilePart=aGk=\x07\x1b]1337;FileEnd\x07",
    );
}

#[test]
fn display_keeps_file_parts_whatever_came_before() {
    assert_eq!(
        display(
            b"\x1b]1337;MultipartFile=size=2\x07\x1b]1337;FilePart=aGk=\x07\x1b]1337;FileEnd\x07"
        ),
        b"\x1b]1337;FilePart=aGk=\x07\x1b]1337;FileEnd\x07"
    );
}

#[test]
fn display_keeps_sixel_but_not_other_dcs() {
    assert_kept(display, b"\x1bPq#0;2;0;0;0#0~~\x1b\\");
    assert_kept(display, b"\x1bP0;1;0q~\x1b\\");
    assert_dropped(display, b"\x1bP$qm\x1b\\");
    assert_dropped(display, b"\x1bP+q544e\x1b\\");
}

#[test]
fn display_keeps_kitty_images_without_responses() {
    assert_eq!(
        display(b"\x1b_Ga=T,f=100;eA==\x1b\\"),
        b"\x1b_Ga=T,f=100,q=2;eA==\x1b\\"
    );
    assert_eq!(
        display(b"\x1b_Ga=T,q=1;eA==\x1b\\"),
        b"\x1b_Ga=T,q=2;eA==\x1b\\"
    );
    assert_kept(display, b"\x1b_Ga=T,q=2;eA==\x1b\\");
    assert_eq!(
        display(b"\x1b_Gm=0;eA==\x1b\\"),
        b"\x1b_Gm=0,q=2;eA==\x1b\\"
    );
    assert_dropped(display, b"\x1b_Ga=q,i=1;eA==\x1b\\");
    assert_dropped(display, b"\x1b_x\x1b\\");
}

#[test]
fn display_rewraps_tmux_passthrough_with_the_same_allowlist() {
    assert_kept(display, b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\");
    assert_dropped(display, b"\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\");
    assert_eq!(
        display(b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\x1b[6n\x1b\\"),
        b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\"
    );
}

#[test]
fn display_drops_pm_and_sos() {
    assert_dropped(display, b"\x1b^x\x1b\\\x1bXx\x1b\\");
}

#[test]
fn display_drops_interrupted_sequences_entirely() {
    assert_eq!(display(b"\x1b]0;t\x18X"), b"X");
    assert_eq!(display(b"\x1b[1\x1b[6nHello"), b"Hello");
}

#[test]
fn a_kept_string_ended_by_a_dropped_sequence_is_ended_with_st() {
    assert_eq!(display(b"\x1b]0;t\x1b[6nX"), b"\x1b]0;t\x1b\\X");
}

#[test]
fn a_kept_string_ended_by_a_kept_sequence_is_left_as_it_is() {
    assert_kept(display, b"\x1b]0;t\x1b[1mX");
}

#[test]
fn an_unfinished_sequence_at_the_end_is_left_as_it_is() {
    for input in [
        &b"abc\x1b[?10"[..],
        b"abc\x1b]52;c;aGk",
        b"abc\x1b",
        b"abc\xc2",
    ] {
        assert_kept(display, input);
    }
}

#[test]
fn others_receive_everything_display_keeps() {
    for input in [
        &b"hello\r\n"[..],
        b"\x1b[38:2::255:0:0m",
        b"\x1b]0;t\x07\x1b]8;;http://x\x07L\x1b]8;;\x07",
        b"\x1bPq#0;2;0;0;0#0~~\x1b\\",
    ] {
        assert_kept(others, input);
    }
}

#[test]
fn others_receive_input_modes() {
    assert_kept(
        others,
        b"\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1h\x1b[?66h\x1b[?67h\x1b[?9h\x1b[?1007h\x1b[?1034h\x1b[?1036h\x1b[?1039h\x1b[?1016l",
    );
    assert_kept(others, b"\x1b=\x1b>");
}

#[test]
fn others_receive_keyboard_protocols_but_not_their_queries() {
    assert_kept(
        others,
        b"\x1b[>1u\x1b[<u\x1b[=1;1u\x1b[>4;1m\x1b[>4m\x1b[>m\x1b[>4n\x1b[>n",
    );
    assert_dropped(others, b"\x1b[?u");
    assert_dropped(others, b"\x1b[?4m");
}

#[test]
fn others_receive_focus_reporting_enables_only_while_it_is_on() {
    assert_dropped(others, b"\x1b[?1004h");
    let input = b"\x1b[?1004h";
    assert_eq!(
        keep_allowed(input, Allow::DisplayAndInput { focus_on: true }),
        input
    );
    assert_eq!(others(b"\x1b[?2004;1004h"), b"\x1b[?2004h");
}

#[test]
fn others_never_receive_report_mode_enables_but_receive_disables() {
    assert_dropped(others, b"\x1b[?2031h\x1b[?2048h");
    assert_kept(others, b"\x1b[?2031l\x1b[?2048l");
}

#[test]
fn others_receive_reset_and_synchronized_output() {
    assert_kept(others, b"\x1bc\x1b[?2026h\x1b[?2026l");
}

#[test]
fn others_do_not_receive_what_only_the_user_needs() {
    assert_dropped(
        others,
        b"\x1b]9;4;1;50\x07\x1b]9;9;/tmp\x07\x1b]7;file:///x\x07",
    );
    assert_dropped(
        others,
        b"\x1b]9;x\x07\x1b]99;;x\x07\x1b]777;notify;a;b\x07\x1b]52;c;aGk=\x07",
    );
    assert_eq!(others(b"a\x07b"), b"ab");
}

#[test]
fn others_do_not_receive_queries() {
    assert_dropped(
        others,
        b"\x1b[c\x1b[>c\x1b[6n\x1b[?6n\x1b[>0q\x1b[?u\x1b[?2026$p\x1b[?996n\x1b[?1;1;0S\x1b[x\x1b[1;1;1;1;1;1*y",
    );
}

#[test]
fn others_do_not_receive_xtrestore() {
    assert_dropped(others, b"\x1b[?1000;2031r");
}

#[test]
fn may_change_is_false_only_for_bytes_that_are_always_kept() {
    assert!(!may_change(b"hello\r\n\t\x08"));
    assert!(!may_change("あ\u{a0}".as_bytes()));
    for input in [&b"a\x07b"[..], b"a\x1b", b"a\xc2\x9bb", b"a\xc2", b"\x7f"] {
        assert!(may_change(input), "{input:?}");
    }
}

#[test]
fn a_chunk_ending_inside_a_tmux_passthrough_is_held_back() {
    assert_eq!(display(b"abc\x1bPtmux;\x1b\x1b[6n"), b"abc");
    assert_eq!(display(b"abc\x1bPtmux;\x1b\x1b[c\x1b"), b"abc");
}

#[test]
fn utf8_c1_controls_end_a_string() {
    assert_eq!(display(b"\x1b]0;t\xc2\x9b6nX"), b"\x1b]0;t\x1b\\X");
    assert_eq!(
        display(b"\x1b]0;t\xc2\x9d52;c;aGk=\x07X"),
        b"\x1b]0;t\x1b\\X"
    );
    assert_eq!(display(b"\x1b]0;a\xc2\x85b"), b"\x1b]0;a\x1bEb");
    assert_eq!(
        display(b"\x1b_Gi=1\xc2\x9b6n\x1b\\"),
        b"\x1b_Gi=1,q=2\x1b\\\x1b\\"
    );
}

#[test]
fn a_csi_with_parameters_after_intermediates_is_ignored_to_its_end() {
    assert_eq!(display(b"\x1b[ 1qX"), b"X");
}

#[test]
fn non_ascii_text_ends_a_csi_and_stays_as_text() {
    assert_eq!(display("\x1b[1あX".as_bytes()), "あX".as_bytes());
}

#[test]
fn delete_inside_an_escape_sequence_is_ignored() {
    assert_eq!(display(b"\x1b(\x7f0"), b"\x1b(0");
}

#[test]
fn controls_between_escape_and_its_kind_run_separately() {
    assert_eq!(display(b"\x1b\x08[31mX"), b"\x08\x1b[31mX");
    assert_eq!(display(b"a\x1b\x7f[6nb"), b"ab");
    assert_eq!(display(b"a\x1b\x08]52;c;aGk=\x07b"), b"a\x08b");
    assert_eq!(display(b"a\x1b\x00\x1b[1m"), b"a\x1b[1m");
}

#[test]
fn an_escape_followed_only_by_controls_is_unfinished() {
    for (before, open) in [
        (&b"x\x1b\x08"[..], &b"\x1b\x08"[..]),
        (b"x\x1b\x7f", b"\x1b\x7f"),
        (b"x\x1b\x08[6", b"\x1b\x08[6"),
        (b"x\x1b\x08[6n", b""),
    ] {
        assert_eq!(open_sequence_tail(before), open, "{before:?}");
    }
}

#[test]
fn delete_inside_a_csi_does_not_hide_an_in_band_resize_enable() {
    assert_eq!(strip_in_band_resize_enables(b"\x1b[?2048\x7fh"), b"");
}

#[test]
fn target_does_not_receive_in_band_resize_enables_written_with_utf8_c1() {
    assert_eq!(strip_in_band_resize_enables(b"a\xc2\x9b?2048hb"), b"ab");
}

#[test]
fn target_does_not_receive_in_band_resize_enables() {
    assert_eq!(strip_in_band_resize_enables(b"a\x1b[?2048hb"), b"ab");
    assert_eq!(
        strip_in_band_resize_enables(b"\x1b[?1000;2048h"),
        b"\x1b[?1000h"
    );
    assert_eq!(strip_in_band_resize_enables(b"\x1b[?2048r"), b"");
    for input in [&b"\x1b[?2048l"[..], b"\x1b[?2031h", b"\x1b[6n"] {
        assert_eq!(strip_in_band_resize_enables(input), input);
    }
}

#[test]
fn strips_only_size_queries_the_server_answers() {
    assert_eq!(
        strip_server_answered(b"a\x1b[18tb\x1b[19tc\x1b[16t\x1b[8;24;80t"),
        b"abc\x1b[16t\x1b[8;24;80t"
    );
}

#[test]
fn keeps_an_overlong_size_query_that_the_server_does_not_count() {
    let mut query = b"\x1b[18;".to_vec();
    query.extend(std::iter::repeat_n(b'1', 300));
    query.push(b't');
    assert_eq!(strip_server_answered(&query), query);
}

#[test]
fn open_sequence_tail_is_the_unfinished_sequence_at_the_end() {
    for (before, open) in [
        (&b"abc"[..], &b""[..]),
        (b"x\x1b[>", b"\x1b[>"),
        (b"x\x1b[31m", b""),
        (b"\x1b]0;t\x07", b""),
        (b"\x1b]11;", b"\x1b]11;"),
        (b"\x1bP$q", b"\x1bP$q"),
        (b"\x1bP$qm\x1b\\", b""),
        (b"\x1b_Ga=q", b"\x1b_Ga=q"),
        (b"\x1b", b"\x1b"),
        (b"\x1b(", b"\x1b("),
        (b"\x1b(%", b"\x1b(%"),
        (b"x\x1bPtmux;\x1b\x1b[6n", b"\x1bPtmux;\x1b\x1b[6n"),
        (b"x\x1bPtmux;\x1b\x1b[6n\x1b\\", b""),
        (b"\x1b(B", b""),
        (b"\x1b7", b""),
        (b"\x1b]0;t\x1b\\", b""),
        (b"\x1b]11;?\x1b", b"\x1b]11;?\x1b"),
        (b"x\x1b[31m\x1b", b"\x1b"),
        (b"\x1b]0;t\x18", b""),
        (b"\x1b[3\x18", b""),
        (b"\x1bPq#0\x1a", b""),
        (b"\x1b]0;t\x1b\x1b", b"\x1b"),
        (b"a\xc2", b"\xc2"),
        (b"a\xc2\x9b6", b"\xc2\x9b6"),
        (b"a\xc2\x9b6n", b""),
        (b"\x1b]0;\xc2", b"\x1b]0;\xc2"),
    ] {
        assert_eq!(
            open_sequence_tail(before),
            open,
            "{}",
            String::from_utf8_lossy(before)
        );
    }
}

#[test]
fn a_long_run_of_escapes_does_not_overflow_the_stack() {
    let input = vec![0x1b; 1_000_000];
    assert_eq!(open_sequence_tail(&input), b"\x1b");
}

#[test]
fn controls_inside_an_unfinished_sequence_are_held_back() {
    assert_eq!(others(b"x\x1b[1\x05"), b"x\x1b[1");
    assert_eq!(others(b"a\x1b\x07"), b"a\x1b");
    assert_eq!(display(b"a\x1b]0;t\x07"), b"a\x1b]0;t\x07");
    assert_eq!(display(b"a\x1b]0;t\x05"), b"a\x1b]0;t");
}

#[test]
fn a_tmux_passthrough_needs_its_opener_without_controls_inside() {
    assert_eq!(others(b"\x1b\x08Ptmux;x\x1b\\z"), b"\x08z");
}

#[test]
fn passthrough_rest_scan_follows_doubled_escapes_across_calls() {
    let open = |pending| RestScan::Open { pending };
    assert_eq!(passthrough_rest_scan(b"ab"), open(false));
    assert_eq!(passthrough_rest_scan(b"ab\x1b"), open(true));
    assert_eq!(passthrough_rest_scan(b"\x1b\x1b[6n"), open(false));
    assert_eq!(passthrough_rest_scan(b"a\x1b\\z"), RestScan::Ended(3));
    assert_eq!(passthrough_rest_scan(b"a\x1bz"), RestScan::Ended(1));
    assert_eq!(passthrough_rest_scan(b"a\x18z"), RestScan::Ended(2));
}

#[test]
fn the_kind_of_a_sequence_skips_controls_after_the_escape() {
    assert_eq!(sequence_kind_of(b"\x1b\x00]52;"), (Some(b']'), 3));
    assert_eq!(sequence_kind_of(b"\x1b\x08\x7fPq"), (Some(b'P'), 4));
    assert_eq!(sequence_kind_of(b"\xc2\x9d0;"), (Some(b']'), 2));
    assert_eq!(sequence_kind_of(b"\x1b"), (None, 2));
}

#[test]
fn a_kept_string_before_a_held_back_passthrough_is_ended() {
    assert_eq!(
        others(b"\x1b]0;t\x1bPtmux;\x1b\x1b]52;c;aGk="),
        b"\x1b]0;t\x1b\\"
    );
}

#[test]
fn controls_in_an_escape_cut_off_after_its_intermediates_still_run() {
    assert_eq!(others(b"\x1b(\x08\x1b[1m"), b"\x08\x1b[1m");
}

#[test]
fn a_long_string_cut_off_by_a_dropped_sequence_is_ended() {
    let mut input = b"\x1bPq".to_vec();
    input.extend(std::iter::repeat_n(b'#', 100_000));
    let mut expected = input.clone();
    input.extend_from_slice(b"\x1b[6nText");
    expected.extend_from_slice(b"\x1b\\Text");
    assert_eq!(display(&input), expected);
}
