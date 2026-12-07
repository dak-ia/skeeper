# skeeper

Minimal terminal session keeper.

[![CI](https://github.com/dak-ia/skeeper/actions/workflows/test.yml/badge.svg)](https://github.com/dak-ia/skeeper/actions/workflows/test.yml)

## 📖 Overview / 概要

`skeeper` keeps shell sessions alive across terminal disconnects. Unlike tmux/screen, skeeper focuses solely on **session persistence** — no window management, no key bindings, no scripting layer. Each session is a single shell + PTY that survives client disconnects; attach and detach are plain subcommands.

`skeeper`は、ターミナルが切れてもshell sessionを生かし続けるためのツールです。tmux/screenのようなwindow管理・key binding・scripting層は持たず、**セッション永続化**だけに絞っています。1つのsessionは1つのshellと1つのPTYから成り、client側が落ちても残り続けます。attachとdetachはそれぞれ独立したsubcommandで扱います。

Design pillars / 設計方針:

- **Do one thing / 1つのことに徹する** — session persistence, nothing else.
- **Multi-client / Multi-client対応** — multiple terminals can attach to the same session simultaneously; each sees the same PTY output.
- **Recoverable / 障害復旧しやすい** — metadata on disk lets `list`/`prune` inspect and repair sessions after crashes.

## 🚀 Quick start

```sh
# Create a new session and attach / 新規sessionを作成してattach
skeeper new myproject

# Create without attaching / attachせず作成だけ
skeeper new -d myproject

# List current sessions / 一覧
skeeper list

# Attach to a session (or omit the name for a picker) / attach(名前省略で対話pickerが開く)
skeeper attach myproject

# Detach current attach (daemon and shell keep running) / 現attachから抜ける(daemonとshellは残る)
skeeper detach

# Kill a session and clean up its files / sessionを終了しfileも掃除
skeeper kill myproject
```

Every subcommand has a short alias: `n`(new) `a`(attach) `ls`(list) `d`(detach) `r`(rename) `k`(kill) `p`(prune).

各subcommandには短いaliasが用意されています: `n`(new)・`a`(attach)・`ls`(list)・`d`(detach)・`r`(rename)・`k`(kill)・`p`(prune)。

`skeeper list --detail` (short: `-d`) also shows attached clients, TTYs, SSH origins, and attach times.

`skeeper list --detail`(短縮は`-d`)を使うと、attach中のclientのTTY・SSH origin・attach時刻まで一覧に表示されます。

## 📜 Scrollback / 履歴

skeeper does not take over your terminal's screen. On attach, the session's recent output is replayed into your terminal, so you scroll back with your terminal as usual. Output drawn by full-screen apps such as vim is not kept in the history; those apps are asked to redraw instead.

skeeperは手元のターミナルの画面を乗っ取りません。attach時にセッションの直近の出力を手元のターミナルへ流し直すので、いつも通りターミナルのスクロールで遡れます。vimのような全画面アプリが描いた内容は履歴に残さず、代わりにアプリに描き直してもらいます。

| variable | default | purpose | 用途 |
| --- | --- | --- | --- |
| `SKEEPER_SCROLLBACK_LINES` | `10000` | max lines kept per session (counted by newline) | 保持する行数(改行の数で数える) |
| `SKEEPER_SCROLLBACK_BYTES` | `67108864` (64 MiB) | upper bound in bytes, for output without newlines | 改行のない出力に備えたbyte数の上限 |
| `SKEEPER_ATTACH_BUFFER_LINES` | `10000` | output (in lines, about 100 bytes each) buffered per client; a client that falls further behind is disconnected and reconnects automatically | clientごとに溜めておける出力の量(1行100byte換算の行数)。これより遅れたclientはいったん切られ、自動で再接続する |

These are read when the session is created (`skeeper new`). Values other than a positive integer fall back to the default.

いずれもセッション作成時(`skeeper new`)に読み込まれます。正の整数以外を指定した場合は既定値になります。

## 📦 Installation / インストール

### Homebrew (macOS / Linux)

```sh
brew install dak-ia/skeeper/skeeper
```

Installs the `skeeper` binary along with the manpage (`man skeeper`) and bash/zsh/fish completions.

`skeeper`本体・manpage(`man skeeper`)・bash/zsh/fishのcompletionをまとめて配置します。

### From source / ソースから

```sh
git clone https://github.com/dak-ia/skeeper.git
cd skeeper
cargo install --locked --path .
```

Requires **Rust 1.96.1** (pinned via `rust-toolchain.toml`).

**Rust 1.96.1**が必要です(`rust-toolchain.toml`で固定しています)。

### 📘 Manpage

Homebrew installs the manpage automatically. When installing from source, place `docs/man/skeeper.1` manually:

Homebrew経由の場合はmanpageも同時にインストールされます。ソースからインストールした場合は`docs/man/skeeper.1`を手動で配置してください:

```sh
sudo mkdir -p /usr/local/share/man/man1
sudo cp docs/man/skeeper.1 /usr/local/share/man/man1/
# Then / それから: man skeeper
```

If `man skeeper` still says "no manual entry", check that `/usr/local/share/man` is in your `manpath` (run `manpath` to inspect). Homebrew on Apple Silicon typically uses `/opt/homebrew/share/man` instead.

`man skeeper`で「no manual entry」と出る場合は、`manpath`を実行して`/usr/local/share/man`が含まれているかを確認してください。Apple SiliconのHomebrew環境では`/opt/homebrew/share/man`が使われているのが一般的です。

For the full command reference, use `skeeper --help`, `skeeper <subcommand> --help`, or the manpage.

全subcommandの詳細な仕様は`skeeper --help`・`skeeper <subcommand> --help`・またはmanpageを参照してください。

### 🔤 Shell completions

Homebrew installs completions for bash/zsh/fish automatically. When installing from source, copy the file that matches your shell:

Homebrew経由の場合はbash/zsh/fishのcompletionも同時にインストールされます。ソースからインストールした場合は使うシェルに合わせて手動で配置してください:

```sh
# bash
sudo cp docs/completions/skeeper.bash /etc/bash_completion.d/

# zsh (put on your $fpath)
sudo cp docs/completions/_skeeper /usr/local/share/zsh/site-functions/

# fish
mkdir -p ~/.config/fish/completions
cp docs/completions/skeeper.fish ~/.config/fish/completions/
```

## 🏗 Architecture / アーキテクチャ

```mermaid
flowchart LR
    C1["client A<br/>skeeper attach"]
    C2["client B<br/>skeeper attach"]
    D["daemon<br/>server loop"]
    P[PTY]
    S[shell]
    M["&lt;uuid&gt;.json<br/>session meta"]

    C1 <-->|".sock / .ctl"| D
    C2 <-->|".sock / .ctl"| D
    D --> P --> S
    D -.- M
```

Runtime files live under `$XDG_RUNTIME_DIR/skeeper/` (or `$HOME/.skeeper/run/` when XDG is unset):

実行時ファイルは`$XDG_RUNTIME_DIR/skeeper/`配下(XDG未設定時は`$HOME/.skeeper/run/`)に置かれます:

| file | purpose | 用途 |
| --- | --- | --- |
| `<uuid>.json` | session metadata (name, cwd, shell, pid, attached-clients) | セッションメタ(名前・cwd・shell・pid・attach中のclient) |
| `<uuid>.sock` | PTY data — clients read stdout, write stdin | PTYの入出力 |
| `<uuid>.ctl` | control messages — detach, rename, session switch, current-client query | 制御(detach・rename・session切替・現clientのquery) |

## 🛠 Development / 開発

```sh
# Full test suite (workspace: skeeper + xtask) / workspace全体のtest
cargo test --workspace --all-targets --no-fail-fast

# Format and lint / フォーマットとlint
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings

# Regenerate skeeper.1 and shell completions after editing the CLI /
# CLI変更後のmanpage・completions再生成
cargo mangen
cargo comp
```
