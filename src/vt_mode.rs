/// scrollbackに対して行う操作。`ModeTracker::feed`が出力の順に返す
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOp {
    /// 通常画面への出力。scrollbackに追記する
    Append(Vec<u8>),
    /// `ESC[3J`(スクロールバック消去)。それまでの履歴を捨てる
    ClearHistory,
}

/// 代替画面への入り方。抜けるときは同じ番号で抜ける
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AltScreen {
    Mode1049,
    Mode1047,
    Mode47,
}

impl AltScreen {
    fn number(self) -> u16 {
        match self {
            Self::Mode1049 => 1049,
            Self::Mode1047 => 1047,
            Self::Mode47 => 47,
        }
    }
}

/// 追跡するDEC private modeと既定値(番号昇順)
const DEC_MODES: [(u16, bool); 22] = [
    (1, false),
    (5, false),
    (6, false),
    (7, true),
    (9, false),
    (12, false),
    (25, true),
    (45, false),
    (69, false),
    (1000, false),
    (1001, false),
    (1002, false),
    (1003, false),
    (1004, false),
    (1005, false),
    (1006, false),
    (1015, false),
    (1016, false),
    (2004, false),
    (2026, false),
    (2031, false),
    (2048, false),
];

/// 入力に関わるDEC private mode。onにしたプロセスが前面にいるときだけ復元する
const INPUT_DEC_MODES: [u16; 12] = [
    1, 9, 1000, 1001, 1002, 1003, 1004, 1005, 1006, 1015, 1016, 2004,
];
/// DECNKM。xtermではキーパッドのapplication mode(`ESC =`)と同じ状態を切り替える
const NUMERIC_KEYPAD_MODE: u32 = 66;

const ORIGIN_MODE: u16 = 6;
pub(crate) const FOCUS_REPORTING: u16 = 1004;
const SYNCHRONIZED_OUTPUT: u16 = 2026;
pub(crate) const COLOR_SCHEME_REPORTING: u16 = 2031;
pub(crate) const IN_BAND_RESIZE: u16 = 2048;

/// 途中で切れたCSI/ESCを保留する上限。超えたものは壊れたsequenceとしてそのまま流す
pub(crate) const MAX_PENDING: usize = 256;
/// kitty keyboardのstackを積みすぎる入力への上限(kitty自身も古いものから捨てる)
const MAX_KITTY_STACK: usize = 16;
/// RISを履歴に残すときの置き換え。RISそのものは手元の端末全体を初期化してしまう
const RIS_REPLACEMENT: &[u8] = b"\x1b[0m\x1b(B\x0f\x1b[r\x1b[?6l\x1b[H\x1b7\x1b[2J";
const ALWAYS_RESET: &[u8] = b"\x1b[0m\x1b(B\x0f";

pub(crate) const ESC: u8 = 0x1b;
pub(crate) const BEL: u8 = 0x07;
pub(crate) const CAN: u8 = 0x18;
pub(crate) const SUB: u8 = 0x1a;
/// UTF-8で書いたC1(U+0080〜U+009F)の1byte目
pub(crate) const C1_LEAD: u8 = 0xc2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// 長すぎて追跡を打ち切ったsequenceの後。端末側ではまだ続いているかもしれない
    Overflowed,
    Escape,
    Csi,
    /// OSC/DCS/SOS/PM/APCの中身。`osc`のときだけBELでも終わる
    Str {
        osc: bool,
    },
    /// 文字列中のESC。次が`\`ならST、それ以外なら文字列を打ち切って新しいESCとして扱う
    StrEsc {
        osc: bool,
    },
    /// UTF-8で書いたC1かもしれない`0xc2`の後
    C1Lead,
    /// 文字列中の`0xc2`の後。C1なら文字列を終える
    StrC1Lead {
        osc: bool,
    },
}

/// 各モードは「一度でも変更されたか」を`Option`で持つ。Noneは端末の既定のまま
#[derive(Debug, Default)]
struct Modes {
    alt: Option<AltScreen>,
    dec: [Option<bool>; DEC_MODES.len()],
    insert: Option<bool>,
    cursor_style: Option<u16>,
    keypad: Option<bool>,
    modify_other_keys: Option<u16>,
    region: Option<Vec<u8>>,
    region_touched: bool,
    kitty_main: Vec<u32>,
    kitty_alt: Vec<u32>,
    kitty_touched: bool,
    saved_origin: SavedOrigin,
}

/// DECSC(1049で入るときも含む)で保存したDECOM。xtermは通常画面と代替画面で別々に持つ
#[derive(Debug, Default, Clone, Copy)]
struct SavedOrigin {
    main: bool,
    alt: bool,
}

/// 履歴を再生した端末でのDECOMと、そのDECSCの保存値。実際の値とずれたら履歴へ書き足す
#[derive(Debug, Default, Clone, Copy)]
struct HistoryOrigin {
    current: bool,
    saved: bool,
}

/// PTY出力を読んで端末モードを追跡し、scrollbackに貯める分を切り出す
#[derive(Debug)]
pub struct ModeTracker {
    modes: Modes,
    state: State,
    pending: Vec<u8>,
    /// 直前がカーソルの左上移動(間のSGRは許す)。続く`ESC[J`を画面消去とみなすため
    at_home: bool,
    screen_cleared: bool,
    size_queries: Vec<SizeQuery>,
    discarding: bool,
    history_origin: HistoryOrigin,
    /// 処理中のCSIで代替画面に入ったときの、入る直前のDECOM
    origin_at_switch: Option<bool>,
    /// 今PTYの前面にいるプロセスグループ。分からなければNone
    foreground: Option<i32>,
    owners: InputOwners,
}

/// 入力のモードをonにしたときに前面にいたプロセスグループ。落ちたアプリが残したモードを見分けるのに使う
#[derive(Debug, Default)]
struct InputOwners {
    dec: [Option<i32>; DEC_MODES.len()],
    keypad: Option<i32>,
    modify_other_keys: Option<i32>,
    /// kittyのstackの要素ごとの所有者。stackと同じ長さ
    kitty_main: Vec<Option<i32>>,
    kitty_alt: Vec<Option<i32>>,
}

/// 文字数で画面の大きさを聞く問い合わせ。端末ごとに大きさが違うのでPTYのサイズで答える
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeQuery {
    /// `CSI 18 t`。応答は`CSI 8 ; rows ; cols t`
    TextArea,
    /// `CSI 19 t`。応答は`CSI 9 ; rows ; cols t`
    Screen,
}

impl Default for ModeTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            modes: Modes::default(),
            state: State::Ground,
            pending: Vec::new(),
            at_home: false,
            screen_cleared: false,
            size_queries: Vec::new(),
            discarding: false,
            history_origin: HistoryOrigin::default(),
            origin_at_switch: None,
            foreground: None,
            owners: InputOwners::default(),
        }
    }

    /// 今PTYの前面にいるプロセスグループ。この後で読む出力がonにした入力のモードは、このプロセスのものとする
    pub fn set_foreground(&mut self, pgrp: Option<i32>) {
        self.foreground = pgrp;
    }

    /// onにしたプロセスが今も前面にいるか。どちらかが分からなければいるものとする
    fn owner_in_front(&self, owner: Option<i32>) -> bool {
        match (owner, self.foreground) {
            (Some(owner), Some(now)) => owner == now,
            _ => true,
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<HistoryOp> {
        let mut out = Vec::new();
        for &b in chunk {
            self.step(b, &mut out);
        }
        out
    }

    /// `feed`と同じくモードを更新するが、履歴に貯める分は作らない
    pub fn track(&mut self, chunk: &[u8]) {
        self.discarding = true;
        let mut sink = Vec::new();
        for &b in chunk {
            self.step(b, &mut sink);
        }
        self.discarding = false;
    }

    /// 途中で切れていて、まだ`feed`の戻り値に出していないbytes
    #[must_use]
    pub fn pending(&self) -> &[u8] {
        &self.pending
    }

    #[must_use]
    fn in_string(&self) -> bool {
        matches!(self.state, State::Str { .. } | State::StrEsc { .. })
    }

    /// ここまでの出力がescape sequenceの途中で終わっているかもしれないか
    #[must_use]
    pub fn in_sequence(&self) -> bool {
        !matches!(self.state, State::Ground)
    }

    pub fn take_size_queries(&mut self) -> Vec<SizeQuery> {
        std::mem::take(&mut self.size_queries)
    }

    /// 前回呼んでから画面全体の消去があったか
    pub fn take_screen_cleared(&mut self) -> bool {
        std::mem::take(&mut self.screen_cleared)
    }

    #[must_use]
    pub fn focus_reporting(&self) -> bool {
        DEC_MODES
            .iter()
            .position(|(n, _)| *n == FOCUS_REPORTING)
            .is_some_and(|i| self.modes.dec[i].unwrap_or(false))
    }

    #[must_use]
    pub fn alt_screen(&self) -> Option<AltScreen> {
        self.modes.alt
    }

    /// attach時、履歴の再生の後に送って今のモードを再現する
    #[must_use]
    pub fn restore_sequence(&self) -> Vec<u8> {
        let m = &self.modes;
        let mut s = Vec::new();
        if m.region_touched {
            match &m.region {
                Some(r) => {
                    s.extend_from_slice(b"\x1b7\x1b[");
                    s.extend_from_slice(r);
                    s.extend_from_slice(b"r\x1b8");
                }
                None => s.extend_from_slice(b"\x1b7\x1b[r\x1b8"),
            }
        }
        // 前面のプロセスが積んだ要素より上は、終わったプロセスの残りなので積み直さない
        let kitty = |stack: &[u32], owners: &[Option<i32>]| -> Option<usize> {
            if !m.kitty_touched {
                return None;
            }
            let len = owners
                .iter()
                .rposition(|o| self.owner_in_front(*o))
                .map_or(0, |i| i + 1);
            (len > 0 || stack.is_empty()).then_some(len)
        };
        if let Some(len) = kitty(&m.kitty_main, &self.owners.kitty_main) {
            push_kitty_rebuild(&mut s, &m.kitty_main[..len]);
        }
        if m.alt.is_some() {
            s.extend_from_slice(b"\x1b[?1049h");
        }
        for (i, (n, _)) in DEC_MODES.iter().enumerate() {
            if let Some(on) = m.dec[i]
                && restorable(*n, on, m.alt.is_some())
                && !(on && INPUT_DEC_MODES.contains(n) && !self.owner_in_front(self.owners.dec[i]))
            {
                push_dec(&mut s, *n, on);
            }
        }
        if let Some(on) = m.insert {
            s.extend_from_slice(if on { b"\x1b[4h" } else { b"\x1b[4l" });
        }
        if let Some(style) = m.cursor_style {
            s.extend_from_slice(format!("\x1b[{style} q").as_bytes());
        }
        if let Some(on) = m.keypad
            && (!on || self.owner_in_front(self.owners.keypad))
        {
            s.extend_from_slice(if on { b"\x1b=" } else { b"\x1b>" });
        }
        if let Some(level) = m.modify_other_keys
            && (level == 0 || self.owner_in_front(self.owners.modify_other_keys))
        {
            s.extend_from_slice(format!("\x1b[>4;{level}m").as_bytes());
        }
        if m.alt.is_some()
            && let Some(len) = kitty(&m.kitty_alt, &self.owners.kitty_alt)
        {
            push_kitty_rebuild(&mut s, &m.kitty_alt[..len]);
        }
        s
    }

    /// detach時に手元の端末へ出して、セッションが変えたモードを既定値へ戻す
    #[must_use]
    pub fn reset_sequence(&self) -> Vec<u8> {
        let m = &self.modes;
        let mut s = Vec::new();
        if self.in_string() {
            s.push(CAN);
        }
        if m.alt.is_some() && !m.kitty_alt.is_empty() {
            s.extend_from_slice(format!("\x1b[<{}u", m.kitty_alt.len()).as_bytes());
        }
        for (i, (n, default)) in DEC_MODES.iter().enumerate() {
            if *n != ORIGIN_MODE && m.dec[i].is_some_and(|on| on != *default) {
                push_dec(&mut s, *n, *default);
            }
        }
        if m.insert == Some(true) {
            s.extend_from_slice(b"\x1b[4l");
        }
        if m.cursor_style.is_some_and(|n| n != 0) {
            s.extend_from_slice(b"\x1b[0 q");
        }
        if m.keypad == Some(true) {
            s.extend_from_slice(b"\x1b>");
        }
        if m.modify_other_keys.is_some_and(|n| n != 0) {
            s.extend_from_slice(b"\x1b[>4;0m");
        }
        if let Some(kind) = m.alt {
            s.extend_from_slice(format!("\x1b[?{}l", kind.number()).as_bytes());
        }
        // 1049は抜けるときのDECRCで入る前のDECOMに戻るので、抜けた後の値で判断する
        let origin_after_leaving = if m.alt == Some(AltScreen::Mode1049) {
            m.saved_origin.main
        } else {
            self.origin()
        };
        if origin_after_leaving {
            s.extend_from_slice(b"\x1b[?6l");
        }
        if m.region.is_some() {
            s.extend_from_slice(b"\x1b7\x1b[r\x1b8");
        }
        if !m.kitty_main.is_empty() {
            s.extend_from_slice(format!("\x1b[<{}u", m.kitty_main.len()).as_bytes());
        }
        s.extend_from_slice(ALWAYS_RESET);
        s
    }

    fn step(&mut self, b: u8, out: &mut Vec<HistoryOp>) {
        match self.state {
            State::Ground | State::Overflowed => match b {
                ESC => {
                    self.pending.push(b);
                    self.state = State::Escape;
                }
                C1_LEAD => {
                    self.pending.push(b);
                    self.state = State::C1Lead;
                }
                _ => {
                    self.at_home = false;
                    self.emit(out, &[b]);
                }
            },
            State::C1Lead => self.step_c1(b, out),
            State::StrC1Lead { osc } => match b {
                0x9c => {
                    self.pending.push(b);
                    self.flush_pending(out);
                    self.state = State::Ground;
                }
                0x80..=0x9f => {
                    self.state = State::C1Lead;
                    self.step_c1(b, out);
                }
                _ => {
                    self.flush_pending(out);
                    self.state = State::Str { osc };
                    self.step(b, out);
                }
            },
            State::Escape => self.step_escape(b, out),
            State::Csi => self.step_csi(b, out),
            State::Str { osc } => match b {
                ESC => {
                    self.pending.push(b);
                    self.state = State::StrEsc { osc };
                }
                C1_LEAD => {
                    self.pending.push(b);
                    self.state = State::StrC1Lead { osc };
                }
                BEL if osc => {
                    self.emit(out, &[b]);
                    self.state = State::Ground;
                }
                CAN | SUB => {
                    self.emit(out, &[b]);
                    self.state = State::Ground;
                }
                _ => self.emit(out, &[b]),
            },
            State::StrEsc { .. } => {
                if b == b'\\' {
                    self.pending.push(b);
                    self.flush_pending(out);
                    self.state = State::Ground;
                } else {
                    self.state = State::Escape;
                    self.step_escape(b, out);
                }
            }
        }
    }

    /// `0xc2`の後。端末はUTF-8で書いたC1を7bitの`ESC`+文字と同じに扱う
    fn step_c1(&mut self, b: u8, out: &mut Vec<HistoryOp>) {
        match b {
            0x9b => {
                self.pending.push(b);
                self.state = State::Csi;
            }
            0x90 | 0x98 | 0x9d | 0x9e | 0x9f => {
                self.pending.push(b);
                self.flush_pending(out);
                self.state = State::Str { osc: b == 0x9d };
            }
            0x80..=0x9f => {
                self.pending.push(b);
                self.flush_pending(out);
                self.state = State::Ground;
            }
            _ => {
                self.flush_pending(out);
                self.state = State::Ground;
                self.step(b, out);
            }
        }
    }

    fn step_escape(&mut self, b: u8, out: &mut Vec<HistoryOp>) {
        let only_esc = self.pending.len() == 1;
        match b {
            CAN | SUB => {
                self.pending.push(b);
                self.abort(out);
            }
            ESC => {
                self.flush_pending(out);
                self.pending.push(b);
            }
            0x00..=0x2f => self.pending.push(b),
            b'[' if only_esc => {
                self.pending.push(b);
                self.state = State::Csi;
            }
            b']' | b'P' | b'X' | b'^' | b'_' if only_esc => {
                self.pending.push(b);
                self.flush_pending(out);
                self.state = State::Str { osc: b == b']' };
            }
            0x30..=0x7e => {
                self.pending.push(b);
                self.dispatch_esc(out);
                self.state = State::Ground;
            }
            _ => {
                self.pending.push(b);
                self.abort(out);
            }
        }
        if self.pending.len() > MAX_PENDING {
            self.abort(out);
            self.state = State::Overflowed;
        }
    }

    fn step_csi(&mut self, b: u8, out: &mut Vec<HistoryOp>) {
        match b {
            CAN | SUB => {
                self.pending.push(b);
                self.abort(out);
            }
            ESC => {
                self.flush_pending(out);
                self.pending.push(b);
                self.state = State::Escape;
            }
            0x00..=0x3f => self.pending.push(b),
            0x40..=0x7e => {
                self.pending.push(b);
                self.dispatch_csi(out);
                self.state = State::Ground;
            }
            _ => {
                self.pending.push(b);
                self.abort(out);
            }
        }
        if self.pending.len() > MAX_PENDING {
            self.abort(out);
            self.state = State::Overflowed;
        }
    }

    fn emit(&self, out: &mut Vec<HistoryOp>, bytes: &[u8]) {
        if self.modes.alt.is_none() {
            self.push_history(out, bytes);
        }
    }

    fn push_history(&self, out: &mut Vec<HistoryOp>, bytes: &[u8]) {
        if self.discarding || bytes.is_empty() {
            return;
        }
        if let Some(HistoryOp::Append(last)) = out.last_mut() {
            last.extend_from_slice(bytes);
        } else {
            out.push(HistoryOp::Append(bytes.to_vec()));
        }
    }

    fn flush_pending(&mut self, out: &mut Vec<HistoryOp>) {
        let pending = std::mem::take(&mut self.pending);
        self.at_home = false;
        self.emit(out, &pending);
    }

    fn abort(&mut self, out: &mut Vec<HistoryOp>) {
        self.flush_pending(out);
        self.state = State::Ground;
    }

    fn dispatch_esc(&mut self, out: &mut Vec<HistoryOp>) {
        let has_intermediates = self.pending.len() > 2;
        let final_byte = self.pending[self.pending.len() - 1];
        if !has_intermediates {
            match final_byte {
                b'c' => {
                    self.pending.clear();
                    self.reset_all();
                    self.at_home = false;
                    self.screen_cleared = true;
                    self.emit(out, RIS_REPLACEMENT);
                    return;
                }
                b'=' => self.set_keypad(true),
                b'>' => self.set_keypad(false),
                b'7' => self.save_origin(),
                b'8' => self.restore_origin(),
                _ => {}
            }
        }
        let in_main = self.modes.alt.is_none();
        self.flush_pending(out);
        if in_main && !has_intermediates {
            match final_byte {
                b'7' => self.history_origin.saved = self.history_origin.current,
                b'8' => self.history_origin.current = self.history_origin.saved,
                _ => {}
            }
        }
        self.sync_history_origin(out);
    }

    #[allow(clippy::too_many_lines)]
    fn dispatch_csi(&mut self, out: &mut Vec<HistoryOp>) {
        let final_byte = self.pending[self.pending.len() - 1];
        // CSIの途中のC0は端末がその場で実行するもので、パラメータには含まれない
        let body: Vec<u8> = self.pending[2..self.pending.len() - 1]
            .iter()
            .copied()
            .filter(|b| *b >= 0x20)
            .collect();
        let (prefix, rest) = match body.first() {
            Some(&p @ (b'<' | b'=' | b'>' | b'?')) => (Some(p), &body[1..]),
            _ => (None, &body[..]),
        };
        let split = rest
            .iter()
            .position(|b| (0x20..=0x2f).contains(b))
            .unwrap_or(rest.len());
        let (param_bytes, intermediates) = rest.split_at(split);
        let params = parse_params(param_bytes);
        let first = params.first().copied().flatten();

        let was_alt = self.modes.alt.is_some();
        let mut clear_history = false;
        let mut at_home = false;
        let mut history_bytes = None;
        match (prefix, intermediates, final_byte) {
            (Some(b'?'), [], b'h' | b'l') => {
                let on = final_byte == b'h';
                for n in params.iter().flatten() {
                    self.set_dec(*n, on);
                }
                if params
                    .iter()
                    .flatten()
                    .any(|n| omitted_from_history(*n, on))
                {
                    history_bytes = Some(dec_modes_without(param_bytes, final_byte, |n| {
                        omitted_from_history(n, on)
                    }));
                }
            }
            // XTRESTORE。保存時の値は追跡していないので、onに戻りうるものとして扱う
            (Some(b'?'), [], b'r') => {
                if params
                    .iter()
                    .flatten()
                    .any(|n| omitted_from_history(*n, true))
                {
                    history_bytes = Some(dec_modes_without(param_bytes, final_byte, |n| {
                        omitted_from_history(n, true)
                    }));
                }
            }
            (None, [], b'h' | b'l') => {
                if params.contains(&Some(4)) {
                    self.modes.insert = Some(final_byte == b'h');
                }
            }
            (None, [], b'r') => {
                self.modes.region = (!param_bytes.is_empty()).then(|| param_bytes.to_vec());
                self.modes.region_touched = true;
            }
            (None, [], b'J') => match first {
                Some(3) => clear_history = true,
                Some(2) => self.screen_cleared = true,
                None | Some(0) if self.at_home => self.screen_cleared = true,
                _ => {}
            },
            (Some(b'?'), [], b'J') => match first {
                Some(3) => clear_history = true,
                Some(2) => self.screen_cleared = true,
                _ => {}
            },
            (None, [], b'H' | b'f') => {
                at_home = params.len() <= 2 && params.iter().all(|p| p.unwrap_or(1) <= 1);
            }
            // client側の追跡(discarding)では誰も取り出さないので積まない
            (None, [], b't') if !self.discarding => match first {
                Some(18) => self.size_queries.push(SizeQuery::TextArea),
                Some(19) => self.size_queries.push(SizeQuery::Screen),
                _ => {}
            },
            (None, [], b'm') => at_home = self.at_home,
            (Some(b'>'), [], b'm') => {
                if params.is_empty() {
                    self.modes.modify_other_keys = Some(0);
                } else if first == Some(4) {
                    let level = params.get(1).copied().flatten().unwrap_or(0);
                    self.modes.modify_other_keys = Some(u16::try_from(level).unwrap_or(0));
                    self.owners.modify_other_keys = self.foreground;
                }
            }
            (Some(b'>'), [], b'n') if first == Some(4) => {
                self.modes.modify_other_keys = Some(0);
            }
            (Some(b'>'), [], b'u') => self.kitty_push(first.unwrap_or(0)),
            (Some(b'<'), [], b'u') => self.kitty_pop(first.unwrap_or(1)),
            (Some(b'='), [], b'u') => {
                let mode = params.get(1).copied().flatten().unwrap_or(1);
                self.kitty_set(first.unwrap_or(0), mode);
            }
            (None, [b' '], b'q') => {
                self.modes.cursor_style = Some(u16::try_from(first.unwrap_or(0)).unwrap_or(0));
            }
            (None, [b'!'], b'p') => self.soft_reset(),
            _ => {}
        }
        let switched_origin = self.origin_at_switch.take();

        if clear_history {
            self.pending.clear();
            self.at_home = false;
            if !was_alt {
                out.push(HistoryOp::ClearHistory);
            }
            return;
        }
        if was_alt == self.modes.alt.is_some() {
            if let Some(bytes) = history_bytes {
                self.pending.clear();
                self.emit(out, &bytes);
            } else {
                self.flush_pending(out);
            }
            if !was_alt {
                self.apply_to_history_origin(prefix, intermediates, final_byte, &params);
            }
        } else {
            // 画面の切替自体は履歴に残さない
            self.pending.clear();
            // 入る直前のDECOMは、後からattachした端末がrestoreの1049hで保存する値になる
            if let Some(on) = switched_origin
                && !was_alt
                && self.history_origin.current != on
            {
                self.history_origin.current = on;
                self.push_history(out, if on { b"\x1b[?6h" } else { b"\x1b[?6l" });
            }
        }
        self.sync_history_origin(out);
        self.at_home = at_home;
    }

    /// 履歴に入ったCSIが、再生した端末のDECOMをどう変えるか
    fn apply_to_history_origin(
        &mut self,
        prefix: Option<u8>,
        intermediates: &[u8],
        final_byte: u8,
        params: &[Option<u32>],
    ) {
        match (prefix, intermediates, final_byte) {
            (Some(b'?'), [], b'h' | b'l') => {
                let on = final_byte == b'h';
                for n in params.iter().flatten() {
                    match *n {
                        6 => self.history_origin.current = on,
                        // 通常画面での1049lはDECRCだけが起きる
                        1049 if !on => self.history_origin.current = self.history_origin.saved,
                        _ => {}
                    }
                }
            }
            (None, [b'!'], b'p') => self.history_origin = HistoryOrigin::default(),
            _ => {}
        }
    }

    /// 通常画面にいるとき、再生した端末のDECOMが実際と違っていれば履歴へ書き足して揃える
    fn sync_history_origin(&mut self, out: &mut Vec<HistoryOp>) {
        if self.modes.alt.is_some() || self.history_origin.current == self.origin() {
            return;
        }
        self.history_origin.current = self.origin();
        self.emit(
            out,
            if self.history_origin.current {
                b"\x1b[?6h"
            } else {
                b"\x1b[?6l"
            },
        );
    }

    fn origin(&self) -> bool {
        self.modes.dec[origin_index()].unwrap_or(false)
    }

    fn set_origin(&mut self, on: bool) {
        let d = &mut self.modes.dec[origin_index()];
        if d.is_some() || on {
            *d = Some(on);
        }
    }

    /// DECSC
    fn save_origin(&mut self) {
        let on = self.origin();
        if self.modes.alt.is_some() {
            self.modes.saved_origin.alt = on;
        } else {
            self.modes.saved_origin.main = on;
        }
    }

    /// DECRC
    fn restore_origin(&mut self) {
        let on = if self.modes.alt.is_some() {
            self.modes.saved_origin.alt
        } else {
            self.modes.saved_origin.main
        };
        self.set_origin(on);
    }

    fn set_dec(&mut self, n: u32, on: bool) {
        let kind = match n {
            1049 => Some(AltScreen::Mode1049),
            1047 => Some(AltScreen::Mode1047),
            47 => Some(AltScreen::Mode47),
            _ => None,
        };
        if let Some(kind) = kind {
            // xtermの1049は切り替える前に今の画面でDECSCし、通常画面に戻った後でDECRCする
            let is_1049 = kind == AltScreen::Mode1049;
            if on && is_1049 {
                self.save_origin();
            }
            if on == self.modes.alt.is_none() {
                if on {
                    self.origin_at_switch = Some(self.origin());
                }
                self.modes.alt = on.then_some(kind);
                self.modes.kitty_alt.clear();
                self.owners.kitty_alt.clear();
            }
            if !on && is_1049 {
                self.restore_origin();
            }
            return;
        }
        if n == NUMERIC_KEYPAD_MODE {
            self.set_keypad(on);
            return;
        }
        if let Some(i) = DEC_MODES.iter().position(|(m, _)| u32::from(*m) == n) {
            self.modes.dec[i] = Some(on);
            if on {
                self.owners.dec[i] = self.foreground;
            }
        }
    }

    fn set_keypad(&mut self, on: bool) {
        self.modes.keypad = Some(on);
        if on {
            self.owners.keypad = self.foreground;
        }
    }

    /// 今の画面のstackと、要素ごとの所有者
    fn kitty_stack(&mut self) -> (&mut Vec<u32>, &mut Vec<Option<i32>>) {
        self.modes.kitty_touched = true;
        if self.modes.alt.is_some() {
            (&mut self.modes.kitty_alt, &mut self.owners.kitty_alt)
        } else {
            (&mut self.modes.kitty_main, &mut self.owners.kitty_main)
        }
    }

    fn kitty_push(&mut self, flags: u32) {
        let foreground = self.foreground;
        let (stack, owners) = self.kitty_stack();
        stack.push(flags);
        owners.push(foreground);
        if stack.len() > MAX_KITTY_STACK {
            stack.remove(0);
            owners.remove(0);
        }
    }

    fn kitty_pop(&mut self, count: u32) {
        let (stack, owners) = self.kitty_stack();
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        let len = stack.len().saturating_sub(count);
        stack.truncate(len);
        owners.truncate(len);
    }

    fn kitty_set(&mut self, flags: u32, mode: u32) {
        let foreground = self.foreground;
        let (stack, owners) = self.kitty_stack();
        if stack.is_empty() {
            stack.push(0);
            owners.push(foreground);
        }
        *owners.last_mut().expect("pushed above") = foreground;
        let top = stack.last_mut().expect("pushed above");
        match mode {
            2 => *top |= flags,
            3 => *top &= !flags,
            _ => *top = flags,
        }
    }

    /// DECSTR
    fn soft_reset(&mut self) {
        let m = &mut self.modes;
        for (i, (n, default)) in DEC_MODES.iter().enumerate() {
            if matches!(n, 1 | 6 | 25) {
                m.dec[i] = m.dec[i].map(|_| *default);
            }
        }
        m.insert = m.insert.map(|_| false);
        m.keypad = m.keypad.map(|_| false);
        m.region = None;
        // xtermはDECSTRの最後にDECSCもする
        self.save_origin();
    }

    /// RIS。変更済みだったものは、既定値に変更されたものとして持つ
    fn reset_all(&mut self) {
        let m = &mut self.modes;
        for (i, (_, default)) in DEC_MODES.iter().enumerate() {
            if m.dec[i].is_some() {
                m.dec[i] = Some(*default);
            }
        }
        m.insert = m.insert.map(|_| false);
        m.cursor_style = m.cursor_style.map(|_| 0);
        m.keypad = m.keypad.map(|_| false);
        m.modify_other_keys = m.modify_other_keys.map(|_| 0);
        m.region = None;
        m.alt = None;
        m.saved_origin = SavedOrigin::default();
        m.kitty_main.clear();
        m.kitty_alt.clear();
        self.owners.kitty_main.clear();
        self.owners.kitty_alt.clear();
        self.history_origin = HistoryOrigin::default();
        self.state = State::Ground;
    }
}

#[cfg(test)]
impl ModeTracker {
    fn dec_mode(&self, mode: u16) -> bool {
        DEC_MODES
            .iter()
            .position(|(n, _)| *n == mode)
            .is_some_and(|i| self.modes.dec[i].unwrap_or(DEC_MODES[i].1))
    }

    fn keypad_application(&self) -> bool {
        self.modes.keypad.unwrap_or(false)
    }

    fn scroll_region(&self) -> Option<&[u8]> {
        self.modes.region.as_deref()
    }

    fn kitty_main(&self) -> &[u32] {
        &self.modes.kitty_main
    }

    fn kitty_alt(&self) -> &[u32] {
        &self.modes.kitty_alt
    }

    fn modify_other_keys(&self) -> u16 {
        self.modes.modify_other_keys.unwrap_or(0)
    }

    fn insert_mode(&self) -> bool {
        self.modes.insert.unwrap_or(false)
    }

    fn cursor_style(&self) -> u16 {
        self.modes.cursor_style.unwrap_or(0)
    }
}

fn origin_index() -> usize {
    DEC_MODES
        .iter()
        .position(|(n, _)| *n == ORIGIN_MODE)
        .expect("DEC_MODES contains ORIGIN_MODE")
}

/// attach時に、変更済みのDEC private modeを今の値で送り直すか
fn restorable(mode: u16, on: bool, in_alt: bool) -> bool {
    match mode {
        // 通常画面のoffは履歴の?6lで戻るので、カーソルが左上へ移る?6lを重ねて出さない
        ORIGIN_MODE => on || in_alt,
        // 後から接続した端末で有効にすると害になるもの
        IN_BAND_RESIZE | COLOR_SCHEME_REPORTING | SYNCHRONIZED_OUTPUT => false,
        _ => true,
    }
}

/// 再生中に切り替わると、端末がすぐに報告を返してセッションの入力に混ざるもの
fn omitted_from_history(mode: u32, on: bool) -> bool {
    mode == u32::from(FOCUS_REPORTING)
        || (on && (mode == u32::from(IN_BAND_RESIZE) || mode == u32::from(COLOR_SCHEME_REPORTING)))
}

/// `ESC[?<modes><final_byte>`から`omit`に当たるモードを外したもの。他に何も残らなければ空
pub(crate) fn dec_modes_without(
    param_bytes: &[u8],
    final_byte: u8,
    omit: impl Fn(u32) -> bool,
) -> Vec<u8> {
    let kept: Vec<&[u8]> = param_bytes
        .split(|b| *b == b';')
        .filter(|p| {
            parse_params(p)
                .first()
                .copied()
                .flatten()
                .is_none_or(|n| !omit(n))
        })
        .collect();
    if kept.is_empty() {
        return Vec::new();
    }
    let mut s = b"\x1b[?".to_vec();
    s.extend(kept.join(&b';'));
    s.push(final_byte);
    s
}

fn push_dec(s: &mut Vec<u8>, mode: u16, on: bool) {
    s.extend_from_slice(format!("\x1b[?{mode}{}", if on { 'h' } else { 'l' }).as_bytes());
}

fn push_kitty_rebuild(s: &mut Vec<u8>, stack: &[u32]) {
    s.extend_from_slice(b"\x1b[<99u");
    for flags in stack {
        s.extend_from_slice(format!("\x1b[>{flags}u").as_bytes());
    }
}

/// `;`区切りのパラメータ。空は省略(None)、`:`のサブパラメータは無視する
pub(crate) fn parse_params(bytes: &[u8]) -> Vec<Option<u32>> {
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes
        .split(|b| *b == b';')
        .map(|p| {
            let main = p.split(|b| *b == b':').next().unwrap_or_default();
            std::str::from_utf8(main).ok()?.parse().ok()
        })
        .collect()
}

#[cfg(test)]
#[path = "vt_mode_tests.rs"]
mod tests;
