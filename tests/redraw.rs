mod common;

use std::net::Shutdown;
use std::thread::sleep;
use std::time::Duration;

use anyhow::Result;

use skeeper::ipc::ClientMsg;

use common::{TestClient, contains, spawn_server, test_tempdir, write_script};

const WAIT: Duration = Duration::from_secs(3);
const QUIET: Duration = Duration::from_millis(500);
/// スクリプトが代替画面に入り終わるまでの余裕
const SETTLE: Duration = Duration::from_millis(300);

/// 代替画面に入り、SIGWINCHのたびに画面を消去してから今のサイズを出すアプリ
const CLEARING_ALT_APP: &str = r#"printf 'MAIN\n'
printf '\033[?1049h'
trap 'printf "\033[2JWINCH %s\n" "$(stty size)"' WINCH
printf 'ALT\n'
while :; do sleep 0.05; done
"#;

/// 代替画面に入り、行・列が変わったときだけ画面消去なしで今のサイズを出すアプリ
const PLAIN_ALT_APP: &str = r#"printf '\033[?1049h'
last=$(stty size)
trap 'now=$(stty size); [ "$now" != "$last" ] && printf "WINCH %s\n" "$now"; last=$now' WINCH
while :; do sleep 0.05; done
"#;

/// 通常画面のまま、SIGWINCHが来たら印を出すアプリ
const MAIN_SCREEN_APP: &str = r#"trap 'printf "WINCH %s\n" "$(stty size)"' WINCH
printf 'READY\n'
while :; do sleep 0.05; done
"#;

#[test]
fn alt_app_redraws_when_another_client_attaches_with_same_size() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(dir.path(), "app.sh", CLEARING_ALT_APP)?;
    let server = spawn_server("test-redraw-attach", app.to_str().unwrap())?;
    sleep(SETTLE);

    let mut c1 = TestClient::connect(&server.socket_path(), 10_001, (80, 24), None)?;
    c1.read_replay()?;
    c1.wait_for(b"WINCH 24 80", WAIT)?;
    c1.drain_until_quiet(QUIET, WAIT);

    let mut c2 = TestClient::connect(&server.socket_path(), 10_002, (80, 24), None)?;
    c2.read_replay()?;
    let out = c2.collect_for(Duration::from_millis(800));
    assert!(
        contains(&out, b"WINCH 24 80"),
        "{:?}",
        String::from_utf8_lossy(&out)
    );
    // 画面消去で描き直したアプリには1行縮めを使わない
    assert!(
        !contains(&out, b"WINCH 23 80"),
        "{:?}",
        String::from_utf8_lossy(&out)
    );
    Ok(())
}

#[test]
fn app_ignoring_pixel_change_redraws_after_one_row_shrink_and_size_is_restored() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(dir.path(), "app.sh", PLAIN_ALT_APP)?;
    let server = spawn_server("test-redraw-row", app.to_str().unwrap())?;
    sleep(SETTLE);

    let mut c1 = TestClient::connect(&server.socket_path(), 10_011, (80, 24), None)?;
    c1.read_replay()?;
    let out = c1.collect_for(Duration::from_millis(2500));
    let text = String::from_utf8_lossy(&out);
    let shrunk = text.find("WINCH 23 80").expect(&text);
    let restored = text.rfind("WINCH 24 80").expect(&text);
    assert!(shrunk < restored, "{text:?}");
    Ok(())
}

#[test]
fn main_screen_app_is_not_signalled_on_attach() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(dir.path(), "app.sh", MAIN_SCREEN_APP)?;
    let server = spawn_server("test-redraw-main", app.to_str().unwrap())?;
    sleep(SETTLE);

    // サーバのPTYは80x24で作られるので、同じサイズならresizeも起きない
    let mut c1 = TestClient::connect(&server.socket_path(), 10_021, (80, 24), None)?;
    let replay = c1.read_replay()?;
    assert!(contains(&replay.data, b"READY"));
    let out = c1.collect_for(QUIET);
    assert!(
        !contains(&out, b"WINCH"),
        "{:?}",
        String::from_utf8_lossy(&out)
    );
    Ok(())
}

#[test]
fn alt_app_redraws_when_a_larger_client_resizes_without_changing_the_minimum() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(dir.path(), "app.sh", CLEARING_ALT_APP)?;
    let server = spawn_server("test-redraw-resize", app.to_str().unwrap())?;
    sleep(SETTLE);

    let mut small = TestClient::connect(&server.socket_path(), 10_031, (80, 24), None)?;
    small.read_replay()?;
    let mut big = TestClient::connect(&server.socket_path(), 10_032, (100, 30), None)?;
    big.read_replay()?;
    small.drain_until_quiet(QUIET, WAIT);
    big.drain_until_quiet(QUIET, WAIT);

    big.send(&ClientMsg::Resize {
        cols: 120,
        rows: 40,
    })?;
    big.wait_for(b"WINCH 24 80", WAIT)?;
    Ok(())
}

#[test]
fn resumed_client_in_alt_screen_gets_a_redraw() -> Result<()> {
    let dir = test_tempdir()?;
    let app = write_script(dir.path(), "app.sh", CLEARING_ALT_APP)?;
    let server = spawn_server("test-redraw-resume", app.to_str().unwrap())?;
    sleep(SETTLE);

    let mut c1 = TestClient::connect(&server.socket_path(), 10_041, (80, 24), None)?;
    c1.read_replay()?;
    c1.wait_for(b"WINCH 24 80", WAIT)?;
    c1.drain_until_quiet(QUIET, WAIT);
    let resume = c1.resume_from();
    c1.stream.shutdown(Shutdown::Both)?;
    sleep(Duration::from_millis(200));

    let mut c2 = TestClient::connect(&server.socket_path(), 10_041, (80, 24), resume)?;
    let replay = c2.read_replay()?;
    assert!(!replay.full);
    c2.wait_for(b"WINCH 24 80", WAIT)?;
    Ok(())
}
