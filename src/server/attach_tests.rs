use super::*;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use portable_pty::{MasterPty, PtySize, native_pty_system};
use tempfile::tempdir;
use time::macros::datetime;
use uuid::Uuid;

use crate::ipc::{self, ClientMsg};
use crate::server::history::{History, RawLog};
use crate::server::redraw::PtySizer;
use crate::server::stream::StreamState;
use crate::session::{self, SessionMeta};

fn fixture_meta() -> SessionMeta {
    let fixed = datetime!(2000-01-02 03:04:05 UTC);
    SessionMeta {
        id: Uuid::from_u128(0x1),
        name: "sess".to_string(),
        cwd: PathBuf::from("/"),
        shell: PathBuf::from("/bin/sh"),
        created_at: fixed,
        last_attached_at: None,
        server_pid: 1,
        server_started_at: fixed,
        schema_version: session::SCHEMA_VERSION_CURRENT,
        ipc_protocol_version: crate::ipc::IPC_PROTOCOL_VERSION,
        attached_clients: Vec::new(),
    }
}

#[test]
fn handle_client_disconnects_when_client_sends_non_hello() {
    // 最初のメッセージがHello以外(ここではDetach)なら、handle_clientは無言でshutdownし
    // HandleOutcome::Disconnectedを返す。プロトコル違反を検知した経路のsmoke test
    let (mut client, server) = UnixStream::pair().unwrap();

    // handle_client呼び出し前にkernel bufferへ書き込んでおくと、
    // handshake内のread_client_msgが即座に読み取れる
    ipc::write_client_msg(&mut client, &ClientMsg::Detach).unwrap();

    let pty = native_pty_system()
        .openpty(PtySize {
            cols: 24,
            rows: 8,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let master: Arc<Mutex<Box<dyn MasterPty + Send>>> = Arc::new(Mutex::new(pty.master));
    let dir = tempdir().unwrap();
    let meta_path = dir.path().join("m.json");
    let (redraw_tx, _redraw_rx) = mpsc::channel();
    let shared = SessionShared {
        sizer: Arc::new(Mutex::new(PtySizer::new(master, 24, 8))),
        // 拒否経路ではwriter/masterへの実書き込みは発生しないので、writerはsinkでよい
        writer: Mutex::new(Box::new(io::sink())),
        active_clients: Arc::new(Mutex::new(HashMap::new())),
        output: Arc::new(Mutex::new(StreamState::new(
            History::new(100, 1024),
            RawLog::new(1024),
        ))),
        redraw_tx,
        meta: Mutex::new(fixture_meta()),
        meta_path: meta_path.clone(),
        child_exited: Arc::new(AtomicBool::new(false)),
        child_status: Arc::new(Mutex::new(None)),
        foreground: Arc::new(|| None),
    };

    let outcome = handle_client(server, &shared).expect("handle_client");

    assert!(matches!(outcome, HandleOutcome::Disconnected));
    // 拒否時にサーバは状態を触らないこと(active_clients未登録、meta.attached_clientsそのまま)
    assert!(shared.active_clients.lock().unwrap().is_empty());
    assert!(shared.meta.lock().unwrap().attached_clients.is_empty());
    // meta_pathは書き込まれていない(HelloOk成功後にしか書かない)
    assert!(!meta_path.exists());

    // client側は接続を切られているはず。追加writeがEPIPE等で失敗することを確認
    let write_res = ipc::write_client_msg(&mut client, &ClientMsg::Detach);
    assert!(write_res.is_err());
}
