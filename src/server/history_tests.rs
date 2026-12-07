use super::*;

fn history_after(max_lines: usize, max_bytes: usize, pushes: &[&[u8]]) -> Vec<u8> {
    let mut h = History::new(max_lines, max_bytes);
    for p in pushes {
        h.push(p);
    }
    h.contents()
}

// ---- scrollbackの保持 ----

#[test]
fn drops_oldest_line_when_line_limit_exceeded() {
    assert_eq!(history_after(2, 100, &[b"aaa\nbbb\nccc\n"]), b"bbb\nccc\n");
}

#[test]
fn unterminated_last_line_is_not_counted_as_a_line() {
    assert_eq!(history_after(2, 100, &[b"aaa\nbbb\nccc"]), b"aaa\nbbb\nccc");
}

#[test]
fn keeps_everything_when_exactly_at_line_limit() {
    assert_eq!(history_after(2, 100, &[b"aaa\nbbb\n"]), b"aaa\nbbb\n");
}

#[test]
fn byte_limit_drops_up_to_a_line_boundary() {
    assert_eq!(
        history_after(100, 10, &[b"12345\n67890\nabc"]),
        b"67890\nabc"
    );
}

#[test]
fn keeps_everything_when_exactly_at_byte_limit() {
    assert_eq!(history_after(100, 10, &[b"0123456789"]), b"0123456789");
}

#[test]
fn byte_limit_without_newline_keeps_the_tail() {
    assert_eq!(history_after(100, 10, &[b"abcdefghijklmno"]), b"fghijklmno");
}

#[test]
fn byte_limit_cut_does_not_start_in_the_middle_of_a_utf8_char() {
    // 「あ」はUTF-8で3byte。末尾10byteで切ると2文字目の途中から始まる
    let input = "xあいうえ".as_bytes();
    assert_eq!(input.len(), 13);
    assert_eq!(history_after(100, 10, &[input]), "いうえ".as_bytes());
}

#[test]
fn byte_limit_cut_skips_to_after_carriage_return() {
    let unit: &[u8] = b"\x1b[38;5;2mxx\r";
    let input = unit.repeat(3);
    assert_eq!(history_after(100, 20, &[&input]), unit);
}

#[test]
fn byte_limit_cut_uses_a_boundary_at_the_end_of_the_search_window() {
    let mut input = vec![b'a'; BOUNDARY_SEARCH_BYTES - 1];
    input.push(b'\r');
    input.extend_from_slice(b"tail");
    let max = input.len() - 1;
    assert_eq!(history_after(100, max, &[&input]), b"tail");
}

#[test]
fn byte_limit_cut_keeps_the_tail_when_the_boundary_is_beyond_the_search_window() {
    let mut input = vec![b'a'; BOUNDARY_SEARCH_BYTES];
    input.push(b'\r');
    input.extend_from_slice(b"tail");
    let max = input.len() - 1;
    assert_eq!(history_after(100, max, &[&input]), input[1..]);
}

#[test]
fn carriage_return_line_feed_is_dropped_as_one_boundary() {
    assert_eq!(history_after(100, 8, &[b"abc\r\ndefgh"]), b"defgh");
}

#[test]
fn clear_discards_everything_before_it() {
    let mut h = History::new(DEFAULT_SCROLLBACK_LINES, DEFAULT_SCROLLBACK_BYTES);
    h.push(b"a\n");
    h.clear();
    h.push(b"b");
    assert_eq!(h.contents(), b"b");
}

#[test]
fn line_count_is_kept_consistent_after_byte_trimming_and_clear() {
    let mut h = History::new(2, 10);
    h.push(b"1\n2\n3\n");
    h.push(b"abcdefgh");
    h.clear();
    h.push(b"x\ny\nz\n");
    assert_eq!(h.contents(), b"y\nz\n");
}

#[test]
fn parses_limit_from_environment_value() {
    assert_eq!(parse_limit(Some("100"), 7), 100);
    assert_eq!(parse_limit(Some("0"), 7), 7);
    assert_eq!(parse_limit(Some("abc"), 7), 7);
    assert_eq!(parse_limit(Some(""), 7), 7);
    assert_eq!(parse_limit(None, 7), 7);
}

#[test]
fn default_limits_are_ten_thousand_lines_and_64_mib() {
    assert_eq!(DEFAULT_SCROLLBACK_LINES, 10_000);
    assert_eq!(DEFAULT_SCROLLBACK_BYTES, 64 * 1024 * 1024);
}

// ---- 生出力の保持と続き ----

fn raw_log_with_25_bytes() -> RawLog {
    let mut r = RawLog::new(10);
    r.push(b"0123456789");
    r.push(b"abcdefghij");
    r.push(b"ABCDE");
    r
}

#[test]
fn raw_log_tracks_absolute_offsets() {
    let r = raw_log_with_25_bytes();
    assert_eq!(r.end(), 25);
    assert_eq!(r.since(15), Some(b"fghijABCDE".to_vec()));
    assert_eq!(r.since(20), Some(b"ABCDE".to_vec()));
}

#[test]
fn raw_log_continuation_at_current_end_is_empty() {
    assert_eq!(raw_log_with_25_bytes().since(25), Some(Vec::new()));
}

#[test]
fn raw_log_returns_bytes_from_the_second_last_escape_before_an_offset() {
    let mut r = RawLog::new(64);
    r.push(b"a\x1b[1mb\x1b]0;tc\x1bd");
    let end = r.end();
    assert_eq!(r.tail_from_escapes(end, 64), b"\x1b]0;tc\x1bd".to_vec());
    assert_eq!(r.tail_from_escapes(end, 3), b"\x1bd".to_vec());
    assert_eq!(r.tail_from_escapes(2, 64), b"\x1b".to_vec());
    assert_eq!(r.tail_from_escapes(1, 64), Vec::<u8>::new());
    assert_eq!(r.tail_from_escapes(end + 1, 64), Vec::<u8>::new());
}

#[test]
fn raw_log_has_nothing_before_an_evicted_offset() {
    let r = raw_log_with_25_bytes();
    assert_eq!(r.tail_from_escapes(14, 3), Vec::<u8>::new());
}

#[test]
fn raw_log_cannot_continue_from_evicted_or_future_offsets() {
    let r = raw_log_with_25_bytes();
    assert_eq!(r.since(14), None);
    assert_eq!(r.since(26), None);
}
