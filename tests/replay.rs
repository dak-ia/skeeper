mod common;

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::thread::sleep;
use std::time::Duration;

use anyhow::{Result, bail};
use uuid::Uuid;

use skeeper::ipc::{self, ClientMsg, REPLAY_CHUNK_BYTES, ResumeFrom, ServerMsg};

use common::{
    READ_TIMEOUT, TestClient, assert_consecutive_numbers, contains, spawn_server,
    spawn_server_with_env, test_tempdir, wait_for_file, write_script,
};

const WAIT: Duration = Duration::from_secs(10);

/// 1ずつ増える数を1行ずつ出し続けるアプリ
const COUNTER_APP: &str = r"i=0
while :; do i=$((i+1)); echo $i; done
";

#[test]
fn replay_keeps_main_screen_history_but_not_alt_screen_output() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(
        dir.path(),
        "app.sh",
        "printf 'MAIN\\n'\nprintf '\\033[?1049h'\nprintf 'ALT\\n'\nwhile :; do sleep 1; done\n",
    )?;
    let server = spawn_server("test-replay-alt", app.to_str().unwrap())?;
    sleep(Duration::from_millis(300));

    let mut c = TestClient::connect(&server.socket_path(), 20_001, (80, 24), None)?;
    let replay = c.read_replay()?;
    assert!(replay.full);
    assert!(contains(&replay.data, b"MAIN"));
    assert!(!contains(&replay.data, b"ALT"));
    assert!(contains(&replay.data, b"\x1b[?1049h"));
    Ok(())
}

#[test]
fn replay_does_not_ask_the_attaching_terminal_anything() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(
        dir.path(),
        "app.sh",
        r"printf 'BEFORE\n'
printf '\033[>0q\033[?u\033[?2026$p\033[16t\033[?1016$p\033[?1004h\033[c\033[6n'
printf '\033P+q544e\033\\\033P$qm\033\\\033]52;c;?\007\033[?996n\033[?1004l'
printf '\033_Gi=1,a=q;AAAA\033\\\033[?1;1;0S\033[?4m\033]17;?\007\033[x'
printf 'AFTER\n'
while :; do sleep 1; done
",
    )?;
    let server = spawn_server("test-replay-queries", app.to_str().unwrap())?;
    sleep(Duration::from_millis(300));

    let mut c = TestClient::connect(&server.socket_path(), 20_001, (80, 24), None)?;
    let replay = c.read_replay()?;
    assert!(contains(&replay.data, b"BEFORE"));
    assert!(contains(&replay.data, b"AFTER"));
    for query in [
        &b"\x1b[>0q"[..],
        b"\x1b[?u",
        b"$p",
        b"\x1b[16t",
        b"\x1b[?1004h",
        b"\x1b[c",
        b"\x1b[6n",
        b"\x1bP",
        b"\x1b]52",
        b"\x1b[?996n",
        b"\x1b_",
        b"\x1b[?1;1;0S",
        b"\x1b[?4m",
        b"\x1b]17",
        b"\x1b[x",
    ] {
        assert!(
            !contains(&replay.data, query),
            "{}",
            String::from_utf8_lossy(query)
        );
    }
    Ok(())
}

#[test]
fn modes_and_events_left_by_a_finished_job_are_not_replayed() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(
        dir.path(),
        "app.sh",
        r#"set -m
sh -c 'printf "\033[?1000h\033[?1006h\033]9;done\007\033]52;c;aGk=\007\033[6n"; sleep 0.3'
printf 'AFTER\n'
while :; do sleep 1; done
"#,
    )?;
    let server = spawn_server("test-replay-finished-job", app.to_str().unwrap())?;
    sleep(Duration::from_millis(500));

    let mut c = TestClient::connect(&server.socket_path(), 20_011, (80, 24), None)?;
    let replay = c.read_replay()?;
    assert!(contains(&replay.data, b"AFTER"));
    for unexpected in [
        &b"\x1b[?1000h"[..],
        b"\x1b[?1006h",
        b"\x1b]9",
        b"\x1b]52",
        b"\x1b[6n",
    ] {
        assert!(
            !contains(&replay.data, unexpected),
            "{}",
            String::from_utf8_lossy(unexpected)
        );
    }
    Ok(())
}

#[test]
fn input_modes_of_a_job_still_in_front_are_replayed() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(
        dir.path(),
        "app.sh",
        r#"set -m
sh -c 'printf "\033[?1000hREADY\n"; while :; do sleep 1; done'
"#,
    )?;
    let server = spawn_server("test-replay-running-job", app.to_str().unwrap())?;
    sleep(Duration::from_millis(500));

    let mut c = TestClient::connect(&server.socket_path(), 20_012, (80, 24), None)?;
    let replay = c.read_replay()?;
    assert!(contains(&replay.data, b"READY"));
    assert!(contains(&replay.data, b"\x1b[?1000h"));
    Ok(())
}

#[test]
fn large_replay_is_split_into_frames_and_ends_with_a_marker() -> Result<()> {
    let dir = test_tempdir()?;
    // 640byteの行を5000行(改行の変換込みで約3.2MB)出す
    let app = write_script(
        dir.path(),
        "app.sh",
        r#"s=xxxxxxxxxx; s=$s$s; s=$s$s; s=$s$s; s=$s$s; s=$s$s; s=$s$s
i=0
while [ $i -lt 5000 ]; do printf '%s\n' "$s"; i=$((i+1)); done
printf 'DONE\n'
: > "$0.ready"
while :; do sleep 1; done
"#,
    )?;
    let server = spawn_server("test-replay-large", app.to_str().unwrap())?;
    wait_for_file(&app.with_extension("sh.ready"), Duration::from_secs(10))?;
    // DONEがPTYからサーバに読み取られるまでの余裕
    sleep(Duration::from_millis(300));

    let mut c = TestClient::connect(&server.socket_path(), 20_011, (80, 24), None)?;
    let replay = c.read_replay()?;
    assert!(contains(&replay.data, b"DONE"));
    assert!(replay.data.len() > 3 * REPLAY_CHUNK_BYTES);
    assert!(replay.frame_sizes.len() >= 4);
    assert!(replay.frame_sizes.iter().all(|n| *n <= REPLAY_CHUNK_BYTES));
    Ok(())
}

#[test]
fn resume_with_another_session_id_gets_a_full_replay() -> Result<()> {
    let server = spawn_server("test-replay-other-id", "/bin/cat")?;
    let resume = ResumeFrom {
        session_id: Uuid::from_u128(0xdead),
        offset: 0,
    };
    let mut c = TestClient::connect(&server.socket_path(), 20_021, (80, 24), Some(resume))?;
    assert!(c.read_replay()?.full);
    Ok(())
}

#[test]
fn resume_sends_only_output_produced_while_disconnected() -> Result<()> {
    let server = spawn_server("test-replay-resume", "/bin/cat")?;

    let mut c1 = TestClient::connect(&server.socket_path(), 20_031, (80, 24), None)?;
    c1.read_replay()?;
    c1.send(&ClientMsg::Stdin(b"one\n".to_vec()))?;
    c1.wait_for(b"one", WAIT)?;
    c1.drain_until_quiet(Duration::from_millis(300), WAIT);
    let resume = c1.resume_from();
    assert!(resume.is_some());
    c1.stream.shutdown(Shutdown::Both)?;

    let mut c2 = TestClient::connect(&server.socket_path(), 20_032, (80, 24), None)?;
    c2.read_replay()?;
    c2.send(&ClientMsg::Stdin(b"two\n".to_vec()))?;
    c2.wait_for(b"two", WAIT)?;
    c2.drain_until_quiet(Duration::from_millis(300), WAIT);

    let mut c1b = TestClient::connect(&server.socket_path(), 20_031, (80, 24), resume)?;
    let replay = c1b.read_replay()?;
    assert!(!replay.full);
    assert!(contains(&replay.data, b"two"));
    assert!(!contains(&replay.data, b"one"));
    Ok(())
}

#[test]
fn resume_does_not_ask_the_reconnecting_terminal_anything() -> Result<()> {
    let server = spawn_server("test-replay-resume-queries", "/bin/cat")?;

    let mut c1 = TestClient::connect(&server.socket_path(), 20_071, (80, 24), None)?;
    c1.read_replay()?;
    c1.drain_until_quiet(Duration::from_millis(300), WAIT);
    let resume = c1.resume_from();
    c1.stream.shutdown(Shutdown::Both)?;

    let mut c2 = TestClient::connect(&server.socket_path(), 20_072, (80, 24), None)?;
    c2.read_replay()?;
    c2.send(&ClientMsg::Stdin(
        b"\x1b[>0q\x1b]11;?\x07\x1b[?1004hDONE\x1b[?1004l\n".to_vec(),
    ))?;
    c2.wait_for(b"DONE\x1b[?1004l", WAIT)?;
    c2.drain_until_quiet(Duration::from_millis(300), WAIT);

    let mut c1b = TestClient::connect(&server.socket_path(), 20_071, (80, 24), resume)?;
    let replay = c1b.read_replay()?;
    assert!(!replay.full);
    assert!(contains(&replay.data, b"DONE"));
    for query in [&b"\x1b[>0q"[..], b"\x1b]11;?", b"\x1b[?1004h"] {
        assert!(
            !contains(&replay.data, query),
            "{}",
            String::from_utf8_lossy(query)
        );
    }
    Ok(())
}

#[test]
fn only_one_attached_terminal_is_asked_and_it_follows_the_typist() -> Result<()> {
    let dir = test_tempdir()?;
    let go = dir.path().join("go");
    let go_late = dir.path().join("go-late");
    let app = write_script(
        dir.path(),
        "app.sh",
        &format!(
            r#"while [ ! -f "{go}" ]; do sleep 0.05; done
printf '\033[>0qFIRST\n'
trap 'printf "\033[>0qW\n"' WINCH
# trapしたシグナルでreadが失敗して抜けないよう、失敗は読み直す
while :; do
  IFS= read -r line || continue
  case "$line" in
    late) while [ ! -f "{go_late}" ]; do sleep 0.05; done;;
    alt) printf '\033[?1049h';;
  esac
  printf '\033[>0qQ%s\n' "$line"
done
"#,
            go = go.display(),
            go_late = go_late.display()
        ),
    )?;
    let server = spawn_server("test-replay-query-target", app.to_str().unwrap())?;
    let query = b"\x1b[>0q";

    let mut a = TestClient::connect(&server.socket_path(), 20_081, (80, 24), None)?;
    a.read_replay()?;
    let mut b = TestClient::connect(&server.socket_path(), 20_082, (80, 24), None)?;
    b.read_replay()?;

    // まだ誰も入力していないので、最後にattachしたbだけが問い合わせを受け取る
    std::fs::write(&go, b"")?;
    assert!(contains(&b.wait_for(b"FIRST", WAIT)?, b"\x1b[>0qFIRST"));
    assert!(!contains(&a.wait_for(b"FIRST", WAIT)?, query));

    // aが入力すると、以降はaだけが受け取る
    a.send(&ClientMsg::Stdin(b"one\n".to_vec()))?;
    assert!(contains(&a.wait_for(b"Qone", WAIT)?, b"\x1b[>0qQone"));
    assert!(!contains(&b.wait_for(b"Qone", WAIT)?, query));
    b.drain_until_quiet(Duration::from_millis(300), WAIT);

    // 問い合わせを除かれたbも、代替画面でresizeによる再描画を挟んでも、受信済み位置は生出力と合っている
    a.send(&ClientMsg::Stdin(b"alt\n".to_vec()))?;
    b.wait_for(b"Qalt", WAIT)?;
    b.send(&ClientMsg::Resize {
        cols: 100,
        rows: 30,
    })?;
    let mut redrawn = b.wait_for(b"W\r\n", WAIT)?;
    redrawn.extend(b.collect_for(Duration::from_millis(1500)));
    assert!(!contains(&redrawn, query));
    b.drain_until_quiet(Duration::from_millis(300), WAIT);
    let resume = b.resume_from();
    b.stream.shutdown(Shutdown::Both)?;
    a.send(&ClientMsg::Stdin(b"two\n".to_vec()))?;
    a.wait_for(b"Qtwo", WAIT)?;
    a.drain_until_quiet(Duration::from_millis(300), WAIT);
    let mut b = TestClient::connect(&server.socket_path(), 20_082, (80, 24), resume)?;
    let replay = b.read_replay()?;
    assert!(!replay.full);
    assert_eq!(
        String::from_utf8_lossy(&replay.data),
        "two\r\nQtwo\r\n",
        "切断中の出力が欠けも重複もなく、問い合わせだけ除かれて届く"
    );
    // 再接続による再描画のSIGWINCHがアプリのreadと重なると、macOSのshでは入力が欠ける
    b.collect_for(Duration::from_millis(1500));

    // 問い合わせを受け取っていたaがdetachすると、残ったbが受け取る
    a.send(&ClientMsg::Stdin(b"late\n".to_vec()))?;
    a.wait_for(b"late", WAIT)?;
    a.send(&ClientMsg::Detach)?;
    wait_until_detached(&server.meta_path(), 20_081)?;
    std::fs::write(&go_late, b"")?;
    assert!(contains(&b.wait_for(b"Qlate", WAIT)?, b"\x1b[>0qQlate"));
    Ok(())
}

/// サーバが`client_pid`を接続中のclientから外し終えるまで待つ
fn wait_until_detached(meta_path: &std::path::Path, client_pid: u32) -> Result<()> {
    let deadline = std::time::Instant::now() + WAIT;
    while std::time::Instant::now() < deadline {
        if let Ok(m) = skeeper::session::read_meta(meta_path)
            && !m.attached_clients.iter().any(|c| c.pid == client_pid)
        {
            return Ok(());
        }
        sleep(Duration::from_millis(20));
    }
    bail!("client {client_pid} was not detached")
}

#[test]
fn full_attach_during_continuous_output_has_no_gap_or_duplicate() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(dir.path(), "app.sh", COUNTER_APP)?;
    let server = spawn_server("test-replay-catchup", app.to_str().unwrap())?;
    sleep(Duration::from_millis(300));

    let mut c = TestClient::connect(&server.socket_path(), 20_041, (80, 24), None)?;
    let mut data = c.read_replay()?.data;
    data.extend(c.collect_for(Duration::from_millis(500)));
    assert_consecutive_numbers(&data);
    Ok(())
}

#[test]
fn client_is_not_cut_while_a_large_replay_is_sent_during_output() -> Result<()> {
    let dir = test_tempdir()?;
    // 約30MBの履歴を貯めてから、数を1行ずつ出し続ける
    let app = write_script(
        dir.path(),
        "app.sh",
        r#"s=xxxxxxxxxx; s=$s$s; s=$s$s; s=$s$s; s=$s$s; s=$s$s; s=$s$s; s=$s$s; s=$s$s; s=$s$s
i=0
while [ $i -lt 6000 ]; do printf '%s\n' "$s"; i=$((i+1)); done
: > "$0.ready"
n=0
while :; do n=$((n+1)); echo $n; sleep 0.002; done
"#,
    )?;
    // queueを数スロットに絞り、登録してから再生を送る実装ならあふれる状態にする
    let server = spawn_server_with_env(
        "test-replay-large-live",
        app.to_str().unwrap(),
        &[("SKEEPER_ATTACH_BUFFER_LINES", "400")],
    )?;
    wait_for_file(&app.with_extension("sh.ready"), Duration::from_secs(20))?;

    let mut c = TestClient::connect(&server.socket_path(), 20_045, (80, 24), None)?;
    let replay = c.read_replay()?;
    assert!(replay.data.len() > 10 * REPLAY_CHUNK_BYTES);
    let live = c.collect_for(Duration::from_millis(500));
    assert!(!c.is_closed(), "client was cut while the replay was sent");

    let marker = b"xx\r\n";
    let tail_start = replay
        .data
        .windows(marker.len())
        .rposition(|w| w == marker)
        .map_or(0, |p| p + marker.len());
    let mut numbers = replay.data[tail_start..].to_vec();
    numbers.extend(live);
    assert_consecutive_numbers(&numbers);
    Ok(())
}

#[test]
fn resume_during_continuous_output_has_no_gap_or_duplicate() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(dir.path(), "app.sh", COUNTER_APP)?;
    let server = spawn_server("test-replay-resume-stream", app.to_str().unwrap())?;
    sleep(Duration::from_millis(300));

    let mut c1 = TestClient::connect(&server.socket_path(), 20_051, (80, 24), None)?;
    let mut data = c1.read_replay()?.data;
    data.extend(c1.collect_for(Duration::from_millis(300)));
    let resume = c1.resume_from();
    // サーバがqueueのあふれで先に切っていると、macOSではENOTCONNになる
    let _ = c1.stream.shutdown(Shutdown::Both);
    sleep(Duration::from_millis(200));

    let mut c2 = TestClient::connect(&server.socket_path(), 20_051, (80, 24), resume)?;
    let replay = c2.read_replay()?;
    assert!(!replay.full);
    data.extend(replay.data);
    data.extend(c2.collect_for(Duration::from_millis(300)));
    assert_consecutive_numbers(&data);
    Ok(())
}

#[test]
fn slow_client_is_cut_without_detach_ack_and_resumes_without_loss() -> Result<()> {
    let dir = test_tempdir()?;
    // attachを待ってから一気に約1MB出し、その後はゆっくり出し続ける
    let app = write_script(
        dir.path(),
        "app.sh",
        r"sleep 1
i=0
while [ $i -lt 20000 ]; do i=$((i+1)); printf '%050d\n' $i; done
while :; do i=$((i+1)); printf '%050d\n' $i; sleep 0.1; done
",
    )?;
    let server = spawn_server_with_env(
        "test-replay-kick",
        app.to_str().unwrap(),
        &[("SKEEPER_ATTACH_BUFFER_LINES", "1")],
    )?;

    let mut stream = UnixStream::connect(server.socket_path())?;
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    ipc::write_client_msg(
        &mut stream,
        &ClientMsg::Hello {
            client_pid: 20_061,
            cols: 80,
            rows: 24,
            tty: None,
            ssh_connection: None,
            resume: None,
        },
    )?;
    let ServerMsg::HelloOk { session_id, .. } = ipc::read_server_msg(&mut stream)? else {
        bail!("expected HelloOk");
    };
    let mut offset = None;
    let mut data = Vec::new();
    // 読まずに待って、出力の山でサーバのqueueをあふれさせる
    sleep(Duration::from_millis(2500));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if std::time::Instant::now() > deadline {
            bail!("server did not cut the slow client");
        }
        match ipc::read_server_msg(&mut stream) {
            Ok(ServerMsg::ReplayStart { .. }) => offset = None,
            Ok(ServerMsg::ReplayEnd { offset: o }) => offset = Some(o),
            // 再生の分は捨てて、再生後の続きだけを並べる
            Ok(ServerMsg::Stdout(_)) => {}
            Ok(ServerMsg::Output { data: b, end }) => {
                offset = Some(end);
                data.extend(b);
            }
            Ok(ServerMsg::DetachAck) => bail!("slow client must not receive DetachAck"),
            Ok(other) => bail!("unexpected message: {other:?}"),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                break;
            }
            Err(e) => bail!("expected the server to close the socket, got: {e}"),
        }
    }
    let offset = offset.expect("replay should have ended before the cut");

    let mut c2 = TestClient::connect(
        &server.socket_path(),
        20_061,
        (80, 24),
        Some(ResumeFrom { session_id, offset }),
    )?;
    let replay = c2.read_replay()?;
    assert!(!replay.full);
    data.extend(replay.data);
    data.extend(c2.collect_for(Duration::from_millis(500)));
    assert_consecutive_numbers(&data);
    Ok(())
}
