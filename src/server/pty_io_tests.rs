use super::*;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use crate::server::history::{History, RawLog};
use crate::server::stream::StreamState;

fn new_output() -> Output {
    Arc::new(Mutex::new(StreamState::new(
        History::new(100, 1024),
        RawLog::new(1024),
    )))
}

fn handle(event_tx: mpsc::SyncSender<ClientEvent>) -> ClientHandle {
    handle_with_id(event_tx, 1)
}

fn handle_with_id(event_tx: mpsc::SyncSender<ClientEvent>, attach_id: u64) -> ClientHandle {
    ClientHandle {
        attach_id,
        cols: 80,
        rows: 24,
        should_detach: Arc::new(AtomicBool::new(false)),
        kicked: Arc::new(AtomicBool::new(false)),
        event_tx,
    }
}

fn run(
    data: &[u8],
    ac: &Arc<Mutex<HashMap<u32, ClientHandle>>>,
    output: &Output,
) -> Vec<RedrawEvent> {
    run_with_answers(data, ac, output).0
}

fn run_with_answers(
    data: &[u8],
    ac: &Arc<Mutex<HashMap<u32, ClientHandle>>>,
    output: &Output,
) -> (Vec<RedrawEvent>, Vec<SizeQuery>) {
    let reader: Box<dyn std::io::Read + Send> = Box::new(Cursor::new(data.to_vec()));
    let (tx, rx) = mpsc::channel();
    let answered = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&answered);
    pty_reader_loop(
        reader,
        PtyReader {
            active_clients: Arc::clone(ac),
            output: Arc::clone(output),
            redraw_tx: tx,
            last_stdin: Box::leak(Box::new(AtomicU32::new(0))),
            answer_size: Box::new(move |q| sink.lock().unwrap().push(q)),
            foreground: Arc::new(|| None),
        },
    );
    let answered = answered.lock().unwrap().clone();
    (rx.try_iter().collect(), answered)
}

fn recv_chunk(rx: &mpsc::Receiver<ClientEvent>) -> (Arc<Vec<u8>>, u64) {
    match rx.try_recv().expect("client should receive PtyChunk") {
        ClientEvent::PtyChunk { data, end } => (data, end),
        ClientEvent::ClientMsg(_) | ClientEvent::SwitchToRequested(_) => {
            panic!("expected PtyChunk, got other event")
        }
    }
}

fn expect_chunk(rx: &mpsc::Receiver<ClientEvent>, expected: &[u8]) {
    assert_eq!(recv_chunk(rx).0.as_slice(), expected);
}

/// pid・attach_idごとのclientと、その受信口
struct Clients {
    map: HashMap<u32, ClientHandle>,
    rx: HashMap<u32, mpsc::Receiver<ClientEvent>>,
    pinned: Option<PinnedTarget>,
}

fn clients(ids: &[(u32, u64)]) -> Clients {
    let mut map = HashMap::new();
    let mut rx = HashMap::new();
    for &(pid, attach_id) in ids {
        let (tx, r) = mpsc::sync_channel::<ClientEvent>(16);
        map.insert(pid, handle_with_id(tx, attach_id));
        rx.insert(pid, r);
    }
    Clients {
        map,
        rx,
        pinned: None,
    }
}

fn deliver(out: &mut StreamState, c: &mut Clients, chunk: &[u8], last_stdin: u32) {
    out.feed(chunk);
    fan_out(out, &mut c.map, chunk, last_stdin, &mut c.pinned);
}

fn plain_output() -> StreamState {
    StreamState::new(History::new(100, 1024), RawLog::new(1024))
}

#[test]
fn feeds_output_into_history_and_raw_log() {
    let output = new_output();
    let ac = Arc::new(Mutex::new(HashMap::new()));
    run(b"hello history", &ac, &output);

    let out = output.lock().unwrap();
    assert_eq!(out.replay_for(None).data, b"hello history");
    assert_eq!(out.end(), 13);
}

#[test]
fn fans_out_pty_chunks_to_all_client_channels() {
    let data = b"broadcast";
    let (tx1, rx1) = mpsc::sync_channel::<ClientEvent>(16);
    let (tx2, rx2) = mpsc::sync_channel::<ClientEvent>(16);
    let mut map: HashMap<u32, ClientHandle> = HashMap::new();
    map.insert(11, handle(tx1));
    map.insert(22, handle(tx2));
    let ac = Arc::new(Mutex::new(map));

    run(data, &ac, &new_output());

    expect_chunk(&rx1, data);
    expect_chunk(&rx2, data);
}

#[test]
fn removes_client_whose_channel_receiver_is_dropped() {
    let data = b"hi";
    let (tx_alive, rx_alive) = mpsc::sync_channel::<ClientEvent>(16);
    let (tx_dead, rx_dead) = mpsc::sync_channel::<ClientEvent>(16);
    drop(rx_dead);
    let mut map: HashMap<u32, ClientHandle> = HashMap::new();
    map.insert(1, handle(tx_alive));
    map.insert(2, handle(tx_dead));
    let ac = Arc::new(Mutex::new(map));

    run(data, &ac, &new_output());

    expect_chunk(&rx_alive, data);
    let map_after = ac.lock().unwrap();
    assert!(map_after.contains_key(&1));
    assert!(!map_after.contains_key(&2));
}

#[test]
fn marks_client_with_full_queue_as_kicked_and_leaves_cleanup_to_it() {
    let (tx, _rx) = mpsc::sync_channel::<ClientEvent>(1);
    tx.try_send(ClientEvent::PtyChunk {
        data: Arc::new(Vec::new()),
        end: 0,
    })
    .unwrap();
    let h = handle(tx);
    let kicked = Arc::clone(&h.kicked);
    let should_detach = Arc::clone(&h.should_detach);
    let mut map: HashMap<u32, ClientHandle> = HashMap::new();
    map.insert(1, h);
    let ac = Arc::new(Mutex::new(map));

    run(b"overflow", &ac, &new_output());

    assert!(kicked.load(std::sync::atomic::Ordering::Acquire));
    // detachではなく切断として扱う(clientが再接続できるように)
    assert!(!should_detach.load(std::sync::atomic::Ordering::Acquire));
    assert!(ac.lock().unwrap().contains_key(&1));
}

#[test]
fn notifies_redraw_of_output_and_screen_clears() {
    let events = run(
        b"\x1b[2J",
        &Arc::new(Mutex::new(HashMap::new())),
        &new_output(),
    );
    assert!(matches!(
        events.as_slice(),
        [RedrawEvent::Output {
            screen_cleared: true
        }]
    ));
}

#[test]
fn asks_the_server_to_answer_text_area_size_queries() {
    let (_, answered) = run_with_answers(
        b"\x1b[18tx\x1b[19t",
        &Arc::new(Mutex::new(HashMap::new())),
        &new_output(),
    );
    assert_eq!(answered, vec![SizeQuery::TextArea, SizeQuery::Screen]);
}

#[test]
fn size_answers_report_rows_then_columns() {
    assert_eq!(size_answer(SizeQuery::TextArea, 80, 23), b"\x1b[8;23;80t");
    assert_eq!(size_answer(SizeQuery::Screen, 120, 40), b"\x1b[9;40;120t");
}

// ---- 問い合わせを受け取るclient ----

#[test]
fn query_target_is_the_only_client() {
    let c = clients(&[(10, 1)]);
    assert_eq!(query_target(&c.map, 0, &[]), Some(10));
}

#[test]
fn query_target_is_the_latest_attach_before_anyone_types() {
    let c = clients(&[(10, 1), (20, 2)]);
    assert_eq!(query_target(&c.map, 0, &[]), Some(20));
}

#[test]
fn query_target_is_the_client_that_typed_last() {
    let c = clients(&[(10, 1), (20, 2)]);
    assert_eq!(query_target(&c.map, 10, &[]), Some(10));
}

#[test]
fn query_target_falls_back_when_the_last_typist_has_left() {
    let c = clients(&[(10, 1), (20, 2)]);
    assert_eq!(query_target(&c.map, 30, &[]), Some(20));
}

#[test]
fn query_target_is_none_without_clients() {
    assert_eq!(query_target(&HashMap::new(), 10, &[]), None);
}

#[test]
fn query_target_skips_a_kicked_client() {
    let c = clients(&[(10, 1), (20, 2)]);
    c.map[&10]
        .kicked
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(query_target(&c.map, 10, &[]), Some(20));
}

#[test]
fn query_target_follows_a_reattach_of_the_last_typist() {
    let mut c = clients(&[(10, 1), (20, 2)]);
    let (tx, _rx) = mpsc::sync_channel::<ClientEvent>(16);
    c.map.insert(10, handle_with_id(tx, 3));
    assert_eq!(query_target(&c.map, 10, &[]), Some(10));
}

// ---- clientごとの配り方 ----

#[test]
fn only_the_query_target_receives_queries() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"a\x1b[>0qb", 10);
    expect_chunk(&c.rx[&10], b"a\x1b[>0qb");
    expect_chunk(&c.rx[&20], b"ab");
}

#[test]
fn nobody_receives_in_band_resize_enables() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1b[?2048hx", 10);
    expect_chunk(&c.rx[&10], b"x");
    expect_chunk(&c.rx[&20], b"x");
}

#[test]
fn only_the_target_receives_color_scheme_report_enables() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1b[?2031hx", 10);
    expect_chunk(&c.rx[&10], b"\x1b[?2031hx");
    expect_chunk(&c.rx[&20], b"x");
}

#[test]
fn nobody_but_the_server_receives_text_area_size_queries() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"a\x1b[18tb", 10);
    expect_chunk(&c.rx[&10], b"ab");
    expect_chunk(&c.rx[&20], b"ab");
}

#[test]
fn a_query_split_across_chunks_is_cancelled_only_for_others() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"x\x1b[>", 10);
    deliver(&mut out, &mut c, b"0qy", 10);
    expect_chunk(&c.rx[&10], b"x\x1b[>");
    expect_chunk(&c.rx[&10], b"0qy");
    expect_chunk(&c.rx[&20], b"x\x1b[>");
    expect_chunk(&c.rx[&20], b"\x18y");
}

#[test]
fn others_share_one_stripped_chunk() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2), (30, 3)]);
    deliver(&mut out, &mut c, b"a\x1b[>0qb", 10);
    let (d20, _) = recv_chunk(&c.rx[&20]);
    let (d30, _) = recv_chunk(&c.rx[&30]);
    assert_eq!(d20.as_slice(), b"ab");
    assert!(Arc::ptr_eq(&d20, &d30));
}

#[test]
fn a_single_client_receives_queries_as_they_are() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1)]);
    deliver(&mut out, &mut c, b"a\x1b[>0qb", 0);
    expect_chunk(&c.rx[&10], b"a\x1b[>0qb");
}

#[test]
fn every_chunk_carries_the_raw_end_offset() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"a\x1b[>0qb", 10);
    assert_eq!(recv_chunk(&c.rx[&10]).1, 7);
    assert_eq!(recv_chunk(&c.rx[&20]).1, 7);
}

#[test]
fn queries_follow_the_client_that_typed_last() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"a\x1b[>0qb", 20);
    expect_chunk(&c.rx[&10], b"ab");
    expect_chunk(&c.rx[&20], b"a\x1b[>0qb");
}

#[test]
fn queries_go_to_another_client_when_the_target_queue_is_full() {
    let mut out = plain_output();
    let mut c = clients(&[(20, 2), (30, 3)]);
    let (tx, _rx) = mpsc::sync_channel::<ClientEvent>(0);
    let full = handle_with_id(tx, 1);
    let kicked = Arc::clone(&full.kicked);
    c.map.insert(10, full);
    deliver(&mut out, &mut c, b"a\x1b[>0qb", 10);
    assert!(kicked.load(std::sync::atomic::Ordering::Acquire));
    expect_chunk(&c.rx[&30], b"a\x1b[>0qb");
    expect_chunk(&c.rx[&20], b"ab");
}

#[test]
fn queries_go_to_another_client_when_the_target_has_gone() {
    let mut out = plain_output();
    let mut c = clients(&[(20, 2), (30, 3)]);
    let (tx, rx) = mpsc::sync_channel::<ClientEvent>(16);
    drop(rx);
    c.map.insert(10, handle_with_id(tx, 1));
    deliver(&mut out, &mut c, b"a\x1b[>0qb", 10);
    assert!(!c.map.contains_key(&10));
    expect_chunk(&c.rx[&30], b"a\x1b[>0qb");
    expect_chunk(&c.rx[&20], b"ab");
}

#[test]
fn a_single_client_does_not_receive_what_nobody_should_answer() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1)]);
    deliver(&mut out, &mut c, b"a\x1b[?2048h\x1b[18tb", 0);
    expect_chunk(&c.rx[&10], b"ab");
}

#[test]
fn the_rest_of_an_overlong_query_is_still_removed_for_others() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    let mut head = b"\x1b[?".to_vec();
    head.extend(std::iter::repeat_n(b'1', 300));
    deliver(&mut out, &mut c, &head, 10);
    deliver(&mut out, &mut c, b"nz", 10);
    recv_chunk(&c.rx[&20]);
    expect_chunk(&c.rx[&20], b"\x18z");
}

#[test]
fn chunks_without_escapes_are_shared_as_they_are() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"plain", 10);
    let (d10, _) = recv_chunk(&c.rx[&10]);
    let (d20, _) = recv_chunk(&c.rx[&20]);
    assert_eq!(d10.as_slice(), b"plain");
    assert!(Arc::ptr_eq(&d10, &d20));
}

#[test]
fn input_mode_settings_reach_every_client() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    let modes = b"\x1b[?2004h\x1b[?1000h\x1b[?1006h\x1b[>1u\x1b[<u\x1b[>4;2m\x1b[?1h\x1b=";
    deliver(&mut out, &mut c, modes, 10);
    expect_chunk(&c.rx[&20], modes);
}

#[test]
fn focus_reporting_reaches_others_only_when_it_stays_on() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1b[?1004hx\x1b[?1004l", 10);
    expect_chunk(&c.rx[&20], b"x\x1b[?1004l");
    deliver(&mut out, &mut c, b"\x1b[?1004h", 10);
    expect_chunk(&c.rx[&20], b"\x1b[?1004h");
}

#[test]
fn kitty_images_are_silenced_and_kitty_queries_removed_for_others() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1b_Ga=T,i=1;eA==\x1b\\", 10);
    expect_chunk(&c.rx[&10], b"\x1b_Ga=T,i=1;eA==\x1b\\");
    expect_chunk(&c.rx[&20], b"\x1b_Ga=T,i=1,q=2;eA==\x1b\\");
    deliver(&mut out, &mut c, b"\x1b_Ga=q,i=2;eA==\x1b\\", 10);
    expect_chunk(&c.rx[&10], b"\x1b_Ga=q,i=2;eA==\x1b\\");
    expect_chunk(&c.rx[&20], b"");
}

#[test]
fn a_string_query_split_across_chunks_is_cancelled_only_for_others() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1b]11;?", 10);
    deliver(&mut out, &mut c, b"\x07z", 10);
    expect_chunk(&c.rx[&10], b"\x1b]11;?");
    expect_chunk(&c.rx[&10], b"\x07z");
    expect_chunk(&c.rx[&20], b"\x1b]11;?");
    expect_chunk(&c.rx[&20], b"\x18z");

    deliver(&mut out, &mut c, b"\x1b]52;c;?\x1b", 10);
    deliver(&mut out, &mut c, b"\\w", 10);
    expect_chunk(&c.rx[&10], b"\x1b]52;c;?\x1b");
    expect_chunk(&c.rx[&10], b"\\w");
    expect_chunk(&c.rx[&20], b"\x1b");
    expect_chunk(&c.rx[&20], b"\x18w");
}

#[test]
fn a_new_target_receives_the_rest_of_a_split_query() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1b]11;?", 10);
    deliver(&mut out, &mut c, b"\x07z", 20);
    expect_chunk(&c.rx[&20], b"\x1b]11;?");
    expect_chunk(&c.rx[&20], b"\x07z");
    expect_chunk(&c.rx[&10], b"\x1b]11;?");
    expect_chunk(&c.rx[&10], b"\x18z");
}

#[test]
fn bells_and_utf8_c1_queries_without_escapes_reach_only_the_target() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"a\x07b", 10);
    expect_chunk(&c.rx[&10], b"a\x07b");
    expect_chunk(&c.rx[&20], b"ab");
    deliver(&mut out, &mut c, b"a\xc2\x9b6nb", 10);
    expect_chunk(&c.rx[&10], b"a\xc2\x9b6nb");
    expect_chunk(&c.rx[&20], b"ab");
}

#[test]
fn a_utf8_c1_query_split_across_chunks_does_not_reach_others() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"a\xc2", 10);
    deliver(&mut out, &mut c, b"\x9b6nb", 10);
    let first = recv_chunk(&c.rx[&20]).0;
    let second = recv_chunk(&c.rx[&20]).0;
    let received = [first.as_slice(), second.as_slice()].concat();
    assert!(received.starts_with(b"a"), "{received:?}");
    assert!(received.ends_with(b"b"), "{received:?}");
    assert!(!received.windows(2).any(|w| w == b"6n"), "{received:?}");
}

#[test]
fn notifications_clipboard_progress_and_cwd_reach_only_the_target() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    let chunk = b"x\x1b]9;done\x07\x1b]52;c;aGk=\x07\x1b]9;4;1;50\x07\x1b]7;file:///t\x07y";
    deliver(&mut out, &mut c, chunk, 10);
    expect_chunk(&c.rx[&10], chunk);
    expect_chunk(&c.rx[&20], b"xy");
}

#[test]
fn the_target_does_not_change_until_a_tmux_passthrough_ends() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1bPtmux;\x1b\x1b]0;t", 10);
    deliver(&mut out, &mut c, b"\x07\x1b\\z", 20);
    deliver(&mut out, &mut c, b"\x1b[6n", 20);
    expect_chunk(&c.rx[&10], b"\x1bPtmux;\x1b\x1b]0;t");
    expect_chunk(&c.rx[&10], b"\x07\x1b\\z");
    expect_chunk(&c.rx[&10], b"");
    expect_chunk(&c.rx[&20], b"");
    expect_chunk(&c.rx[&20], b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\z");
    expect_chunk(&c.rx[&20], b"\x1b[6n");
}

#[test]
fn a_query_after_a_passthrough_whose_holder_left_reaches_a_new_target() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1bPtmux;\x1b\x1b]0;t", 10);
    c.map.remove(&10);
    deliver(&mut out, &mut c, b"\x07\x1b\\z\x1b[6n", 20);
    expect_chunk(&c.rx[&20], b"");
    expect_chunk(&c.rx[&20], b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\z\x1b[6n");
}

#[test]
fn a_new_passthrough_after_one_whose_holder_left_is_pinned_to_the_new_target() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2), (30, 3)]);
    deliver(&mut out, &mut c, b"\x1bPtmux;\x1b\x1b]0;t", 10);
    c.map.remove(&10);
    deliver(&mut out, &mut c, b"\x07\x1b\\\x1bPtmux;\x1b\x1b]0;u", 20);
    deliver(&mut out, &mut c, b"\x07\x1b\\", 30);
    expect_chunk(&c.rx[&20], b"");
    expect_chunk(
        &c.rx[&20],
        b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\\x1bPtmux;\x1b\x1b]0;u",
    );
    expect_chunk(&c.rx[&20], b"\x07\x1b\\");
    expect_chunk(&c.rx[&30], b"");
    expect_chunk(&c.rx[&30], b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\");
    expect_chunk(&c.rx[&30], b"\x1bPtmux;\x1b\x1b]0;u\x07\x1b\\");
}

#[test]
fn when_the_pinned_target_is_full_another_client_gets_the_passthrough_whole() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1bPtmux;\x1b\x1b]0;t", 10);
    recv_chunk(&c.rx[&20]);
    for _ in 0..15 {
        deliver(&mut out, &mut c, b"~", 10);
        expect_chunk(&c.rx[&20], b"");
    }
    deliver(&mut out, &mut c, b"\x07\x1b\\z\x1b[6n", 10);
    expect_chunk(
        &c.rx[&20],
        b"\x1bPtmux;\x1b\x1b]0;t~~~~~~~~~~~~~~~\x07\x1b\\z\x1b[6n",
    );
}

#[test]
fn when_the_pinned_target_leaves_the_rest_of_a_passthrough_goes_out_whole() {
    let mut out = plain_output();
    let mut c = clients(&[(10, 1), (20, 2)]);
    deliver(&mut out, &mut c, b"\x1bPtmux;\x1b\x1b]0;t", 10);
    c.map.remove(&10);
    deliver(&mut out, &mut c, b"\x07\x1b\\z", 20);
    deliver(&mut out, &mut c, b"\x1b[6n", 20);
    expect_chunk(&c.rx[&20], b"");
    expect_chunk(&c.rx[&20], b"\x1bPtmux;\x1b\x1b]0;t\x07\x1b\\z");
    expect_chunk(&c.rx[&20], b"\x1b[6n");
}
