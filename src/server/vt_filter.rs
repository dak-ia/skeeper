use crate::vt_mode::{
    BEL, CAN, ESC, FOCUS_REPORTING, IN_BAND_RESIZE, MAX_PENDING, SUB, dec_modes_without,
    parse_params,
};

pub(crate) const ST: &[u8] = b"\x1b\\";
pub(super) use crate::vt_mode::C1_LEAD;
pub(super) const PASSTHROUGH_OPENER: &[u8] = b"\x1bPtmux;";

/// 表示に要るDEC private mode
const DISPLAY_MODES: [u32; 11] = [5, 6, 7, 12, 25, 45, 47, 69, 1047, 1048, 1049];
/// 入力に関わるDEC private mode。onにしても、その端末を操作するまで端末は何も送らない
const INPUT_MODES: [u32; 17] = [
    1, 9, 66, 67, 1000, 1001, 1002, 1003, 1005, 1006, 1007, 1015, 1016, 1034, 1036, 1039, 2004,
];
/// offにするだけなら害のないもの
const OFF_ONLY_MODES: [u32; 4] = [1004, 2026, 2031, 2048];
const SYNCHRONIZED_OUTPUT: u32 = 2026;

/// 許可リストで通す範囲
#[derive(Debug, Clone, Copy)]
pub enum Allow {
    /// attach時の全体の再生。画面の表示に要るものだけ
    Display,
    /// 問い合わせを受け取らないclientへのlive配信と再接続の続き。表示に加えて入力のモード
    DisplayAndInput {
        /// フォーカス通知のonは、今onのときだけ通す
        focus_on: bool,
    },
}

impl Allow {
    fn input(self) -> bool {
        matches!(self, Self::DisplayAndInput { .. })
    }

    fn dec_on(self, mode: u32) -> bool {
        DISPLAY_MODES.contains(&mode)
            || match self {
                Self::Display => false,
                Self::DisplayAndInput { focus_on } => {
                    INPUT_MODES.contains(&mode)
                        || mode == SYNCHRONIZED_OUTPUT
                        || (mode == u32::from(FOCUS_REPORTING) && focus_on)
                }
            }
    }
}

fn dec_off(mode: u32) -> bool {
    DISPLAY_MODES.contains(&mode) || INPUT_MODES.contains(&mode) || OFF_ONLY_MODES.contains(&mode)
}

/// 描画に要るC0(BS・HT・LF・VT・FF・CR・SO・SI)
fn is_kept_c0(b: u8) -> bool {
    (0x08..=0x0f).contains(&b)
}

pub(super) fn is_c1_second(b: u8) -> bool {
    (0x80..=0x9f).contains(&b)
}

/// `input[esc]`のESCに続く、sequenceの種類を決めるbyteの位置
fn kind_index(input: &[u8], esc: usize) -> usize {
    let mut k = esc + 1;
    while input
        .get(k)
        .is_some_and(|c| matches!(*c, 0x00..=0x1f | 0x7f) && !matches!(*c, ESC | CAN | SUB))
    {
        k += 1;
    }
    k
}

/// `input[start..]`が`ESC Ptmux;`で始まるか。`open_sequence_tail`の判定とそろえ、間にC0を挟んだ形は含めない
fn is_passthrough(input: &[u8], start: usize) -> bool {
    input[start..].starts_with(PASSTHROUGH_OPENER)
}

/// `chunk`に`keep_allowed`で変わりうるbytesがあるか。直前のchunkから続くsequenceは呼び出し側で見る
#[must_use]
pub fn may_change(chunk: &[u8]) -> bool {
    chunk.iter().enumerate().any(|(i, &b)| match b {
        0x00..=0x1f => !is_kept_c0(b),
        0x7f => true,
        C1_LEAD => chunk.get(i + 1).is_none_or(|n| is_c1_second(*n)),
        _ => false,
    })
}

/// 表示に要ると分かっているもの(`allow`次第で入力のモードも)だけを残す。末尾の途中のsequenceはpassthrough以外そのまま残す
#[must_use]
pub fn keep_allowed(input: &[u8], allow: Allow) -> Vec<u8> {
    let mut out = Stripped::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        // ESCの直後のC0は端末がescapeの途中で実行し、DELは無視するので、その後ろのbyteで種類が決まる
        let mut start = i;
        let mut gap = Vec::new();
        let kind = match b {
            ESC => {
                let k = kind_index(input, i);
                gap.extend(input[i + 1..k].iter().copied().filter(|c| is_kept_c0(*c)));
                start = k - 1;
                input.get(k).copied()
            }
            C1_LEAD if input.get(i + 1).is_some_and(|n| is_c1_second(*n)) => {
                Some(input[i + 1] - 0x40)
            }
            C1_LEAD if i + 1 == input.len() => None,
            0x00..=0x1f | 0x7f => {
                if is_kept_c0(b) {
                    out.push(b);
                }
                i += 1;
                continue;
            }
            _ => {
                out.push(b);
                i += 1;
                continue;
            }
        };
        let seq = match kind {
            None => Seq::Unfinished,
            Some(ESC) => Seq::done(start + 1, None),
            Some(CAN | SUB) => Seq::done(start + 2, None),
            Some(b'[') => csi(input, start, allow),
            Some(kind @ (b']' | b'P' | b'_' | b'^' | b'X' | b'k')) => {
                string(input, start, kind, allow)
            }
            Some(kind) => esc(input, start, kind, b == C1_LEAD, allow),
        };
        match seq {
            // 中に完結した問い合わせがありうるので、終わるまで送らない
            Seq::Unfinished if is_passthrough(input, start) => {
                out.close_cut_off_sequence();
                break;
            }
            // 途中のC0は端末がその場で実行するので、sequenceが終わって残すと決まるまで送らない
            Seq::Unfinished => {
                out.push(b);
                for &c in &input[i + 1..] {
                    if !matches!(c, 0x00..=0x1f | 0x7f) {
                        out.push(c);
                    }
                }
                break;
            }
            Seq::Done {
                end,
                mut controls,
                kept,
            } => {
                gap.append(&mut controls);
                let controls = gap;
                if kept.is_none() || !controls.is_empty() {
                    out.close_cut_off_sequence();
                }
                out.extend(&controls);
                if let Some(kept) = kept {
                    out.extend(&kept);
                }
                i = end;
            }
        }
    }
    out.bytes
}

enum Seq {
    /// 入力の末尾で途中のまま
    Unfinished,
    Done {
        end: usize,
        /// 途中に挟まっていた、描画に要るC0。端末はsequenceと別に実行する
        controls: Vec<u8>,
        /// 残すときの7bitの形。Noneなら捨てる
        kept: Option<Vec<u8>>,
    },
}

impl Seq {
    fn done(end: usize, kept: Option<Vec<u8>>) -> Self {
        Self::Done {
            end,
            controls: Vec::new(),
            kept,
        }
    }
}

fn csi(input: &[u8], start: usize, allow: Allow) -> Seq {
    let mut params = Vec::new();
    let mut intermediates = Vec::new();
    let mut controls = Vec::new();
    // 中間文字の後に引数が来たら、端末は終端まで読み捨てる
    let mut ignored = false;
    for (j, &b) in input.iter().enumerate().skip(start + 2) {
        let (end, kept) = match b {
            ESC => (j, None),
            CAN | SUB => (j + 1, None),
            0x7f => continue,
            0x00..=0x1f => {
                if is_kept_c0(b) {
                    controls.push(b);
                }
                continue;
            }
            0x30..=0x3f if intermediates.is_empty() => {
                params.push(b);
                continue;
            }
            0x30..=0x3f => {
                ignored = true;
                continue;
            }
            0x20..=0x2f => {
                intermediates.push(b);
                continue;
            }
            0x40..=0x7e if ignored => (j + 1, None),
            0x40..=0x7e => (j + 1, allow_csi(&params, &intermediates, b, allow)),
            // ASCII以外の文字はsequenceを打ち切り、文字として扱う
            _ => (j, None),
        };
        return Seq::Done {
            end,
            controls,
            kept,
        };
    }
    Seq::Unfinished
}

fn allow_csi(params: &[u8], intermediates: &[u8], final_byte: u8, allow: Allow) -> Option<Vec<u8>> {
    let (marker, rest) = match params.first() {
        Some(&m @ (b'<' | b'=' | b'>' | b'?')) => (Some(m), &params[1..]),
        _ => (None, params),
    };
    if rest.iter().any(|b| (0x3c..=0x3f).contains(b)) {
        return None;
    }
    let keep = match (marker, intermediates, final_byte) {
        (
            None,
            [],
            b'A'..=b'M'
            | b'P'
            | b'S'
            | b'X'
            | b'Z'
            | b'@'
            | b'`'
            | b'a'
            | b'b'
            | b'd'
            | b'e'
            | b'f'
            | b'g'
            | b'm'
            | b'r'
            | b's',
        )
        | (Some(b'?'), [], b'J' | b'K')
        | (None, [b' '], b'q' | b'@' | b'A')
        | (None, [b'!'], b'p')
        | (None, [b'"'], b'q')
        | (None, [b'\''], b'}' | b'~')
        | (None, [b'$'], b'x' | b'z' | b'{' | b'v' | b'r' | b't') => true,
        // 引数が2つ以上のTはマウスで範囲を選ばせる命令になる
        (None, [], b'T') => !rest.contains(&b';'),
        (None, [], b'u') => rest.is_empty(),
        (None, [], b't') => matches!(parse_params(rest).first(), Some(Some(22 | 23))),
        (None, [], b'h' | b'l') => return keep_modes(b"", rest, final_byte, |n| n == 4),
        (Some(b'?'), [], b'h') => return keep_modes(b"?", rest, final_byte, |n| allow.dec_on(n)),
        (Some(b'?'), [], b'l') => return keep_modes(b"?", rest, final_byte, dec_off),
        (Some(b'>' | b'<' | b'='), [], b'u') | (Some(b'>'), [], b'm' | b'n') => allow.input(),
        _ => false,
    };
    keep.then(|| {
        let mut s = b"\x1b[".to_vec();
        s.extend_from_slice(params);
        s.extend_from_slice(intermediates);
        s.push(final_byte);
        s
    })
}

/// `CSI <prefix> <modes> h/l`から`keep`に当たるモードだけを残す。数字でない引数は捨てる
fn keep_modes(
    prefix: &[u8],
    modes: &[u8],
    final_byte: u8,
    keep: impl Fn(u32) -> bool,
) -> Option<Vec<u8>> {
    let fields: Vec<&[u8]> = modes.split(|b| *b == b';').collect();
    let kept: Vec<&[u8]> = fields
        .iter()
        .copied()
        .filter(|f| parse_decimal(f).is_some_and(&keep))
        .collect();
    if kept.is_empty() {
        return None;
    }
    let mut s = b"\x1b[".to_vec();
    s.extend_from_slice(prefix);
    s.extend(kept.join(&b';'));
    s.push(final_byte);
    Some(s)
}

/// CSIと文字列以外のESC sequence。`c1`ならUTF-8で書いたC1の1文字で、中間文字はない
fn esc(input: &[u8], start: usize, kind: u8, c1: bool, allow: Allow) -> Seq {
    let mut intermediates = Vec::new();
    let mut controls = Vec::new();
    let (final_byte, end) = if c1 {
        (kind, start + 2)
    } else {
        let mut j = start + 1;
        loop {
            let Some(&b) = input.get(j) else {
                return Seq::Unfinished;
            };
            let cut_off = |end| Seq::Done {
                end,
                controls: controls.clone(),
                kept: None,
            };
            match b {
                0x20..=0x2f => intermediates.push(b),
                0x30..=0x7e => break (b, j + 1),
                ESC => return cut_off(j),
                CAN | SUB => return cut_off(j + 1),
                0x7f => {}
                0x00..=0x1f => {
                    if is_kept_c0(b) {
                        controls.push(b);
                    }
                }
                _ => return cut_off(j),
            }
            j += 1;
        }
    };
    let keep = match (&intermediates[..], final_byte) {
        (
            [],
            b'7' | b'8' | b'6' | b'9' | b'D' | b'E' | b'M' | b'H' | b'N' | b'O' | b'n' | b'o'
            | b'~' | b'}' | b'|'
            // 探す範囲より長い文字列の終わりが、単独のSTとして届く
            | b'\\',
        )
        | ([b'#'], b'3' | b'4' | b'5' | b'6' | b'8') => true,
        ([b'(' | b')' | b'*' | b'+' | b'-' | b'.' | b'/', ..], _) => intermediates.len() <= 2,
        ([], b'=' | b'>' | b'c') => allow.input(),
        _ => false,
    };
    let kept = keep.then(|| {
        let mut s = vec![ESC];
        s.extend_from_slice(&intermediates);
        s.push(final_byte);
        s
    });
    Seq::Done {
        end,
        controls,
        kept,
    }
}

/// OSC・DCS・APC・PM・SOSと、screenのウィンドウ名(`ESC k`)
fn string(input: &[u8], start: usize, kind: u8, allow: Allow) -> Seq {
    if is_passthrough(input, start) {
        return passthrough(input, start, allow);
    }
    let (body_end, end) = match scan_string(input, start, kind == b']') {
        Scan::Ended { body_end, end } => (body_end, end),
        Scan::Cancelled { end } => return Seq::done(end, None),
        Scan::Unfinished => return Seq::Unfinished,
    };
    // 文字列の中のC0は端末が無視するので、途中で送った前半とそろうよう除く
    let body: Vec<u8> = input[start + 2..body_end]
        .iter()
        .copied()
        .filter(|c| !matches!(c, 0x00..=0x1f | 0x7f))
        .collect();
    let body = &body[..];
    let kept = match allow_string(kind, body) {
        Keep::Yes => {
            let mut s = vec![ESC, kind];
            s.extend_from_slice(body);
            match input[body_end..end].first() {
                Some(&BEL) => s.push(BEL),
                Some(_) => s.extend_from_slice(ST),
                None => {}
            }
            Some(s)
        }
        Keep::Replaced(bytes) => Some(bytes),
        Keep::No => None,
    };
    Seq::done(end, kept)
}

/// 文字列の本文の途中から続く`data`を読む
#[must_use]
pub fn string_rest_scan(data: &[u8], osc: bool) -> RestScan {
    let mut input = Vec::with_capacity(data.len() + 2);
    input.extend_from_slice(b"\x1b]");
    input.extend_from_slice(data);
    match scan_string(&input, 0, osc) {
        Scan::Ended { end, .. } | Scan::Cancelled { end } => RestScan::Ended(end - 2),
        Scan::Unfinished => RestScan::Open {
            pending: data.last() == Some(&C1_LEAD),
        },
    }
}

/// 文字列の途中から続く出力を読んだ結果
#[derive(Debug, PartialEq, Eq)]
pub enum RestScan {
    /// 文字列が終わった後の位置
    Ended(usize),
    /// まだ続いている。`pending`は末尾の1byteが次の出力と組になって終わりを作りうるか
    Open { pending: bool },
}

enum Keep {
    Yes,
    Replaced(Vec<u8>),
    No,
}

fn allow_string(kind: u8, body: &[u8]) -> Keep {
    let yes = |b: bool| if b { Keep::Yes } else { Keep::No };
    match kind {
        b']' => yes(osc_allowed(body)),
        b'P' => yes(is_sixel(body)),
        b'_' if body.starts_with(b"G") => match rewrite_apc(body) {
            None => Keep::Yes,
            Some(bytes) if bytes.is_empty() => Keep::No,
            Some(bytes) => Keep::Replaced(bytes),
        },
        _ => Keep::No,
    }
}

fn osc_allowed(body: &[u8]) -> bool {
    let mut fields = body.split(|b| *b == b';');
    let Some(command) = parse_decimal(fields.next().unwrap_or_default()) else {
        return false;
    };
    match command {
        // タイトル・リンク・文字サイズ・プロンプトの印
        0 | 1 | 2 | 8 | 66 | 133 => true,
        // 色の設定とリセット。`?`は問い合わせ
        4 | 5 | 10..=19 | 104 | 105 | 106 | 110..=119 => fields.all(|f| f != b"?"),
        1337 => iterm2_image(&body[b"1337;".len().min(body.len())..]),
        _ => false,
    }
}

/// iTerm2の画像。`inline=1`のないファイルは表示されずダウンロードされる
fn iterm2_image(rest: &[u8]) -> bool {
    let key_end = rest.iter().position(|b| *b == b'=').unwrap_or(rest.len());
    match &rest[..key_end] {
        b"File" | b"MultipartFile" => {
            let args = &rest[(key_end + 1).min(rest.len())..];
            let args = &args[..args.iter().position(|b| *b == b':').unwrap_or(args.len())];
            args.split(|b| *b == b';').any(|a| a == b"inline=1")
        }
        // どのファイルの続きかを持たないiTerm2は、ダウンロードを捨てた後の続きを無視する
        b"FilePart" | b"FileEnd" => true,
        _ => false,
    }
}

fn is_sixel(body: &[u8]) -> bool {
    let params_end = body
        .iter()
        .position(|b| !(b.is_ascii_digit() || *b == b';'))
        .unwrap_or(body.len());
    body.get(params_end) == Some(&b'q')
}

enum Scan {
    Ended { body_end: usize, end: usize },
    Cancelled { end: usize },
    Unfinished,
}

/// 文字列の終わりを探す。STでないESCでも端末は文字列を終えて実行するので、そのESCの手前までとする
fn scan_string(input: &[u8], start: usize, bel_ends: bool) -> Scan {
    let mut j = start + 2;
    while let Some(&b) = input.get(j) {
        match b {
            BEL if bel_ends => {
                return Scan::Ended {
                    body_end: j,
                    end: j + 1,
                };
            }
            CAN | SUB => return Scan::Cancelled { end: j + 1 },
            ESC => {
                return match input.get(j + 1) {
                    Some(b'\\') => Scan::Ended {
                        body_end: j,
                        end: j + 2,
                    },
                    // STでも次のsequenceでも文字列はここで終わる。ESCは次に回す
                    _ => Scan::Ended {
                        body_end: j,
                        end: j,
                    },
                };
            }
            C1_LEAD if input.get(j + 1) == Some(&0x9c) => {
                return Scan::Ended {
                    body_end: j,
                    end: j + 2,
                };
            }
            // ST以外のC1も文字列を終え、自分のsequenceを始める
            C1_LEAD if input.get(j + 1).is_some_and(|n| is_c1_second(*n)) => {
                return Scan::Ended {
                    body_end: j,
                    end: j,
                };
            }
            _ => {}
        }
        j += 1;
    }
    Scan::Unfinished
}

/// tmuxのpassthrough(`DCS tmux; … ST`)。中のESCは2つ重ねて書かれるので、ほどいて同じ許可リストを当てて包み直す
fn passthrough(input: &[u8], start: usize, allow: Allow) -> Seq {
    let (mut inner, end) = match unwrap_passthrough(input, start) {
        Unwrapped::Ended { inner, end } => (inner, end),
        // tmux以外の端末は重ねたESCでDCSを終えて中身を実行してしまうので、取り消されたものは丸ごと捨てる
        Unwrapped::Cancelled { end } => return Seq::done(end, None),
        Unwrapped::Unfinished => return Seq::Unfinished,
    };
    // 中の文字列も包みの終わりのESCで終わって実行されるので、そのESCまで含めて判定する
    inner.push(ESC);
    let mut cleaned = keep_allowed(&inner, allow);
    if cleaned.last() == Some(&ESC) {
        cleaned.pop();
    }
    if cleaned.is_empty() {
        return Seq::done(end, None);
    }
    let mut s = PASSTHROUGH_OPENER.to_vec();
    for b in cleaned {
        if b == ESC {
            s.push(ESC);
        }
        s.push(b);
    }
    s.extend_from_slice(ST);
    Seq::done(end, Some(s))
}

enum Unwrapped {
    Ended { inner: Vec<u8>, end: usize },
    Cancelled { end: usize },
    Unfinished,
}

/// passthroughの中身を、重ねたESCを1つに戻して取り出す
fn unwrap_passthrough(input: &[u8], start: usize) -> Unwrapped {
    let mut inner = Vec::new();
    let mut j = start + PASSTHROUGH_OPENER.len();
    loop {
        let Some(&b) = input.get(j) else {
            return Unwrapped::Unfinished;
        };
        match (b, input.get(j + 1)) {
            (ESC, Some(&ESC)) => {
                inner.push(ESC);
                j += 2;
            }
            (ESC, Some(&b'\\')) => return Unwrapped::Ended { inner, end: j + 2 },
            (ESC, Some(_)) => return Unwrapped::Ended { inner, end: j },
            (ESC, None) => return Unwrapped::Unfinished,
            (CAN | SUB, _) => return Unwrapped::Cancelled { end: j + 1 },
            _ => {
                inner.push(b);
                j += 1;
            }
        }
    }
}

/// `input[start..]`のpassthroughが終わる位置。終わっていなければNone
fn passthrough_end(input: &[u8], start: usize) -> Option<usize> {
    match unwrap_passthrough(input, start) {
        Unwrapped::Ended { end, .. } | Unwrapped::Cancelled { end } => Some(end),
        Unwrapped::Unfinished => None,
    }
}

/// passthroughの本文の途中から続く`data`を読む。`pending`は末尾が重ねる前のESCか
#[must_use]
pub fn passthrough_rest_scan(data: &[u8]) -> RestScan {
    let mut j = 0;
    while let Some(&b) = data.get(j) {
        match (b, data.get(j + 1)) {
            (ESC, Some(&ESC)) => j += 2,
            (ESC, Some(&b'\\')) => return RestScan::Ended(j + 2),
            (ESC, Some(_)) => return RestScan::Ended(j),
            (ESC, None) => return RestScan::Open { pending: true },
            (CAN | SUB, _) => return RestScan::Ended(j + 1),
            _ => j += 1,
        }
    }
    RestScan::Open { pending: false }
}

/// kitty graphics。問い合わせ(`a=q`)は空、他の命令は応答を返さない`q=2`を付けたもの。付いていればNone
fn rewrite_apc(body: &[u8]) -> Option<Vec<u8>> {
    let rest = body.strip_prefix(b"G")?;
    let (control, payload) = match rest.iter().position(|b| *b == b';') {
        Some(semi) => (&rest[..semi], Some(&rest[semi + 1..])),
        None => (rest, None),
    };
    let keys: Vec<&[u8]> = control.split(|b| *b == b',').collect();
    if keys.contains(&&b"a=q"[..]) {
        return Some(Vec::new());
    }
    if keys.contains(&&b"q=2"[..]) {
        return None;
    }
    let mut kept: Vec<&[u8]> = keys
        .into_iter()
        .filter(|kv| !kv.is_empty() && !kv.starts_with(b"q="))
        .collect();
    kept.push(b"q=2");
    let mut s = b"\x1b_G".to_vec();
    s.extend(kept.join(&b','));
    if let Some(payload) = payload {
        s.push(b';');
        s.extend_from_slice(payload);
    }
    s.extend_from_slice(ST);
    Some(s)
}

/// 問い合わせを受け取るclientにも送らない、窓サイズの報告(2048)のonを外す
#[must_use]
pub fn strip_in_band_resize_enables(input: &[u8]) -> Vec<u8> {
    let omit = |n: u32| n == u32::from(IN_BAND_RESIZE);
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if matches!(
            (input[i], input.get(i + 1)),
            (ESC, Some(&b'[')) | (C1_LEAD, Some(&0x9b))
        ) && let Some(csi) = Csi::parse(input, i)
            && csi.intermediates.is_empty()
            // hはset、rはXTRESTORE
            && matches!(csi.final_byte, b'h' | b'r')
            && let Some(modes) = csi.params.strip_prefix(b"?")
            && parse_params(modes).iter().flatten().any(|n| omit(*n))
        {
            out.extend_from_slice(&csi.controls);
            out.extend(dec_modes_without(modes, csi.final_byte, omit));
            i = csi.end;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// サーバがPTYのサイズで代わりに答える問い合わせ(`CSI 18 t`・`CSI 19 t`)を剥がす
#[must_use]
pub fn strip_server_answered(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == ESC
            && input.get(i + 1) == Some(&b'[')
            && let Some(csi) = Csi::parse(input, i)
            && csi.intermediates.is_empty()
            && csi.final_byte == b't'
            && csi.params.first().is_some_and(u8::is_ascii_digit)
            && matches!(parse_params(&csi.params).first(), Some(Some(18 | 19)))
            // サーバが答えるのは追跡できた長さのものだけなので、それ以外は代表に答えさせる
            && csi.end - i <= MAX_PENDING
        {
            out.extend_from_slice(&csi.controls);
            i = csi.end;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// 剥がした出力。剥がしたもので打ち切られたsequenceを閉じるため、最後のESCの位置を覚えておく
struct Stripped {
    bytes: Vec<u8>,
    last_esc: Option<usize>,
    /// `last_esc`から始まるsequenceが閉じていると分かっているか
    known_closed: bool,
}

impl Stripped {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            last_esc: None,
            known_closed: false,
        }
    }

    fn push(&mut self, b: u8) {
        self.bytes.push(b);
    }

    fn extend(&mut self, s: &[u8]) {
        if let Some(last) = s.iter().rposition(|b| *b == ESC) {
            self.last_esc = Some(self.bytes.len() + last);
            self.known_closed = false;
        }
        self.bytes.extend_from_slice(s);
    }

    /// 剥がしたもののESCで打ち切られていたsequenceを、後ろの文字とつながらないよう閉じる
    fn close_cut_off_sequence(&mut self) {
        let Some(last) = self.last_esc else {
            return;
        };
        if self.known_closed {
            return;
        }
        let tail = open_sequence_tail(&self.bytes[last..]);
        self.known_closed = true;
        if tail.is_empty() {
            return;
        }
        if matches!(tail.get(1), Some(b']' | b'P' | b'_' | b'^' | b'X' | b'k')) {
            // 端末は次のESCで文字列を終えて実行していたので、同じく終える
            self.extend(ST);
        } else {
            self.push(CAN);
        }
    }
}

/// `before[p]`がsequenceの始まり(ESCかUTF-8で書いたC1)か
fn starts_sequence(before: &[u8], p: usize) -> bool {
    before[p] == ESC
        || (before[p] == C1_LEAD && before.get(p + 1).is_some_and(|n| is_c1_second(*n)))
}

/// `before[p]`から始まるsequenceの種類と本文の始まり。UTF-8で書いたC1なら種類は対応する7bitの文字
fn sequence_kind(before: &[u8], p: usize) -> (Option<u8>, usize) {
    if before[p] == C1_LEAD {
        return (before.get(p + 1).map(|n| n - 0x40), p + 2);
    }
    let k = kind_index(before, p);
    (before.get(k).copied(), k + 1)
}

/// `seq`の先頭から始まるsequenceの種類と本文の始まり。UTF-8で書いたC1なら種類は対応する7bitの文字
#[must_use]
pub fn sequence_kind_of(seq: &[u8]) -> (Option<u8>, usize) {
    if seq.is_empty() {
        return (None, 0);
    }
    sequence_kind(seq, 0)
}

/// `before`の末尾で終わっていないescape sequence。続きを送るときに前半だけ届いている部分
#[must_use]
pub fn open_sequence_tail(before: &[u8]) -> &[u8] {
    if let Some(p) = before
        .windows(PASSTHROUGH_OPENER.len())
        .rposition(|w| w == PASSTHROUGH_OPENER)
        && passthrough_end(before, p).is_none()
    {
        return &before[p..];
    }
    let tail = escape_tail(before);
    if tail.is_empty() && before.last() == Some(&C1_LEAD) {
        return &before[before.len() - 1..];
    }
    tail
}

fn escape_tail(before: &[u8]) -> &[u8] {
    let starts = |p: usize| starts_sequence(before, p);
    let Some(start) = (0..before.len()).rev().find(|&p| starts(p)) else {
        return &[];
    };
    let seq = &before[start..];
    // STのESCだけ届いている文字列は、続きの`\`で完結するので文字列の先頭から含める
    if seq.len() == 1
        && let Some(prev) = (0..start).rev().find(|&p| starts(p))
    {
        let string = &before[prev..start];
        let (kind, _) = sequence_kind(before, prev);
        let ended = string.iter().any(|b| matches!(*b, CAN | SUB))
            || (kind == Some(b']') && string.contains(&BEL));
        if matches!(kind, Some(b']' | b'P' | b'_' | b'^' | b'X' | b'k')) && !ended {
            return &before[prev..];
        }
    }
    if seq.iter().any(|b| matches!(*b, CAN | SUB)) {
        return &[];
    }
    let (kind, body_start) = sequence_kind(before, start);
    let body = before.get(body_start..).unwrap_or_default();
    let open = match kind {
        // DCS・APC・PM・SOSはSTのESCがあればそれが最後のESCになるので、ここに来るのは終端がないもの
        None | Some(b'P' | b'_' | b'^' | b'X' | b'k') => true,
        Some(b'[') => !body.iter().any(|b| (0x40..=0x7e).contains(b) || *b >= 0x80),
        Some(b']') => !body.contains(&BEL),
        Some(b) if (0x20..=0x2f).contains(&b) => body.iter().all(|b| (0x20..=0x2f).contains(b)),
        Some(_) => false,
    };
    if open { seq } else { &[] }
}

/// ECMA-48: CSI = ESC [ parameter bytes(0x30-0x3f) intermediate bytes(0x20-0x2f) final byte(0x40-0x7e)
struct Csi {
    params: Vec<u8>,
    intermediates: Vec<u8>,
    /// 途中に挟まったC0。端末はsequenceと別に実行するので、剥がしても残す
    controls: Vec<u8>,
    final_byte: u8,
    end: usize,
}

impl Csi {
    /// `input[start..]`が`ESC [`かUTF-8で書いたCSIで始まる前提。終端がないか形が崩れていればNone
    fn parse(input: &[u8], start: usize) -> Option<Self> {
        let mut csi = Self {
            params: Vec::new(),
            intermediates: Vec::new(),
            controls: Vec::new(),
            final_byte: 0,
            end: 0,
        };
        for (j, &b) in input.iter().enumerate().skip(start + 2) {
            match b {
                ESC | CAN | SUB => return None,
                0x7f => {}
                0x00..=0x1f => csi.controls.push(b),
                0x30..=0x3f if csi.intermediates.is_empty() => csi.params.push(b),
                0x20..=0x2f => csi.intermediates.push(b),
                0x40..=0x7e => {
                    csi.final_byte = b;
                    csi.end = j + 1;
                    return Some(csi);
                }
                _ => return None,
            }
        }
        None
    }
}

fn parse_decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

#[cfg(test)]
#[path = "vt_filter_tests.rs"]
mod tests;
