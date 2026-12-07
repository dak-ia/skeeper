use super::*;

fn feed_chunks(t: &mut ModeTracker, chunks: &[&[u8]]) -> Vec<Vec<HistoryOp>> {
    chunks.iter().map(|c| t.feed(c)).collect()
}

fn tracker_after(chunks: &[&[u8]]) -> ModeTracker {
    let mut t = ModeTracker::new();
    feed_chunks(&mut t, chunks);
    t
}

fn appended(ops: &[HistoryOp]) -> Vec<u8> {
    let mut out = Vec::new();
    for op in ops {
        if let HistoryOp::Append(b) = op {
            out.extend_from_slice(b);
        }
    }
    out
}

fn appended_per_chunk(chunks: &[&[u8]]) -> Vec<Vec<u8>> {
    let mut t = ModeTracker::new();
    feed_chunks(&mut t, chunks)
        .iter()
        .map(|ops| appended(ops))
        .collect()
}

// ---- モード追跡 ----

#[test]
fn a_csi_written_as_a_utf8_c1_is_tracked() {
    let t = tracker_after(&[b"\xc2\x9b?1000h"]);
    assert!(t.dec_mode(1000));
    let t = tracker_after(&[b"\xc2", b"\x9b?1000h"]);
    assert!(t.dec_mode(1000));
}

#[test]
fn a_utf8_c1_string_hides_its_contents_until_it_ends() {
    let t = tracker_after(&[b"\xc2\x9d0;\x1b[?1000h"]);
    assert!(t.dec_mode(1000));
    let t = tracker_after(&[b"\xc2\x9d0;[?1000h\xc2\x9c"]);
    assert!(!t.dec_mode(1000));
    let t = tracker_after(&[b"\xc2\x9d0;t\xc2\x9b?1000h"]);
    assert!(t.dec_mode(1000));
}

#[test]
fn ordinary_characters_starting_with_0xc2_stay_in_the_history() {
    assert_eq!(
        appended_per_chunk(&[b"a\xc2", b"\xb0b"]).concat(),
        "a°b".as_bytes()
    );
    let mut t = ModeTracker::new();
    assert_eq!(
        appended(&t.feed(b"\x1b]0;\xc2\xb0\x07x")),
        "\x1b]0;°\x07x".as_bytes()
    );
}

#[test]
fn reverse_wraparound_is_tracked_and_reset_on_detach() {
    let t = tracker_after(&[b"\x1b[?45h"]);
    assert!(contains(&t.restore_sequence(), b"\x1b[?45h"));
    assert!(contains(&t.reset_sequence(), b"\x1b[?45l"));
}

#[test]
fn plain_text_leaves_all_modes_at_default() {
    let t = tracker_after(&[b"hello"]);
    assert_eq!(t.alt_screen(), None);
    assert!(t.dec_mode(25));
    assert!(!t.dec_mode(1000));
    assert!(!t.keypad_application());
    assert_eq!(t.scroll_region(), None);
    assert_eq!(t.restore_sequence(), b"");
}

#[test]
fn tracks_entering_and_leaving_alt_screen_1049() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[?1049h");
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
    t.feed(b"\x1b[?1049l");
    assert_eq!(t.alt_screen(), None);
}

#[test]
fn records_how_alt_screen_was_entered() {
    assert_eq!(
        tracker_after(&[b"\x1b[?1047h"]).alt_screen(),
        Some(AltScreen::Mode1047)
    );
    assert_eq!(
        tracker_after(&[b"\x1b[?47h"]).alt_screen(),
        Some(AltScreen::Mode47)
    );
}

#[test]
fn applies_every_parameter_of_a_combined_decset() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[?1000;1006h");
    assert!(t.dec_mode(1000));
    assert!(t.dec_mode(1006));
    t.feed(b"\x1b[?1000;1006l");
    assert!(!t.dec_mode(1000));
    assert!(!t.dec_mode(1006));
}

#[test]
fn sequence_split_across_chunks_takes_effect_when_completed() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[?10");
    assert_eq!(t.alt_screen(), None);
    t.feed(b"49h");
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
}

#[test]
fn sequence_split_right_after_esc_is_parsed() {
    let t = tracker_after(&[b"\x1b", b"[?1049h"]);
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
}

#[test]
fn non_private_1049_does_not_enter_alt_screen() {
    assert_eq!(tracker_after(&[b"\x1b[1049h"]).alt_screen(), None);
}

#[test]
fn csi_like_bytes_inside_dcs_split_across_chunks_are_ignored() {
    let t = tracker_after(&[b"\x1bP+q", b"[?1049h", b"\x1b\\"]);
    assert_eq!(t.alt_screen(), None);
}

#[test]
fn csi_right_after_dcs_terminator_is_parsed() {
    let t = tracker_after(&[b"\x1bP+q\x1b\\\x1b[?1049h"]);
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
}

#[test]
fn can_and_sub_abort_a_csi_sequence() {
    assert_eq!(tracker_after(&[b"\x1b[?10\x1849h"]).alt_screen(), None);
    assert_eq!(tracker_after(&[b"\x1b[?10\x1a49h"]).alt_screen(), None);
}

#[test]
fn other_c0_controls_do_not_abort_a_csi_sequence() {
    let t = tracker_after(&[b"\x1b[?10\n49h"]);
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
}

#[test]
fn esc_inside_csi_starts_a_new_sequence() {
    let t = tracker_after(&[b"\x1b[?10\x1b[?25l"]);
    assert_eq!(t.alt_screen(), None);
    assert!(!t.dec_mode(25));
}

#[test]
fn tracks_keypad_application_mode() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b=");
    assert!(t.keypad_application());
    t.feed(b"\x1b>");
    assert!(!t.keypad_application());
}

#[test]
fn tracks_scroll_region() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[5;20r");
    assert_eq!(t.scroll_region(), Some(&b"5;20"[..]));
    t.feed(b"\x1b[r");
    assert_eq!(t.scroll_region(), None);
}

#[test]
fn xtsave_xtrestore_and_decrqm_do_not_change_state() {
    for input in [&b"\x1b[?25r"[..], b"\x1b[?1049s", b"\x1b[?1049$p"] {
        let t = tracker_after(&[input]);
        assert_eq!(t.scroll_region(), None, "{input:?}");
        assert_eq!(t.alt_screen(), None, "{input:?}");
        assert!(t.dec_mode(25), "{input:?}");
        assert_eq!(t.restore_sequence(), b"", "{input:?}");
    }
}

#[test]
fn kitty_keyboard_push_and_pop() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[>1u");
    assert_eq!(t.kitty_main(), &[1]);
    t.feed(b"\x1b[<u");
    assert_eq!(t.kitty_main(), &[] as &[u32]);
}

#[test]
fn kitty_keyboard_pop_with_count() {
    let t = tracker_after(&[b"\x1b[>1u\x1b[>5u", b"\x1b[<2u"]);
    assert_eq!(t.kitty_main(), &[] as &[u32]);
}

#[test]
fn kitty_keyboard_set_modes_modify_the_top_entry() {
    assert_eq!(tracker_after(&[b"\x1b[>1u\x1b[=8;1u"]).kitty_main(), &[8]);
    assert_eq!(tracker_after(&[b"\x1b[>1u\x1b[=8;2u"]).kitty_main(), &[9]);
    assert_eq!(tracker_after(&[b"\x1b[>1u\x1b[=1;3u"]).kitty_main(), &[0]);
}

#[test]
fn kitty_keyboard_pop_on_empty_stack_stays_empty() {
    assert_eq!(tracker_after(&[b"\x1b[<5u"]).kitty_main(), &[] as &[u32]);
}

#[test]
fn kitty_keyboard_stacks_are_per_screen() {
    let t = tracker_after(&[b"\x1b[>1u\x1b[?1049h\x1b[>3u"]);
    assert_eq!(t.kitty_main(), &[1]);
    assert_eq!(t.kitty_alt(), &[3]);
}

#[test]
fn tracks_modify_other_keys() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[>4;2m");
    assert_eq!(t.modify_other_keys(), 2);
    t.feed(b"\x1b[>4;0m");
    assert_eq!(t.modify_other_keys(), 0);
}

#[test]
fn all_modify_other_keys_reset_forms_set_zero() {
    for reset in [&b"\x1b[>4;m"[..], b"\x1b[>4m", b"\x1b[>4n"] {
        let t = tracker_after(&[b"\x1b[>4;2m", reset]);
        assert_eq!(t.modify_other_keys(), 0, "{reset:?}");
    }
}

#[test]
fn sgr_is_not_mistaken_for_modify_other_keys() {
    let t = tracker_after(&[b"\x1b[>4;2m\x1b[31m"]);
    assert_eq!(t.modify_other_keys(), 2);
}

#[test]
fn tracks_listed_dec_private_modes() {
    let t = tracker_after(&[
        b"\x1b[?1h\x1b[?5h\x1b[?6h\x1b[?7l\x1b[?9h\x1b[?12h\x1b[?1002h\x1b[?1003h",
        b"\x1b[?1004h\x1b[?1005h\x1b[?1015h\x1b[?1016h\x1b[?2004h\x1b[?2026h",
        b"\x1b[?2031h\x1b[?2048h",
    ]);
    for mode in [
        1, 5, 6, 9, 12, 1002, 1003, 1004, 1005, 1015, 1016, 2004, 2026, 2031, 2048,
    ] {
        assert!(t.dec_mode(mode), "?{mode}");
    }
    assert!(!t.dec_mode(7));
}

#[test]
fn tracks_insert_mode() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[4h");
    assert!(t.insert_mode());
    t.feed(b"\x1b[4l");
    assert!(!t.insert_mode());
}

#[test]
fn tracks_cursor_style() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[5 q");
    assert_eq!(t.cursor_style(), 5);
    t.feed(b"\x1b[0 q");
    assert_eq!(t.cursor_style(), 0);
}

#[test]
fn byte_0x9b_inside_utf8_is_not_treated_as_csi() {
    // U+06DB「ۛ」はUTF-8で0xDB 0x9B
    let t = tracker_after(&["ۛ?1049h".as_bytes()]);
    assert_eq!(t.alt_screen(), None);
}

#[test]
fn ris_resets_everything() {
    let t = tracker_after(&[
        b"\x1b[>1u\x1b[?1049h\x1b[>3u\x1b[?1000h\x1b[?25l\x1b=\x1b[5;20r\x1b[>4;2m\x1b[4h\x1b[5 q",
        b"\x1bc",
    ]);
    assert_eq!(t.alt_screen(), None);
    assert!(!t.dec_mode(1000));
    assert!(t.dec_mode(25));
    assert!(!t.keypad_application());
    assert_eq!(t.scroll_region(), None);
    assert_eq!(t.modify_other_keys(), 0);
    assert!(!t.insert_mode());
    assert_eq!(t.cursor_style(), 0);
    assert_eq!(t.kitty_main(), &[] as &[u32]);
    assert_eq!(t.kitty_alt(), &[] as &[u32]);
}

#[test]
fn decstr_resets_soft_modes_but_keeps_alt_screen_and_mouse() {
    let t = tracker_after(&[
        b"\x1b[?1049h\x1b[?1000h\x1b[?1h\x1b=\x1b[5;20r\x1b[?25l\x1b[4h\x1b[?6h",
        b"\x1b[!p",
    ]);
    assert!(!t.dec_mode(1));
    assert!(!t.keypad_application());
    assert_eq!(t.scroll_region(), None);
    assert!(t.dec_mode(25));
    assert!(!t.insert_mode());
    assert!(!t.dec_mode(6));
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
    assert!(t.dec_mode(1000));
}

#[test]
fn decstr_alone_adds_nothing_to_restore() {
    // DECSTR自体は履歴に残って再生されるので、触られていないモードまで明示する必要はない
    assert_eq!(tracker_after(&[b"\x1b[!p"]).restore_sequence(), b"");
}

#[test]
fn decstr_resets_touched_modes_back_to_default_in_restore() {
    let t = tracker_after(&[b"\x1b[?1h\x1b=", b"\x1b[!p"]);
    assert_eq!(t.restore_sequence(), b"\x1b[?1l\x1b>");
}

#[test]
fn restore_on_main_screen_does_not_emit_origin_mode_off() {
    assert_eq!(
        tracker_after(&[b"\x1b[?6h\x1b[?6l"]).restore_sequence(),
        b""
    );
    assert_eq!(
        tracker_after(&[b"\x1b[?6h"]).restore_sequence(),
        b"\x1b[?6h"
    );
}

#[test]
fn restore_in_alt_screen_emits_origin_mode_off_since_the_app_redraws() {
    // 代替画面中の?6lは履歴に残らないので、restoreで打ち消す必要がある
    let t = tracker_after(&[b"\x1b[?6h\x1b[?1049h\x1b[?6l"]);
    assert_eq!(t.restore_sequence(), b"\x1b[?1049h\x1b[?6l");
}

#[test]
fn restore_does_not_enable_in_band_resize_reports() {
    assert_eq!(tracker_after(&[b"\x1b[?2048h"]).restore_sequence(), b"");
    assert_eq!(
        tracker_after(&[b"\x1b[?1049h\x1b[?2048h"]).restore_sequence(),
        b"\x1b[?1049h"
    );
}

#[test]
fn track_updates_modes_like_feed() {
    let mut t = ModeTracker::new();
    t.track(b"a\x1b[?1049h\x1b[?10");
    t.track(b"00h");
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
    assert!(t.dec_mode(1000));
}

#[test]
fn entering_1049_twice_then_leaving_once_returns_to_main() {
    let t = tracker_after(&[b"\x1b[?1049h\x1b[?1049h\x1b[?1049l"]);
    assert_eq!(t.alt_screen(), None);
}

#[test]
fn entering_with_1047_and_leaving_with_1049_returns_to_main() {
    let t = tracker_after(&[b"\x1b[?1047h\x1b[?1049l"]);
    assert_eq!(t.alt_screen(), None);
}

#[test]
fn origin_mode_changed_inside_1047_or_47_is_written_to_history_on_leaving() {
    for (enter, leave) in [
        (&b"\x1b[?1047h"[..], &b"\x1b[?1047l"[..]),
        (b"\x1b[?47h", b"\x1b[?47l"),
    ] {
        let mut t = ModeTracker::new();
        let mut ops = t.feed(b"\x1b[?6h");
        ops.extend(t.feed(enter));
        ops.extend(t.feed(b"\x1b[?6l"));
        ops.extend(t.feed(leave));
        assert_eq!(appended(&ops), b"\x1b[?6h\x1b[?6l", "{enter:?}");
        assert!(!t.dec_mode(6));
    }
}

#[test]
fn origin_mode_unchanged_inside_1047_adds_nothing_to_history() {
    assert_eq!(
        appended_per_chunk(&[b"\x1b[?6h\x1b[?1047hX\x1b[?1047l"]),
        vec![b"\x1b[?6h".to_vec()]
    );
}

#[test]
fn leaving_1049_restores_origin_mode_saved_on_entering() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b[?6h\x1b[?1049h\x1b[?6l\x1b[?1049l");
    assert_eq!(appended(&ops), b"\x1b[?6h");
    assert!(t.dec_mode(6));
}

#[test]
fn restoring_origin_mode_depends_on_the_leaving_number() {
    // 1049で入っても1047で抜ければDECRCは起きない
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b[?1049h\x1b[?6h\x1b[?1047l");
    assert_eq!(appended(&ops), b"\x1b[?6h");
    assert!(t.dec_mode(6));
}

#[test]
fn origin_mode_in_the_same_sequence_as_leaving_alt_screen_is_reflected_in_history() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"\x1b[?1047h\x1b[?6h\x1b[?1047;6l")), b"");
    assert!(!t.dec_mode(6));

    let mut t = ModeTracker::new();
    assert_eq!(
        appended(&t.feed(b"\x1b[?6h\x1b[?1049h\x1b[?1049;6l")),
        b"\x1b[?6h\x1b[?6l"
    );
    assert!(!t.dec_mode(6));
}

#[test]
fn decsc_and_decrc_on_main_screen_restore_origin_mode() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b7\x1b[?6h\x1b8");
    assert_eq!(appended(&ops), b"\x1b7\x1b[?6h\x1b8");
    assert!(!t.dec_mode(6));
    assert_eq!(t.restore_sequence(), b"");
}

#[test]
fn origin_mode_around_rxvt_style_alt_screen_matches_the_terminal() {
    // rxvt系のterminfoはDECSCの後に47で入り、47で抜けてからDECRCする
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b7\x1b[?47h\x1b[?6h\x1b[?47l\x1b8");
    assert_eq!(appended(&ops), b"\x1b7\x1b[?6h\x1b8");
    assert!(!t.dec_mode(6));
}

#[test]
fn leaving_1049_on_main_screen_restores_origin_mode_like_decrc() {
    let mut t = ModeTracker::new();
    let input: &[u8] = b"\x1b[?6h\x1b7\x1b[?6l\x1b[?1049l";
    assert_eq!(appended(&t.feed(input)), input);
    assert!(t.dec_mode(6));
}

#[test]
fn origin_mode_set_just_before_entering_alt_in_one_sequence_is_kept_in_history() {
    // 後からattachした端末はrestoreの1049hで今のDECOMを保存するので、履歴でonにしておく必要がある
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"\x1b[?6;1049h")), b"\x1b[?6h");
    t.feed(b"\x1b[?1049l");
    assert!(t.dec_mode(6));
}

#[test]
fn ris_also_resets_the_saved_origin_mode() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b[?6h\x1b7\x1bc\x1b8");
    let mut expected = b"\x1b[?6h\x1b7".to_vec();
    expected.extend_from_slice(RIS_REPLACEMENT);
    expected.extend_from_slice(b"\x1b8");
    assert_eq!(appended(&ops), expected);
    assert!(!t.dec_mode(6));
}

#[test]
fn decstr_also_resets_the_saved_origin_mode_like_xterm() {
    let mut t = ModeTracker::new();
    let input: &[u8] = b"\x1b[?6h\x1b7\x1b[!p\x1b8";
    assert_eq!(appended(&t.feed(input)), input);
    assert!(!t.dec_mode(6));
}

#[test]
fn entering_1049_while_already_in_alt_saves_into_the_alt_screen_slot() {
    let t = tracker_after(&[b"\x1b[?1047h\x1b[?6h\x1b[?1049h\x1b[?6l\x1b8"]);
    assert!(t.dec_mode(6));
}

#[test]
fn reset_turns_origin_mode_off_after_leaving_alt_screen() {
    // 1049を抜けるときのDECRCで、入る前のDECOMに戻ってしまうため
    assert_eq!(
        tracker_after(&[b"\x1b[?6h\x1b[?1049h"]).reset_sequence(),
        with_always_reset(b"\x1b[?1049l\x1b[?6l")
    );
    assert_eq!(
        tracker_after(&[b"\x1b[?1049h\x1b[?6h"]).reset_sequence(),
        with_always_reset(b"\x1b[?1049l")
    );
    assert_eq!(
        tracker_after(&[b"\x1b[?1047h\x1b[?6h"]).reset_sequence(),
        with_always_reset(b"\x1b[?1047l\x1b[?6l")
    );
}

// ---- scrollbackに貯める分 ----

#[test]
fn alt_screen_output_is_not_kept_in_history() {
    assert_eq!(
        appended_per_chunk(&[b"a\x1b[?1049hALT\x1b[?1049lb"]),
        vec![b"ab".to_vec()]
    );
}

#[test]
fn alt_screen_output_split_across_chunks_is_not_kept() {
    assert_eq!(
        appended_per_chunk(&[b"a\x1b[?1049hAL", b"T\x1b[?1049lb"]),
        vec![b"a".to_vec(), b"b".to_vec()]
    );
}

#[test]
fn incomplete_sequence_is_held_until_completed() {
    assert_eq!(
        appended_per_chunk(&[b"a\x1b[?2", b"5lX"]),
        vec![b"a".to_vec(), b"\x1b[?25lX".to_vec()]
    );
}

#[test]
fn held_bytes_are_exposed_as_pending() {
    let mut t = ModeTracker::new();
    t.feed(b"a\x1b[?2");
    assert_eq!(t.pending(), b"\x1b[?2");
    t.feed(b"5l");
    assert_eq!(t.pending(), b"");
}

#[test]
fn mode_changes_inside_alt_screen_are_tracked_but_not_kept() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b[?1049h\x1b[?1000h\x1b[?1049l");
    assert_eq!(appended(&ops), b"");
    assert!(t.dec_mode(1000));
}

#[test]
fn alt_screen_1047_and_47_output_is_not_kept() {
    assert_eq!(
        appended_per_chunk(&[b"a\x1b[?1047hALT\x1b[?1047lb"]),
        vec![b"ab".to_vec()]
    );
    assert_eq!(
        appended_per_chunk(&[b"a\x1b[?47hALT\x1b[?47lb"]),
        vec![b"ab".to_vec()]
    );
}

#[test]
fn restore_does_not_enable_color_scheme_reports() {
    assert_eq!(tracker_after(&[b"\x1b[?2031h"]).restore_sequence(), b"");
}

#[test]
fn enabling_color_scheme_reports_is_not_kept_in_history_but_tracked() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"a\x1b[?2031hb")), b"ab");
    assert_eq!(appended(&t.feed(b"\x1b[?2031;1000h")), b"\x1b[?1000h");
    assert!(t.dec_mode(2031) && t.dec_mode(1000));
    assert_eq!(appended(&t.feed(b"\x1b[?2031l")), b"\x1b[?2031l");
}

#[test]
fn enabling_in_band_resize_is_not_kept_in_history_but_tracked() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"a\x1b[?2048hb")), b"ab");
    assert!(t.dec_mode(2048));
}

#[test]
fn in_band_resize_is_removed_from_combined_params_in_history() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"\x1b[?1000;2048h")), b"\x1b[?1000h");
    assert_eq!(appended(&t.feed(b"\x1b[?2048;1006h")), b"\x1b[?1006h");
    assert!(t.dec_mode(1000) && t.dec_mode(1006) && t.dec_mode(2048));
}

#[test]
fn focus_reporting_switches_are_not_kept_in_history_but_tracked() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"x\x1b[?1004hy")), b"xy");
    assert!(t.dec_mode(1004));
    assert_eq!(appended(&t.feed(b"\x1b[?1004lz")), b"z");
    assert!(!t.dec_mode(1004));
}

#[test]
fn focus_reporting_is_removed_from_combined_params_in_history() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"\x1b[?1004;1000h")), b"\x1b[?1000h");
    assert_eq!(appended(&t.feed(b"\x1b[?1000;1004l")), b"\x1b[?1000l");
    assert!(!t.dec_mode(1000) && !t.dec_mode(1004));
}

#[test]
fn focus_reporting_written_in_other_forms_is_removed_from_history() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"\x1b[?01004h")), b"");
    assert_eq!(appended(&t.feed(b"\x1b[?1000;1004:1l")), b"\x1b[?1000l");
    assert_eq!(
        appended_per_chunk(&[b"\x1b[?10", b"04hX"]),
        vec![b"".to_vec(), b"X".to_vec()]
    );
}

#[test]
fn report_modes_restored_by_xtrestore_are_removed_from_history() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"\x1b[?1004;1000r")), b"\x1b[?1000r");
    assert_eq!(appended(&t.feed(b"\x1b[?2048r")), b"");
    assert_eq!(appended(&t.feed(b"\x1b[?2031;1000r")), b"\x1b[?1000r");
}

#[test]
fn collects_text_area_size_queries_across_chunks() {
    let mut t = ModeTracker::new();
    t.feed(b"a\x1b[18tb\x1b[1");
    t.feed(b"9t\x1b[8;24;80t\x1b[16t");
    assert_eq!(
        t.take_size_queries(),
        vec![SizeQuery::TextArea, SizeQuery::Screen]
    );
    assert!(t.take_size_queries().is_empty());
}

#[test]
fn client_side_tracking_does_not_collect_size_queries() {
    let mut t = ModeTracker::new();
    t.track(b"\x1b[18t");
    assert!(t.take_size_queries().is_empty());
}

#[test]
fn an_overlong_sequence_counts_as_unfinished_until_the_next_escape() {
    let mut t = ModeTracker::new();
    let mut head = b"\x1b[?".to_vec();
    head.extend(std::iter::repeat_n(b'1', 300));
    t.feed(&head);
    assert!(t.in_sequence());
    t.feed(b"nz");
    assert!(t.in_sequence());
    t.feed(b"\x1b[m");
    assert!(!t.in_sequence());
}

#[test]
fn focus_reporting_left_on_is_restored_after_replay() {
    let t = tracker_after(&[b"\x1b[?1004h"]);
    assert_eq!(t.restore_sequence(), b"\x1b[?1004h");
}

#[test]
fn in_band_resize_written_in_other_forms_is_removed_from_history() {
    let mut t = ModeTracker::new();
    assert_eq!(appended(&t.feed(b"\x1b[?02048h")), b"");
    assert_eq!(appended(&t.feed(b"\x1b[?1000;2048:1h")), b"\x1b[?1000h");
    assert_eq!(
        appended_per_chunk(&[b"\x1b[?20", b"48hX"]),
        vec![b"".to_vec(), b"X".to_vec()]
    );
}

#[test]
fn disabling_in_band_resize_is_kept_in_history() {
    assert_eq!(
        appended_per_chunk(&[b"\x1b[?2048l"]),
        vec![b"\x1b[?2048l".to_vec()]
    );
}

#[test]
fn leaving_alt_screen_while_on_main_screen_is_kept() {
    assert_eq!(
        appended_per_chunk(&[b"\x1b[?1049l"]),
        vec![b"\x1b[?1049l".to_vec()]
    );
}

#[test]
fn overlong_csi_is_flushed_as_is_and_parsing_recovers() {
    let mut input = b"\x1b[".to_vec();
    input.extend(std::iter::repeat_n(b'1', 300));
    input.push(b'X');
    let mut t = ModeTracker::new();
    let ops = t.feed(&input);
    assert_eq!(appended(&ops), input);
    t.feed(b"\x1b[?1049h");
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
}

#[test]
fn osc_is_passed_through_without_holding() {
    assert_eq!(
        appended_per_chunk(&[b"\x1b]0;title\x07"]),
        vec![b"\x1b]0;title\x07".to_vec()]
    );
}

#[test]
fn osc_split_across_chunks_is_passed_through_immediately() {
    assert_eq!(
        appended_per_chunk(&[b"\x1b]0;ti", b"tle\x07"]),
        vec![b"\x1b]0;ti".to_vec(), b"tle\x07".to_vec()]
    );
}

#[test]
fn entering_alt_screen_in_the_middle_of_combined_params_drops_the_rest() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"a\x1b[?1000;1049hALT");
    assert_eq!(appended(&ops), b"a");
    assert!(t.dec_mode(1000));
    assert_eq!(t.alt_screen(), Some(AltScreen::Mode1049));
}

#[test]
fn erase_scrollback_clears_history_at_that_point() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"a\x1b[H\x1b[2J\x1b[3Jc");
    assert_eq!(
        ops,
        vec![
            HistoryOp::Append(b"a\x1b[H\x1b[2J".to_vec()),
            HistoryOp::ClearHistory,
            HistoryOp::Append(b"c".to_vec()),
        ]
    );
}

#[test]
fn decsed_3_also_clears_history() {
    let mut t = ModeTracker::new();
    assert_eq!(t.feed(b"\x1b[?3J"), vec![HistoryOp::ClearHistory]);
}

#[test]
fn erase_display_1_and_2_do_not_clear_history() {
    let mut t = ModeTracker::new();
    assert_eq!(
        t.feed(b"\x1b[1J"),
        vec![HistoryOp::Append(b"\x1b[1J".to_vec())]
    );
    assert_eq!(
        t.feed(b"\x1b[2J"),
        vec![HistoryOp::Append(b"\x1b[2J".to_vec())]
    );
}

#[test]
fn erase_scrollback_split_across_chunks_clears_history() {
    let mut t = ModeTracker::new();
    assert_eq!(t.feed(b"\x1b[3"), vec![]);
    assert_eq!(
        t.feed(b"Jc"),
        vec![HistoryOp::ClearHistory, HistoryOp::Append(b"c".to_vec())]
    );
}

const RIS_REPLACEMENT: &[u8] = b"\x1b[0m\x1b(B\x0f\x1b[r\x1b[?6l\x1b[H\x1b7\x1b[2J";

#[test]
fn ris_is_replaced_with_reset_and_screen_clear() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"a\n\x1bcb");
    let mut expected = b"a\n".to_vec();
    expected.extend_from_slice(RIS_REPLACEMENT);
    expected.push(b'b');
    assert_eq!(appended(&ops), expected);
    assert!(!ops.contains(&HistoryOp::ClearHistory));
}

#[test]
fn ris_inside_alt_screen_returns_to_main_and_keeps_following_output() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"a\x1b[?1049hALT\x1bcb");
    let mut expected = b"a".to_vec();
    expected.extend_from_slice(RIS_REPLACEMENT);
    expected.push(b'b');
    assert_eq!(appended(&ops), expected);
    assert_eq!(t.alt_screen(), None);
}

#[test]
fn erase_scrollback_inside_alt_screen_is_ignored() {
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b[?1049h\x1b[3J");
    assert_eq!(ops, vec![]);
}

// ---- attach時の復元sequence ----

#[test]
fn restore_includes_alt_screen_and_touched_modes() {
    let t = tracker_after(&[b"\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[?25l"]);
    assert_eq!(
        t.restore_sequence(),
        b"\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1006h"
    );
}

#[test]
fn restore_always_enters_alt_screen_with_1049() {
    let t = tracker_after(&[b"\x1b[?47h"]);
    assert_eq!(t.restore_sequence(), b"\x1b[?1049h");
}

#[test]
fn restore_sets_scroll_region_before_entering_alt_screen() {
    let t = tracker_after(&[b"\x1b[5;20r\x1b[?1049h"]);
    assert_eq!(t.restore_sequence(), b"\x1b7\x1b[5;20r\x1b8\x1b[?1049h");
}

#[test]
fn restore_rebuilds_kitty_stacks_for_each_screen() {
    let t = tracker_after(&[b"\x1b[>1u\x1b[>5u\x1b[?1049h\x1b[>3u"]);
    assert_eq!(
        t.restore_sequence(),
        b"\x1b[<99u\x1b[>1u\x1b[>5u\x1b[?1049h\x1b[<99u\x1b[>3u"
    );
}

#[test]
fn restore_includes_keypad_and_modify_other_keys() {
    let t = tracker_after(&[b"\x1b=\x1b[>4;2m"]);
    assert_eq!(t.restore_sequence(), b"\x1b=\x1b[>4;2m");
}

#[test]
fn restore_emits_modes_back_at_default_when_they_were_touched() {
    // scrollbackには?25lだけが残るので、既定値に戻っていても明示する必要がある
    let mut t = ModeTracker::new();
    let ops = t.feed(b"\x1b[?25l\x1b[?1049h\x1b[?25h\x1b[?1049l");
    assert_eq!(appended(&ops), b"\x1b[?25l");
    assert_eq!(t.restore_sequence(), b"\x1b[?25h");
}

#[test]
fn restore_lists_every_kind_in_order() {
    let t = tracker_after(&[
        b"\x1b[5;20r\x1b[>1u\x1b[?1049h\x1b[?2004h\x1b[?1h\x1b[4h\x1b[2 q\x1b=\x1b[>4;1m\x1b[>3u",
    ]);
    assert_eq!(
        t.restore_sequence(),
        b"\x1b7\x1b[5;20r\x1b8\x1b[<99u\x1b[>1u\x1b[?1049h\x1b[?1h\x1b[?2004h\x1b[4h\x1b[2 q\x1b=\x1b[>4;1m\x1b[<99u\x1b[>3u"
    );
}

// ---- detach時の復帰sequence ----

const ALWAYS_RESET: &[u8] = b"\x1b[0m\x1b(B\x0f";

fn with_always_reset(prefix: &[u8]) -> Vec<u8> {
    let mut v = prefix.to_vec();
    v.extend_from_slice(ALWAYS_RESET);
    v
}

#[test]
fn reset_on_default_state_only_resets_attributes_and_charset() {
    assert_eq!(ModeTracker::new().reset_sequence(), ALWAYS_RESET);
}

#[test]
fn reset_restores_modes_and_leaves_alt_screen_in_order() {
    let t = tracker_after(&[
        b"\x1b[>1u\x1b[?1049h\x1b[>3u\x1b[>4u\x1b[?1000h\x1b[?1006h\x1b[?1h\x1b[?25l",
    ]);
    assert_eq!(
        t.reset_sequence(),
        with_always_reset(b"\x1b[<2u\x1b[?1l\x1b[?25h\x1b[?1000l\x1b[?1006l\x1b[?1049l\x1b[<1u")
    );
}

#[test]
fn reset_leaves_alt_screen_the_way_it_was_entered() {
    assert_eq!(
        tracker_after(&[b"\x1b[?47h"]).reset_sequence(),
        with_always_reset(b"\x1b[?47l")
    );
    assert_eq!(
        tracker_after(&[b"\x1b[?1047h"]).reset_sequence(),
        with_always_reset(b"\x1b[?1047l")
    );
}

#[test]
fn reset_restores_rarely_changed_dec_modes() {
    let cases: [(&[u8], &[u8]); 8] = [
        (b"\x1b[?7l", b"\x1b[?7h"),
        (b"\x1b[?5h", b"\x1b[?5l"),
        (b"\x1b[?12h", b"\x1b[?12l"),
        (b"\x1b[?9h", b"\x1b[?9l"),
        (b"\x1b[?1016h", b"\x1b[?1016l"),
        (b"\x1b[?2026h", b"\x1b[?2026l"),
        (b"\x1b[?2031h", b"\x1b[?2031l"),
        (b"\x1b[?2048h", b"\x1b[?2048l"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            tracker_after(&[input]).reset_sequence(),
            with_always_reset(expected),
            "{input:?}"
        );
    }
}

#[test]
fn reset_clears_scroll_region_after_leaving_alt_screen() {
    let t = tracker_after(&[b"\x1b[?1049h\x1b[5;20r"]);
    assert_eq!(
        t.reset_sequence(),
        with_always_reset(b"\x1b[?1049l\x1b7\x1b[r\x1b8")
    );
}

#[test]
fn reset_restores_keypad_modify_other_keys_paste_and_focus() {
    let cases: [(&[u8], &[u8]); 4] = [
        (b"\x1b=", b"\x1b>"),
        (b"\x1b[>4;2m", b"\x1b[>4;0m"),
        (b"\x1b[?2004h", b"\x1b[?2004l"),
        (b"\x1b[?1004h", b"\x1b[?1004l"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            tracker_after(&[input]).reset_sequence(),
            with_always_reset(expected),
            "{input:?}"
        );
    }
}

#[test]
fn reset_restores_insert_mode_and_cursor_style() {
    assert_eq!(
        tracker_after(&[b"\x1b[4h"]).reset_sequence(),
        with_always_reset(b"\x1b[4l")
    );
    assert_eq!(
        tracker_after(&[b"\x1b[5 q"]).reset_sequence(),
        with_always_reset(b"\x1b[0 q")
    );
}

#[test]
fn reset_inside_an_unterminated_string_starts_with_cancel() {
    let t = tracker_after(&[b"\x1b]0;tit"]);
    assert_eq!(t.reset_sequence(), with_always_reset(b"\x18"));
}

#[test]
fn reset_does_not_emit_modes_already_back_at_default() {
    let t = tracker_after(&[b"\x1b[?1000h\x1b[?1000l\x1b=\x1b>"]);
    assert_eq!(t.reset_sequence(), ALWAYS_RESET);
}

// ---- 画面消去の判定 ----

fn cleared_after(chunks: &[&[u8]]) -> bool {
    let mut t = ModeTracker::new();
    let mut cleared = false;
    for c in chunks {
        t.feed(c);
        cleared |= t.take_screen_cleared();
    }
    cleared
}

#[test]
fn detects_full_screen_clears() {
    let cases: [&[&[u8]]; 10] = [
        &[b"\x1b[2J"],
        &[b"\x1b[?2J"],
        &[b"\x1bc"],
        &[b"\x1b[H\x1b[J"],
        &[b"\x1b[H\x1b[0J"],
        &[b"\x1b[;H\x1b[J"],
        &[b"\x1b[1H\x1b[J"],
        &[b"\x1b[1;1H\x1b[J"],
        &[b"\x1b[H\x1b[m\x1b[J"],
        &[b"\x1b[2", b"J"],
    ];
    for chunks in cases {
        assert!(cleared_after(chunks), "{chunks:?}");
    }
}

#[test]
fn partial_erases_are_not_screen_clears() {
    let cases: [&[&[u8]]; 6] = [
        &[b"\x1b[J"],
        &[b"\x1b[1J"],
        &[b"\x1b[3J"],
        &[b"\x1b[5;1H\x1b[J"],
        &[b"\x1b]0;[2J\x07"],
        &[b"\x1bP[2J\x1b\\"],
    ];
    for chunks in cases {
        assert!(!cleared_after(chunks), "{chunks:?}");
    }
}

#[test]
fn text_between_home_and_erase_cancels_the_clear() {
    assert!(!cleared_after(&[b"\x1b[Hx\x1b[J"]));
}

#[test]
fn screen_cleared_flag_is_consumed_by_take() {
    let mut t = ModeTracker::new();
    t.feed(b"\x1b[2J");
    assert!(t.take_screen_cleared());
    assert!(!t.take_screen_cleared());
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// `on_by`が前面のときに`input`を読み、前面が`now`のときの復元
fn restore_after(on_by: Option<i32>, input: &[u8], now: Option<i32>) -> Vec<u8> {
    let mut t = ModeTracker::new();
    t.set_foreground(on_by);
    t.feed(input);
    t.set_foreground(now);
    t.restore_sequence()
}

const INPUT_MODES_ON: &[u8] = b"\x1b[?1000h\x1b[?1004h\x1b[?2004h\x1b[?1h\x1b=\x1b[>1u\x1b[>4;2m";

#[test]
fn input_modes_are_restored_while_the_process_that_enabled_them_is_in_front() {
    let s = restore_after(Some(10), INPUT_MODES_ON, Some(10));
    for expected in [
        &b"\x1b[?1000h"[..],
        b"\x1b[?1004h",
        b"\x1b[?2004h",
        b"\x1b[?1h",
        b"\x1b=",
        b"\x1b[>1u",
        b"\x1b[>4;2m",
    ] {
        assert!(contains(&s, expected), "{expected:?} in {s:?}");
    }
}

#[test]
fn input_modes_left_by_a_process_no_longer_in_front_are_not_restored() {
    let s = restore_after(Some(10), INPUT_MODES_ON, Some(20));
    for unexpected in [
        &b"\x1b[?1000h"[..],
        b"\x1b[?1004h",
        b"\x1b[?2004h",
        b"\x1b[?1h",
        b"\x1b=",
        b"\x1b[>1u",
        b"\x1b[>4;2m",
    ] {
        assert!(!contains(&s, unexpected), "{unexpected:?} in {s:?}");
    }
}

#[test]
fn input_modes_are_restored_when_the_foreground_is_unknown() {
    let s = restore_after(Some(10), b"\x1b[?1000h", None);
    assert!(contains(&s, b"\x1b[?1000h"));
    let s = restore_after(None, b"\x1b[?1000h", Some(20));
    assert!(contains(&s, b"\x1b[?1000h"));
}

#[test]
fn display_modes_are_restored_whoever_is_in_front() {
    let s = restore_after(
        Some(10),
        b"\x1b[?25l\x1b[?7l\x1b[?69h\x1b[5;20r\x1b[4h\x1b[2 q\x1b[?1049h",
        Some(20),
    );
    for expected in [
        &b"\x1b[?25l"[..],
        b"\x1b[?7l",
        b"\x1b[?69h",
        b"\x1b[5;20r",
        b"\x1b[4h",
        b"\x1b[2 q",
        b"\x1b[?1049h",
    ] {
        assert!(contains(&s, expected), "{expected:?} in {s:?}");
    }
}

#[test]
fn synchronized_output_is_not_restored() {
    assert!(!contains(
        &restore_after(None, b"\x1b[?2026h", None),
        b"\x1b[?2026h"
    ));
}

#[test]
fn the_last_process_that_enabled_a_mode_owns_it() {
    let mut t = ModeTracker::new();
    t.set_foreground(Some(10));
    t.feed(b"\x1b[?1000h");
    t.set_foreground(Some(20));
    t.feed(b"\x1b[?1000h");
    assert!(contains(&t.restore_sequence(), b"\x1b[?1000h"));
}

#[test]
fn tracks_left_right_margin_mode_and_resets_it_on_detach() {
    let t = tracker_after(&[b"\x1b[?69h"]);
    assert!(t.dec_mode(69));
    assert!(contains(&t.reset_sequence(), b"\x1b[?69l"));
}

#[test]
fn highlight_mouse_tracking_is_tracked_like_other_mouse_modes() {
    let t = tracker_after(&[b"\x1b[?1001h"]);
    assert!(contains(&t.restore_sequence(), b"\x1b[?1001h"));
    assert!(contains(&t.reset_sequence(), b"\x1b[?1001l"));
    assert!(!contains(
        &restore_after(Some(10), b"\x1b[?1001h", Some(20)),
        b"\x1b[?1001h"
    ));
}

#[test]
fn alternate_scroll_is_not_tracked_because_its_default_differs_by_terminal() {
    let t = tracker_after(&[b"\x1b[?1007h"]);
    assert!(!contains(&t.reset_sequence(), b"1007"));
    assert!(!contains(&t.restore_sequence(), b"1007"));
}

#[test]
fn numeric_keypad_mode_switches_the_same_keypad_state_as_deckpam() {
    let t = tracker_after(&[b"\x1b[?66h"]);
    assert!(contains(&t.restore_sequence(), b"\x1b="));
    let t = tracker_after(&[b"\x1b=\x1b[?66l"]);
    let s = t.restore_sequence();
    assert!(contains(&s, b"\x1b>") && !contains(&s, b"\x1b="), "{s:?}");
}

#[test]
fn keypad_mode_follows_the_process_that_enabled_it() {
    assert!(!contains(
        &restore_after(Some(10), b"\x1b[?66h", Some(20)),
        b"\x1b="
    ));
}

#[test]
fn kitty_keyboard_stacks_of_each_screen_have_their_own_owner() {
    let mut t = ModeTracker::new();
    t.set_foreground(Some(10));
    t.feed(b"\x1b[>1u");
    t.set_foreground(Some(20));
    t.feed(b"\x1b[?1049h\x1b[>4u");
    t.set_foreground(Some(10));
    let s = t.restore_sequence();
    assert!(contains(&s, b"\x1b[>1u"), "{s:?}");
    assert!(!contains(&s, b"\x1b[>4u"), "{s:?}");
}

#[test]
fn kitty_keyboard_flags_left_above_by_a_finished_process_are_not_restored() {
    let mut t = ModeTracker::new();
    t.set_foreground(Some(10));
    t.feed(b"\x1b[>1u");
    t.set_foreground(Some(20));
    t.feed(b"\x1b[>4u");
    t.set_foreground(Some(10));
    let s = t.restore_sequence();
    assert!(contains(&s, b"\x1b[<99u\x1b[>1u"), "{s:?}");
    assert!(!contains(&s, b"\x1b[>4u"), "{s:?}");
    t.set_foreground(Some(20));
    assert!(contains(&t.restore_sequence(), b"\x1b[>1u\x1b[>4u"));
}

#[test]
fn popping_kitty_keyboard_flags_does_not_take_over_the_stack() {
    let mut t = ModeTracker::new();
    t.set_foreground(Some(10));
    t.feed(b"\x1b[>1u\x1b[>2u");
    t.set_foreground(Some(20));
    t.feed(b"\x1b[<u");
    t.set_foreground(Some(10));
    assert!(contains(&t.restore_sequence(), b"\x1b[>1u"));
}
