// integration testはcrateごとに独立コンパイルされるため、
// このmoduleを参照しないテストからは全項目がdead_codeに見える
#![allow(dead_code)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use nix::errno::Errno;
use nix::sys::signal::{self, Signal};
use nix::unistd::Pid;
use tempfile::TempDir;
use uuid::Uuid;

use skeeper::ipc::{self, ClientMsg, ServerMsg};
use skeeper::paths;
use skeeper::session;

// どれも届くまでの上限で、通るテストは待たない。CIのdebugビルドは遅いので長めにとる
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
pub const CLEANUP_TIMEOUT: Duration = Duration::from_secs(3);

/// macOSのdefault(`/var/folders/...`)はUnixListener::bindのsockaddr_un(104バイト)を超えることがあるので、常に短いbaseに寄せる
pub fn test_tempdir() -> Result<TempDir> {
    Ok(TempDir::new_in("/tmp")?)
}

/// テスト終了時にサーバプロセスを確実に回収するguard。
/// 通常はSIGTERMでcleanup経路を通す。反応しない場合の保険でSIGKILL。
/// forkで起動したdaemonは`skeeper new -d`の実行プロセスの子孫ではないので、
/// `Child`ではなくpidで管理する
pub struct ServerGuard {
    pub server_pid: Pid,
    // TempDirは所有権を保持してテスト終了までpathを生かす
    pub tmp: TempDir,
    pub base_dir: PathBuf,
    pub id: Uuid,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        // pid 0へのkillはプロセスグループ全体(テスト自身とcargo)に届いてしまう
        if self.server_pid.as_raw() <= 0 {
            return;
        }
        let _ = signal::kill(self.server_pid, Signal::SIGTERM);
        // 最大1.5秒待って自然終了しなければSIGKILL
        for _ in 0..30 {
            if !pid_alive(self.server_pid) {
                return;
            }
            sleep(Duration::from_millis(50));
        }
        let _ = signal::kill(self.server_pid, Signal::SIGKILL);
        // fork子孫ではないためreapできない。pid消滅を短時間待つ
        for _ in 0..20 {
            if !pid_alive(self.server_pid) {
                return;
            }
            sleep(Duration::from_millis(50));
        }
    }
}

impl ServerGuard {
    pub fn socket_path(&self) -> PathBuf {
        paths::socket_path(&self.base_dir, &self.id)
    }
    pub fn ctl_path(&self) -> PathBuf {
        paths::ctl_path(&self.base_dir, &self.id)
    }
    pub fn meta_path(&self) -> PathBuf {
        paths::meta_path(&self.base_dir, &self.id)
    }
    pub fn pid(&self) -> Pid {
        self.server_pid
    }
}

/// pidが生きているかを`kill(pid, 0)`で確認する。fork子孫でないpidはwaitpidで回収できないので、
/// pid消滅をpollingで待つときはこの関数を使う
pub fn pid_alive(pid: Pid) -> bool {
    // EPERM等は「存在するが権限がない」= 生きているとみなす。テスト実行者と同じUIDなので通常は起きない
    !matches!(signal::kill(pid, None), Err(Errno::ESRCH))
}

/// 呼び出し側が保持する`XDG_RUNTIME_DIR`(通常は`TempDir`)へ複数セッションを立てるときのハンドル。
/// `ServerGuard`と違いTempDirを所有せず、複数のハンドルで同じruntime_dirを共有できる
pub struct SessionHandle {
    server_pid: Pid,
    pub base_dir: PathBuf,
    pub id: Uuid,
    pub name: String,
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        // pid 0へのkillはプロセスグループ全体(テスト自身とcargo)に届いてしまう
        if self.server_pid.as_raw() <= 0 {
            return;
        }
        let _ = signal::kill(self.server_pid, Signal::SIGTERM);
        for _ in 0..30 {
            if !pid_alive(self.server_pid) {
                return;
            }
            sleep(Duration::from_millis(50));
        }
        let _ = signal::kill(self.server_pid, Signal::SIGKILL);
        for _ in 0..20 {
            if !pid_alive(self.server_pid) {
                return;
            }
            sleep(Duration::from_millis(50));
        }
    }
}

impl SessionHandle {
    pub fn socket_path(&self) -> PathBuf {
        paths::socket_path(&self.base_dir, &self.id)
    }
    pub fn ctl_path(&self) -> PathBuf {
        paths::ctl_path(&self.base_dir, &self.id)
    }
    pub fn meta_path(&self) -> PathBuf {
        paths::meta_path(&self.base_dir, &self.id)
    }
    pub fn pid(&self) -> Pid {
        self.server_pid
    }
}

/// 開発者のshellでの設定がテストの前提(既定値)を変えないよう、サーバが読む環境変数を外しておく
fn new_daemon_command(runtime_dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skeeper"));
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    for var in [
        "SKEEPER_SCROLLBACK_LINES",
        "SKEEPER_SCROLLBACK_BYTES",
        "SKEEPER_ATTACH_BUFFER_LINES",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

/// 指定した`runtime_dir`を`XDG_RUNTIME_DIR`として`skeeper new -d`を呼び、
/// 立ち上がったdaemonを`SessionHandle`で返す。同じruntime_dirに複数セッションを並べるときに使う
pub fn spawn_server_in(runtime_dir: &Path, name: &str, shell: &str) -> Result<SessionHandle> {
    let status = new_daemon_command(runtime_dir)
        .args(["new", "-d", "--shell", shell, name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        bail!("`skeeper new -d` exited with {status}");
    }

    let base_dir = runtime_dir.join("skeeper");
    let start = Instant::now();
    let handle = loop {
        if let Some(m) = find_started_meta(&base_dir, name) {
            #[allow(clippy::cast_possible_wrap)] // pidは常にpositive i32範囲
            let pid = Pid::from_raw(m.server_pid as i32);
            break SessionHandle {
                server_pid: pid,
                base_dir: base_dir.clone(),
                id: m.id,
                name: name.to_string(),
            };
        }
        if start.elapsed() >= READY_TIMEOUT {
            bail!("meta for '{name}' did not appear within {READY_TIMEOUT:?}");
        }
        sleep(Duration::from_millis(50));
    };

    let sock = handle.socket_path();
    let start = Instant::now();
    while start.elapsed() < READY_TIMEOUT {
        if sock.exists() {
            return Ok(handle);
        }
        sleep(Duration::from_millis(50));
    }
    bail!("server did not create socket within {READY_TIMEOUT:?}")
}

/// `new -d`がserver_pid=0で書く予約metaを除いた、起動済みサーバのmeta
pub fn find_started_meta(base_dir: &Path, name: &str) -> Option<session::SessionMeta> {
    session::list_all_meta(base_dir)
        .ok()?
        .into_iter()
        .find(|m| m.name == name && m.server_pid != 0)
}

pub fn spawn_server(name: &str, shell: &str) -> Result<ServerGuard> {
    spawn_server_with_env(name, shell, &[])
}

/// テスト用のサーバをspawn。TempDirをXDG_RUNTIME_DIRとして渡し、他テストと隔離する。
/// `skeeper new -d`を呼ぶとforkで裏にdaemonが立ち上がる。実行プロセス自体は
/// "Session created: {name}"を出して即終了するので、waitで回収してからmetaを読む
pub fn spawn_server_with_env(
    name: &str,
    shell: &str,
    envs: &[(&str, &str)],
) -> Result<ServerGuard> {
    let tmp = test_tempdir()?;
    let runtime_dir = tmp.path().to_path_buf();

    let status = new_daemon_command(&runtime_dir)
        .envs(envs.iter().copied())
        .args(["new", "-d", "--shell", shell, name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        bail!("`skeeper new -d` exited with {status}");
    }

    let base_dir = runtime_dir.join("skeeper");
    let start = Instant::now();
    let (id, server_pid) = loop {
        if let Some(m) = find_started_meta(&base_dir, name) {
            #[allow(clippy::cast_possible_wrap)] // pidは常にpositive i32範囲
            break (m.id, Pid::from_raw(m.server_pid as i32));
        }
        if start.elapsed() >= READY_TIMEOUT {
            bail!("meta for '{name}' did not appear within {READY_TIMEOUT:?}");
        }
        sleep(Duration::from_millis(50));
    };

    let guard = ServerGuard {
        server_pid,
        tmp,
        base_dir,
        id,
    };

    // socket作成完了もwait(-d完了時点で完了しているはずの二重確認)
    let sock = guard.socket_path();
    let start = Instant::now();
    while start.elapsed() < READY_TIMEOUT {
        if sock.exists() {
            return Ok(guard);
        }
        sleep(Duration::from_millis(50));
    }
    bail!("server did not create socket within {READY_TIMEOUT:?}")
}

pub fn handshake(stream: &mut UnixStream) -> Result<()> {
    handshake_as(stream, std::process::id())
}

/// テスト内で1プロセスから複数clientを模擬するためのHelloバリアント。
/// server側は client_pid をユニークキーとして扱うので、同じテスト内で複数attach
/// させたいときは互いに異なる値を渡す
pub fn handshake_as(stream: &mut UnixStream, client_pid: u32) -> Result<()> {
    ipc::write_client_msg(
        stream,
        &ClientMsg::Hello {
            client_pid,
            cols: 80,
            rows: 24,
            tty: None,
            ssh_connection: None,
            resume: None,
        },
    )?;
    let resp = ipc::read_server_msg(stream)?;
    match resp {
        ServerMsg::HelloOk { .. } => Ok(()),
        other => bail!("expected HelloOk, got {other:?}"),
    }
}

/// 実行権限付きのshスクリプトを`dir`に書き、セッションのshellとして渡せるpathを返す
pub fn write_script(dir: &Path, name: &str, body: &str) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

/// スクリプトが準備できた印として作るファイルが現れるまで待つ
pub fn wait_for_file(path: &Path, timeout: Duration) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if path.exists() {
            return Ok(());
        }
        sleep(Duration::from_millis(50));
    }
    bail!("{} did not appear within {timeout:?}", path.display())
}

/// attach直後に届く再生の内容
#[derive(Debug)]
pub struct Replay {
    pub full: bool,
    pub data: Vec<u8>,
    pub frame_sizes: Vec<usize>,
}

/// 受信を別threadで行うテスト用client。読み取りのtimeoutでframeが壊れないようにchannel経由で受け取る
pub struct TestClient {
    pub stream: UnixStream,
    pub session_id: Uuid,
    rx: std::sync::mpsc::Receiver<ServerMsg>,
    offset: Option<u64>,
    closed: bool,
}

impl Drop for TestClient {
    fn drop(&mut self) {
        // 受信threadがcloneを持っているので、shutdownしないとサーバからはattachしたままに見える
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

impl TestClient {
    pub fn connect(
        socket: &Path,
        client_pid: u32,
        size: (u16, u16),
        resume: Option<ipc::ResumeFrom>,
    ) -> Result<Self> {
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(READ_TIMEOUT))?;
        ipc::write_client_msg(
            &mut stream,
            &ClientMsg::Hello {
                client_pid,
                cols: size.0,
                rows: size.1,
                tty: None,
                ssh_connection: None,
                resume,
            },
        )?;
        let ServerMsg::HelloOk { session_id, .. } = ipc::read_server_msg(&mut stream)? else {
            bail!("expected HelloOk");
        };
        stream.set_read_timeout(None)?;
        let mut reader = stream.try_clone()?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(m) = ipc::read_server_msg(&mut reader) {
                if tx.send(m).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            stream,
            session_id,
            rx,
            offset: None,
            closed: false,
        })
    }

    /// サーバが接続を閉じたのを受信済みか
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn send(&mut self, msg: &ClientMsg) -> Result<()> {
        ipc::write_client_msg(&mut self.stream, msg)?;
        Ok(())
    }

    /// 受信済み位置(ReplayEndの位置、またはその後に届いたOutputの`end`)を付けた再接続の情報
    pub fn resume_from(&self) -> Option<ipc::ResumeFrom> {
        self.offset.map(|offset| ipc::ResumeFrom {
            session_id: self.session_id,
            offset,
        })
    }

    pub fn recv(&mut self, timeout: Duration) -> Option<ServerMsg> {
        if self.closed {
            return None;
        }
        let msg = match self.rx.recv_timeout(timeout) {
            Ok(m) => m,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.closed = true;
                return None;
            }
        };
        match &msg {
            ServerMsg::ReplayStart { .. } => {
                self.offset = None;
            }
            ServerMsg::ReplayEnd { offset } => {
                self.offset = Some(*offset);
            }
            ServerMsg::Output { end, .. } => self.offset = Some(*end),
            _ => {}
        }
        Some(msg)
    }

    pub fn read_replay(&mut self) -> Result<Replay> {
        let Some(ServerMsg::ReplayStart { full }) = self.recv(READ_TIMEOUT) else {
            bail!("expected ReplayStart");
        };
        let mut data = Vec::new();
        let mut frame_sizes = Vec::new();
        loop {
            match self.recv(READ_TIMEOUT) {
                Some(ServerMsg::Stdout(b)) => {
                    frame_sizes.push(b.len());
                    data.extend(b);
                }
                Some(ServerMsg::ReplayEnd { .. }) => {
                    return Ok(Replay {
                        full,
                        data,
                        frame_sizes,
                    });
                }
                other => bail!("unexpected message during replay: {other:?}"),
            }
        }
    }

    /// `dur`の間に届いた出力を連結して返す
    pub fn collect_for(&mut self, dur: Duration) -> Vec<u8> {
        let deadline = Instant::now() + dur;
        let mut out = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.recv(left) {
                Some(msg) => out.extend(output_bytes(msg).unwrap_or_default()),
                None => break,
            }
        }
        out
    }

    /// `needle`が届くまで出力を読み、それまでに届いた分を返す
    pub fn wait_for(&mut self, needle: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if let Some(b) = self.recv(left).and_then(output_bytes) {
                out.extend(b);
                if contains(&out, needle) {
                    return Ok(out);
                }
            }
            if self.closed {
                bail!(
                    "connection closed before receiving {:?}",
                    String::from_utf8_lossy(needle)
                );
            }
        }
        bail!(
            "did not receive {:?} within {timeout:?}; got {:?}",
            String::from_utf8_lossy(needle),
            String::from_utf8_lossy(&out)
        )
    }

    /// 出力が`quiet`の間途切れるまで読み捨てる
    pub fn drain_until_quiet(&mut self, quiet: Duration, max: Duration) {
        let deadline = Instant::now() + max;
        while Instant::now() < deadline {
            if self.recv(quiet).is_none() {
                return;
            }
        }
    }
}

/// 再生(Stdout)と再生後(Output)のどちらでも、端末に書く出力
pub fn output_bytes(msg: ServerMsg) -> Option<Vec<u8>> {
    match msg {
        ServerMsg::Stdout(b) | ServerMsg::Output { data: b, .. } => Some(b),
        _ => None,
    }
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// `\n`区切りの10進数の行が1ずつ増えているかを確かめる。最後の改行なしの行は無視する
pub fn assert_consecutive_numbers(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let mut lines: Vec<&str> = text.split('\n').collect();
    lines.pop();
    let numbers: Vec<u64> = lines
        .iter()
        .map(|l| l.trim_matches('\r'))
        .filter(|l| !l.is_empty())
        .map(|l| {
            l.parse()
                .unwrap_or_else(|_| panic!("not a number line: {l:?}"))
        })
        .collect();
    assert!(numbers.len() > 1, "too few lines: {}", numbers.len());
    for w in numbers.windows(2) {
        assert_eq!(
            w[1],
            w[0] + 1,
            "gap or duplicate between {} and {}",
            w[0],
            w[1]
        );
    }
}
