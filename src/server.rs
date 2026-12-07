use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Result, anyhow};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::ipc;
use crate::paths;
use crate::session::{self, SessionMeta};

/// server::runの引数一式。CLI arg parsingとは切り離してある(fork子で組み立てて渡す)
#[derive(Debug)]
pub struct ServerRunArgs {
    pub id: Uuid,
    pub name: String,
    pub cwd: PathBuf,
    pub shell: PathBuf,
}

mod attach;
mod control;
mod guards;
mod history;
mod pty_io;
mod redraw;
mod signals;
mod stream;
mod vt_filter;

use attach::handle_client;
use control::control_listener_loop;
use guards::SessionFileGuard;
use history::{RAW_LOG_BYTES, RawLog, history_from_env};
use pty_io::{PtyReader, pty_reader_loop, size_answer};
use redraw::{PtySizer, RedrawEvent, Sizer, redraw_loop};
use signals::install_termination_handlers;
use stream::{SizeQuery, StreamState};

/// clientが1つもattachしていないときのPTYサイズ(cols, rows)
const INITIAL_PTY_SIZE: (u16, u16) = (80, 24);

/// 接続ごとのthreadに渡すセッション共通の状態
struct SessionShared {
    sizer: Sizer,
    writer: Mutex<Box<dyn Write + Send>>,
    active_clients: Arc<Mutex<HashMap<u32, ClientHandle>>>,
    output: Output,
    redraw_tx: mpsc::Sender<RedrawEvent>,
    meta: Mutex<SessionMeta>,
    meta_path: PathBuf,
    child_exited: Arc<AtomicBool>,
    child_status: Arc<Mutex<Option<i32>>>,
    foreground: Foreground,
}

/// 今PTYの前面にいるプロセスグループを返す。分からなければNone
pub(super) type Foreground = Arc<dyn Fn() -> Option<i32> + Send + Sync>;

pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(100);
pub(super) const PTY_BUF_SIZE: usize = 4096;
/// 停滞クライアント検出用。ここを超えるとwriteがtimeoutで抜ける
pub(super) const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// handshake中に応答しないクライアントを切るため
pub(super) const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// fanout queueの目安行数(SKEEPER_ATTACH_BUFFER_LINESで上書き可、100byte/行換算をPTY_BUF_SIZEメッセージ数に丸める)
pub(super) const DEFAULT_ATTACH_BUFFER_LINES: usize = 10000;
const APPROX_BYTES_PER_LINE: usize = 100;

/// SKEEPER_ATTACH_BUFFER_LINESからper-client sync_channelのslot数を算出(invalidはdefault、最低1)
pub(super) fn attach_buffer_capacity() -> usize {
    let lines = history::parse_limit(
        std::env::var("SKEEPER_ATTACH_BUFFER_LINES").ok().as_deref(),
        DEFAULT_ATTACH_BUFFER_LINES,
    );
    (lines.saturating_mul(APPROX_BYTES_PER_LINE) / PTY_BUF_SIZE).max(1)
}

fn raw_log_bytes() -> usize {
    raw_log_bytes_for(attach_buffer_capacity())
}

/// queueあふれで切られたclientが続きから再接続できるよう、queueに積める量より多く生出力を残す
fn raw_log_bytes_for(queue_slots: usize) -> usize {
    RAW_LOG_BYTES.max(queue_slots.saturating_mul(PTY_BUF_SIZE).saturating_mul(2))
}

/// pty出力から作る状態(モード・履歴・生出力)。pty_readerとattachが共有する
type Output = Arc<Mutex<StreamState>>;

/// SIGTERM/SIGINTを受けたときに立てるフラグ。メインループが検知して掃除経路へ入る
pub(super) static TERM_REQUESTED: AtomicBool = AtomicBool::new(false);

/// 直近stdinを送ったclientのpid(0は未入力)。detach・切替の対象と、問い合わせを受け取るclientを決める
pub(super) static LAST_STDIN_CLIENT: AtomicU32 = AtomicU32::new(0);

/// 各attachを一意に識別するcounter。同一pidが再attachしてきた際、古い側の後片付けが
/// 「今のslot所有者」を上書きしてしまわないようownership比較に使う。0は無効値
pub(super) static ATTACH_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// attached_loopに配送するイベント。client読み取りとpty出力を1つのchannelで受けて、
/// pty_reader_loopが個別clientのwriteをブロックしないようにする
pub(super) enum ClientEvent {
    /// clientから届いたメッセージ(またはread失敗)
    ClientMsg(io::Result<crate::ipc::ClientMsg>),
    /// pty_reader_loopが読み取ったptyのchunk。`end`はこのchunkまでの生出力の位置
    PtyChunk { data: Arc<Vec<u8>>, end: u64 },
    /// control listenerが受けた `SwitchClient` を、対象clientのattached_loopに配送する。
    /// attached_loopがServerMsg::SwitchToを流して自身のloopを閉じる
    SwitchToRequested(PathBuf),
}

/// 接続中の各clientについて、pty出力を積むevent送信口と個別detachシグナルを持つ。
/// streamはattached_loopが自前で保持しているのでここには入れない
pub(super) struct ClientHandle {
    /// このattachを一意に識別するid。同一pidの新旧attachが混在した際にどちらの
    /// 後片付けが今のslot所有者かを判定するために使う
    pub(super) attach_id: u64,
    /// このclientの端末サイズ。multi-client時にmin集約でpty sizeを決める
    pub(super) cols: u16,
    pub(super) rows: u16,
    pub(super) should_detach: Arc<AtomicBool>,
    /// fanout queueがあふれた。DetachAckを送らずに切り、clientに再接続させる
    pub(super) kicked: Arc<AtomicBool>,
    /// 停滞client検出のためboundedにする。fullでのtry_send失敗を「slow client」と扱い切断経路へ
    pub(super) event_tx: mpsc::SyncSender<ClientEvent>,
}

/// 全clientの最小サイズをPTYの基準サイズにし、変更前後の基準サイズを返す。0 clientなら最後のサイズを保つ
fn reaggregate(
    acl: &HashMap<u32, ClientHandle>,
    sizer: &Mutex<PtySizer>,
) -> ((u16, u16), (u16, u16)) {
    let mut s = sizer.lock().unwrap();
    let before = s.base();
    if let Some((c, r)) = aggregate_min_size(acl) {
        s.set_base(c, r);
    }
    (before, s.base())
}

/// active_clients全体の最小(cols, rows)を求める。0 clientならNone
pub(super) fn aggregate_min_size(acl: &HashMap<u32, ClientHandle>) -> Option<(u16, u16)> {
    let mut cols = u16::MAX;
    let mut rows = u16::MAX;
    let mut any = false;
    for h in acl.values() {
        cols = cols.min(h.cols);
        rows = rows.min(h.rows);
        any = true;
    }
    if any { Some((cols, rows)) } else { None }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum HandleOutcome {
    /// クライアントが自発的にdetachした
    Detached,
    /// クライアントとの接続が意図せず切れた
    Disconnected,
    /// ptyの子プロセスが終了した / SIGTERMが要求された。サーバも終了する
    ChildExited,
}

/// セッションサーバ本体。pty起動 + 制御ソケット + pty出力→scrollback + client accept + attach handlerまでの全機能
#[allow(clippy::too_many_lines)] // 起動シーケンスの直列記述を優先
pub fn run(args: ServerRunArgs) -> Result<()> {
    // 親プロセスのセッションから切り離す(端末のCtrl+C等が伝播しないように)
    // 既にsession leaderの場合はEPERMになるが実害なし
    let _ = nix::unistd::setsid();

    // SIGTERM/SIGINTを受けたら掃除経路を通って落ちるようにハンドラを入れる
    install_termination_handlers()?;

    let ServerRunArgs {
        id,
        name,
        cwd,
        shell,
    } = args;

    let base_dir = paths::runtime_dir()?;
    paths::ensure_runtime_dir(&base_dir)?;
    let meta_path = paths::meta_path(&base_dir, &id);
    let socket_path = paths::socket_path(&base_dir, &id);
    let ctl_socket_path = paths::ctl_path(&base_dir, &id);

    // 以降のどの経路で抜けてもファイル掃除は自動で走る
    let _guard = SessionFileGuard {
        meta_path: &meta_path,
        socket_path: &socket_path,
        ctl_socket_path: &ctl_socket_path,
    };

    // サーバ起動時にstaticフラグを初期化(前回のプロセスからの影響を避ける、defensive)
    TERM_REQUESTED.store(false, Ordering::Release);
    LAST_STDIN_CLIENT.store(0, Ordering::Release);

    // 同じUUIDで残っているstaleなソケットがあれば除去
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&ctl_socket_path);
    let listener = UnixListener::bind(&socket_path)?;
    listener.set_nonblocking(true)?;
    let ctl_listener = UnixListener::bind(&ctl_socket_path)?;

    // HOMEフォールバック(~/.skeeper/runが0755など)でも他ユーザーからconnectできないよう、
    // ソケットのmodeを0600に絞る。XDG_RUNTIME_DIR(0700)配下では冗長だが実害なし
    let owner_only = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(&socket_path, owner_only.clone())?;
    std::fs::set_permissions(&ctl_socket_path, owner_only)?;

    let pty_system = native_pty_system();
    let pty_pair = pty_system
        .openpty(PtySize {
            cols: INITIAL_PTY_SIZE.0,
            rows: INITIAL_PTY_SIZE.1,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| anyhow!("Failed to open pty: {e}"))?;

    let mut cmd = CommandBuilder::new(&shell);
    cmd.cwd(&cwd);
    cmd.env("SKEEPER_SESSION_ID", id.to_string());
    let child = pty_pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| anyhow!("Failed to start shell: {e}"))?;
    // サーバ側はslaveを保持しない(子プロセスだけがslaveを持てば十分)
    drop(pty_pair.slave);

    // 自プロセスのstart timeを取得(孤児判定用)
    let self_pid = std::process::id();
    let self_started_at = session::process_start_time(self_pid)?
        .ok_or_else(|| anyhow!("Failed to get own process start time"))?;

    let meta_initial = SessionMeta {
        id,
        name,
        cwd,
        shell,
        created_at: OffsetDateTime::now_utc(),
        last_attached_at: None,
        server_pid: self_pid,
        server_started_at: self_started_at,
        schema_version: session::SCHEMA_VERSION_CURRENT,
        ipc_protocol_version: ipc::IPC_PROTOCOL_VERSION,
        attached_clients: Vec::new(),
    };
    session::write_meta_atomic(&meta_path, &meta_initial)?;

    // reader/writer取り出し + masterはMutexで包む(mainスレッド内でresize/lockに使うだけ、Arc不要)
    let master_reader = pty_pair
        .master
        .try_clone_reader()
        .map_err(|e| anyhow!("Failed to clone pty reader: {e}"))?;
    let master_writer = pty_pair
        .master
        .take_writer()
        .map_err(|e| anyhow!("Failed to take pty writer: {e}"))?;
    let master: Arc<Mutex<Box<dyn MasterPty + Send>>> = Arc::new(Mutex::new(pty_pair.master));
    let foreground: Foreground = {
        let master = Arc::clone(&master);
        Arc::new(move || master.lock().unwrap().process_group_leader())
    };
    let sizer: Sizer = Arc::new(Mutex::new(PtySizer::new(
        master,
        INITIAL_PTY_SIZE.0,
        INITIAL_PTY_SIZE.1,
    )));
    let (redraw_tx, redraw_rx) = mpsc::channel::<RedrawEvent>();
    {
        let sizer = Arc::clone(&sizer);
        thread::spawn(move || redraw_loop(redraw_rx, sizer));
    }

    let shared = Arc::new(SessionShared {
        sizer,
        writer: Mutex::new(master_writer),
        active_clients: Arc::new(Mutex::new(HashMap::new())),
        output: Arc::new(Mutex::new(StreamState::new(
            history_from_env(),
            RawLog::new(raw_log_bytes()),
        ))),
        redraw_tx,
        meta: Mutex::new(meta_initial),
        meta_path: meta_path.clone(),
        child_exited: Arc::new(AtomicBool::new(false)),
        child_status: Arc::new(Mutex::new(None)),
        foreground,
    });
    let child_exited = Arc::clone(&shared.child_exited);
    let child_status = Arc::clone(&shared.child_status);

    // 制御ソケットの受付スレッド(active_clients/meta/meta_pathを共有)
    {
        let shared = Arc::clone(&shared);
        thread::spawn(move || {
            control_listener_loop(
                &ctl_listener,
                &shared.active_clients,
                &shared.meta,
                &shared.meta_path,
            );
        });
    }

    // 常時実行のバックグラウンドスレッド: ptyのstdoutを読んで、接続中の全クライアントへfanout
    {
        // PTYへの書き込みは入力が詰まるとブロックするので、出力を読むthreadとは分ける
        let (answer_tx, answer_rx) = mpsc::channel::<SizeQuery>();
        {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                for query in answer_rx {
                    let (cols, rows) = shared.sizer.lock().unwrap().current();
                    let mut w = shared.writer.lock().unwrap();
                    let _ = w.write_all(&size_answer(query, cols, rows));
                    let _ = w.flush();
                }
            });
        }
        let ctx = PtyReader {
            active_clients: Arc::clone(&shared.active_clients),
            output: Arc::clone(&shared.output),
            redraw_tx: shared.redraw_tx.clone(),
            last_stdin: &LAST_STDIN_CLIENT,
            answer_size: Box::new(move |query| {
                let _ = answer_tx.send(query);
            }),
            foreground: Arc::clone(&shared.foreground),
        };
        thread::spawn(move || pty_reader_loop(master_reader, ctx));
    }

    // 常時実行のバックグラウンドスレッド: 子プロセス終了を監視してexit codeを保存
    {
        let child_exited = Arc::clone(&child_exited);
        let child_status = Arc::clone(&child_status);
        thread::spawn(move || {
            let mut child = child;
            let exit_code = child
                .wait()
                .ok()
                .and_then(|s| i32::try_from(s.exit_code()).ok());
            *child_status.lock().unwrap() = exit_code;
            child_exited.store(true, Ordering::Release);
        });
    }

    // メインの受付ループ(1接続=1thread)
    loop {
        if child_exited.load(Ordering::Acquire) || TERM_REQUESTED.load(Ordering::Acquire) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let shared = Arc::clone(&shared);
                thread::spawn(move || match handle_client(stream, &shared) {
                    Ok(_) => {}
                    Err(e) => eprintln!("client handling error: {e:#}"),
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(POLL_INTERVAL);
            }
            Err(e) => {
                eprintln!("accept error: {e:#}");
                break;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
