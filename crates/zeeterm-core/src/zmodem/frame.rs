//! ZMODEM 帧头、子包、ZDLE 转义编解码与增量解析。

use std::collections::VecDeque;

use super::crc::{crc16, crc32};

pub const ZPAD: u8 = b'*'; // 0x2a
pub const ZDLE: u8 = 0x18; // CAN
pub const ZBIN: u8 = b'A'; // 0x41 (CRC-16 二进制头)
pub const ZHEX: u8 = b'B'; // 0x42 (CRC-16 十六进制头)
pub const ZBIN32: u8 = b'C'; // 0x43 (CRC-32 二进制头)

pub const ZRUB0: u8 = b'l'; // 0x6c -> 0x7f
pub const ZRUB1: u8 = b'm'; // 0x6d -> 0xff

pub const XON: u8 = 0x11;
pub const XOFF: u8 = 0x13;

/// `ZRINIT` 的 ZF0 能力位（位于 header.data[3]）。
pub const CANFDX: u8 = 0x01; // 全双工
pub const CANOVIO: u8 = 0x02; // 重叠磁盘 I/O
pub const CANBRK: u8 = 0x04;
pub const CANCRY: u8 = 0x08;
pub const CANLZW: u8 = 0x10;
pub const CANFC32: u8 = 0x20; // 支持 32 位 CRC
pub const ESCCTL: u8 = 0x40; // 要求转义所有控制字符
pub const ESC8: u8 = 0x80; // 要求转义第 8 位

/// ZMODEM 中止序列（10 个 CAN + 10 个退格，符合 lrzsz `canit`）。
pub const CAN_ABORT: [u8; 20] = [
    0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
    0x08, 0x08, 0x08, 0x08,
];

/// 子包上限（正常文件子包通常 <= 8 KiB，留足余量防畸形包撑爆内存）。
const MAX_SUBPACKET_LEN: usize = 128 * 1024;
/// 单个子包在流上允许消耗的原始字节上限（含 ZDLE 转义与未转义 XON/XOFF），防 XON 洪水无限拖延。
const MAX_SUBPACKET_WIRE_LEN: usize = MAX_SUBPACKET_LEN * 2 + 128;
/// 单个帧头在流上允许积压的原始字节上限（正常 BIN32 帧头最多 ~25 字节），防帧头内 XON 洪水。
const MAX_HEADER_WIRE_LEN: usize = 256;
/// 连续 5 个 CAN（ZDLE）触发中止。
const CAN_ABORT_COUNT: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    Zrqinit = 0,
    Zrinit = 1,
    Zsinit = 2,
    Zack = 3,
    Zfile = 4,
    Zskip = 5,
    Znak = 6,
    Zabort = 7,
    Zfin = 8,
    Zrpos = 9,
    Zdata = 10,
    Zeof = 11,
    Zferr = 12,
    Zcrc = 13,
    Zchallenge = 14,
    Zcompl = 15,
    Zcan = 16,
    Zfreecnt = 17,
    Zcommand = 18,
    Zstderr = 19,
}

impl TryFrom<u8> for FrameType {
    type Error = ();

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Zrqinit),
            1 => Ok(Self::Zrinit),
            2 => Ok(Self::Zsinit),
            3 => Ok(Self::Zack),
            4 => Ok(Self::Zfile),
            5 => Ok(Self::Zskip),
            6 => Ok(Self::Znak),
            7 => Ok(Self::Zabort),
            8 => Ok(Self::Zfin),
            9 => Ok(Self::Zrpos),
            10 => Ok(Self::Zdata),
            11 => Ok(Self::Zeof),
            12 => Ok(Self::Zferr),
            13 => Ok(Self::Zcrc),
            14 => Ok(Self::Zchallenge),
            15 => Ok(Self::Zcompl),
            16 => Ok(Self::Zcan),
            17 => Ok(Self::Zfreecnt),
            18 => Ok(Self::Zcommand),
            19 => Ok(Self::Zstderr),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SubpacketEnd {
    /// CRC 在后，帧结束，紧接着是新帧头。
    Zcrce = b'h',
    /// CRC 在后，帧继续，不需应答。
    Zcrcg = b'i',
    /// CRC 在后，帧继续，期望 ZACK。
    Zcrcq = b'j',
    /// CRC 在后，帧结束，期望 ZACK。
    Zcrcw = b'k',
}

impl SubpacketEnd {
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            b'h' => Some(Self::Zcrce),
            b'i' => Some(Self::Zcrcg),
            b'j' => Some(Self::Zcrcq),
            b'k' => Some(Self::Zcrcw),
            _ => None,
        }
    }

    pub fn as_byte(self) -> u8 {
        self as u8
    }

    pub fn frame_continues(self) -> bool {
        matches!(self, Self::Zcrcg | Self::Zcrcq)
    }

    pub fn expects_ack(self) -> bool {
        matches!(self, Self::Zcrcq | Self::Zcrcw)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderEncoding {
    Bin,
    Hex,
    Bin32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZHeader {
    pub kind: FrameType,
    pub data: [u8; 4],
}

impl ZHeader {
    pub const fn new(kind: FrameType, data: [u8; 4]) -> Self {
        Self { kind, data }
    }

    pub const fn with_pos(kind: FrameType, pos: u32) -> Self {
        Self {
            kind,
            data: pos.to_le_bytes(),
        }
    }

    pub const fn pos(&self) -> u32 {
        u32::from_le_bytes(self.data)
    }

    pub const fn zrinit(flags: u8, bufsize: u16) -> Self {
        let [b0, b1] = bufsize.to_le_bytes();
        Self {
            kind: FrameType::Zrinit,
            data: [b0, b1, 0, flags],
        }
    }

    pub const fn zrinit_bufsize(&self) -> u16 {
        u16::from_le_bytes([self.data[0], self.data[1]])
    }

    pub const fn zrinit_flags(&self) -> u8 {
        self.data[3]
    }

    pub fn raw_bytes(&self) -> [u8; 5] {
        [
            self.kind as u8,
            self.data[0],
            self.data[1],
            self.data[2],
            self.data[3],
        ]
    }

    /// 编码为 `ZHEX` 帧头（`**\x18B<14 hex>\r\n[\x11]`）。
    pub fn encode_hex(&self) -> Vec<u8> {
        let raw = self.raw_bytes();
        let crc = crc16(&raw);
        let [crc_hi, crc_lo] = crc.to_be_bytes();
        let mut out = Vec::with_capacity(21);
        out.extend_from_slice(&[ZPAD, ZPAD, ZDLE, ZHEX]);
        for byte in [raw[0], raw[1], raw[2], raw[3], raw[4], crc_hi, crc_lo] {
            push_hex_byte(&mut out, byte);
        }
        out.extend_from_slice(b"\r\n");
        if self.kind != FrameType::Zack && self.kind != FrameType::Zfin {
            out.push(XON);
        }
        out
    }

    /// 编码为 `ZBIN`（CRC-16）帧头。
    pub fn encode_bin(&self, esc_ctl: bool) -> Vec<u8> {
        let raw = self.raw_bytes();
        let [crc_hi, crc_lo] = crc16(&raw).to_be_bytes();
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&[ZPAD, ZDLE, ZBIN]);
        let mut prev = 0u8;
        for byte in [raw[0], raw[1], raw[2], raw[3], raw[4], crc_hi, crc_lo] {
            encode_zdle_byte(&mut out, byte, prev, esc_ctl);
            prev = byte;
        }
        out
    }

    /// 编码为 `ZBIN32`（CRC-32）帧头。
    pub fn encode_bin32(&self, esc_ctl: bool) -> Vec<u8> {
        let raw = self.raw_bytes();
        let crc = crc32(&raw).to_le_bytes();
        let mut out = Vec::with_capacity(20);
        out.extend_from_slice(&[ZPAD, ZDLE, ZBIN32]);
        let mut prev = 0u8;
        for byte in [
            raw[0], raw[1], raw[2], raw[3], raw[4], crc[0], crc[1], crc[2], crc[3],
        ] {
            encode_zdle_byte(&mut out, byte, prev, esc_ctl);
            prev = byte;
        }
        out
    }
}

fn push_hex_byte(out: &mut Vec<u8>, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(HEX[(byte >> 4) as usize]);
    out.push(HEX[(byte & 0x0f) as usize]);
}

/// 按 ZMODEM ZDLE 规则编码单个字节。
pub fn encode_zdle_byte(out: &mut Vec<u8>, byte: u8, prev: u8, esc_ctl: bool) {
    let must_escape = match byte {
        ZDLE | 0x10 | 0x90 | XON | 0x91 | XOFF | 0x93 => true,
        0x7f | 0xff if esc_ctl => true,
        // lrzsz 规则：紧跟在 `@`（含第 8 位置位 0xc0）之后的 CR（\r / 0x8d）必须转义。
        b'\r' | 0x8d => esc_ctl || (prev & 0x7f) == b'@',
        b if esc_ctl && (b & 0x60) == 0 => true,
        _ => false,
    };
    if !must_escape {
        out.push(byte);
        return;
    }
    out.push(ZDLE);
    match byte {
        0x7f => out.push(ZRUB0),
        0xff => out.push(ZRUB1),
        other => out.push(other ^ 0x40),
    }
}

/// 编码一个数据/文件信息子包（含结尾标志和 CRC）。
pub fn encode_subpacket(data: &[u8], end: SubpacketEnd, use_crc32: bool, esc_ctl: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 8 + 16);
    let mut prev = 0u8;
    for &byte in data {
        encode_zdle_byte(&mut out, byte, prev, esc_ctl);
        prev = byte;
    }
    out.push(ZDLE);
    out.push(end.as_byte());
    prev = end.as_byte();

    if use_crc32 {
        let mut crc = super::crc::crc32_update(0xFFFF_FFFF, data);
        crc = !super::crc::crc32_byte(crc, end.as_byte());
        for byte in crc.to_le_bytes() {
            encode_zdle_byte(&mut out, byte, prev, esc_ctl);
            prev = byte;
        }
    } else {
        let mut crc = crc16(data);
        crc = super::crc::crc16_byte(crc, end.as_byte());
        for byte in crc.to_be_bytes() {
            encode_zdle_byte(&mut out, byte, prev, esc_ctl);
            prev = byte;
        }
    }
    out
}

/// `ZFILE` 子包携带的文件元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZFileInfo {
    pub name: String,
    pub size: Option<u64>,
    pub mtime: Option<u64>,
    pub files_remaining: Option<usize>,
    pub bytes_remaining: Option<u64>,
}

/// 解析 `ZFILE` 子包正文：`<filename>\0<size> <mtime_octal> <mode_octal> <serial> <files> <bytes>`。
pub fn parse_zfile_info(payload: &[u8]) -> ZFileInfo {
    let nul = payload
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(payload.len());
    let name = String::from_utf8_lossy(&payload[..nul]).into_owned();
    let rest = if nul + 1 < payload.len() {
        let tail = &payload[nul + 1..];
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        String::from_utf8_lossy(&tail[..end]).into_owned()
    } else {
        String::new()
    };
    let mut fields = rest.split_ascii_whitespace();
    let size = fields.next().and_then(|s| s.parse::<u64>().ok());
    let mtime = fields.next().and_then(|s| u64::from_str_radix(s, 8).ok());
    let _mode = fields.next();
    let _serial = fields.next();
    let files_remaining = fields.next().and_then(|s| s.parse::<usize>().ok());
    let bytes_remaining = fields.next().and_then(|s| s.parse::<u64>().ok());
    ZFileInfo {
        name,
        size,
        mtime,
        files_remaining,
        bytes_remaining,
    }
}

/// 构造发送 `ZFILE` 时的子包内容。
pub fn format_zfile_info(
    name: &str,
    size: u64,
    mtime_secs: u64,
    files_remaining: usize,
    bytes_remaining: u64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len() + 48);
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(
        format!("{size} {mtime_secs:o} 100644 0 {files_remaining} {bytes_remaining}\0").as_bytes(),
    );
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadHeaderOutcome {
    NeedMore,
    Header(HeaderEncoding, ZHeader),
    BadCrc,
    Abort,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadSubpacketOutcome {
    NeedMore,
    Subpacket { data: Vec<u8>, end: SubpacketEnd },
    BadCrc,
    Abort,
}

/// 增量读取 ZMODEM 帧头与子包的缓冲状态。
#[derive(Default)]
pub struct FrameReader {
    buf: VecDeque<u8>,
    subpacket: Option<SubpacketState>,
}

struct SubpacketState {
    data: Vec<u8>,
    wire_bytes: usize,
    phase: SubpacketPhase,
}

enum SubpacketPhase {
    Data {
        can_run: usize,
    },
    Crc {
        end: SubpacketEnd,
        crc_buf: [u8; 4],
        crc_len: usize,
        can_run: usize,
    },
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend(bytes);
    }

    pub fn buf_len(&self) -> usize {
        self.buf.len()
    }

    pub fn take_remaining(&mut self) -> Vec<u8> {
        self.subpacket = None;
        self.buf.drain(..).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// 尝试消费 `"OO"`（Over and Out）；若收到则消费并返回 `true`。
    pub fn try_consume_over_and_out(&mut self) -> bool {
        let slice = self.buf.make_contiguous();
        if slice.starts_with(b"OO") {
            self.buf.drain(..2);
            return true;
        }
        false
    }

    /// 尝试从缓冲头读出一个完整的 ZMODEM 帧头。
    pub fn try_read_header(&mut self) -> ReadHeaderOutcome {
        self.subpacket = None;
        let slice = self.buf.make_contiguous();
        let mut i = 0usize;
        let mut can_run = 0usize;

        while i < slice.len() {
            let b = slice[i];
            if b == ZDLE {
                can_run += 1;
                if can_run >= CAN_ABORT_COUNT {
                    self.buf.drain(..=i);
                    return ReadHeaderOutcome::Abort;
                }
                i += 1;
                continue;
            }
            can_run = 0;

            if b != ZPAD {
                i += 1;
                continue;
            }

            // 找到了 `ZPAD` (`*`)，检查 `[ZPAD] ZDLE <enc>`。
            let start = i;
            let mut p = i + 1;
            while p < slice.len() && slice[p] == ZPAD {
                p += 1;
            }
            if p >= slice.len() {
                // `*` 在末尾，保留从 `start` 开始的字节等下一批（限制连续 `*` 数量防堆叠）。
                let keep_start = slice.len().saturating_sub(2).max(start);
                self.buf.drain(..keep_start);
                return ReadHeaderOutcome::NeedMore;
            }
            if slice[p] != ZDLE {
                // `*` 后面不是 ZDLE，跳过这一串 `*` 继续找。
                i = p;
                continue;
            }
            p += 1;
            if p >= slice.len() {
                self.buf.drain(..start);
                return ReadHeaderOutcome::NeedMore;
            }

            match slice[p] {
                ZHEX => {
                    let hex_start = p + 1;
                    // 14 个 hex 字符。
                    if slice.len() < hex_start + 14 {
                        self.buf.drain(..start);
                        return ReadHeaderOutcome::NeedMore;
                    }
                    let Some(bytes) = decode_hex_7(&slice[hex_start..hex_start + 14]) else {
                        i = p + 1;
                        continue;
                    };
                    let mut end = hex_start + 14;
                    // 消费可选的 `\r`、`\n`/`\x8a` 和 XON(`0x11`)。
                    if end < slice.len() && slice[end] == b'\r' {
                        end += 1;
                    }
                    if end < slice.len() && (slice[end] & 0x7f) == b'\n' {
                        end += 1;
                    }
                    if end < slice.len() && slice[end] == XON {
                        end += 1;
                    }
                    let crc_got = u16::from_be_bytes([bytes[5], bytes[6]]);
                    let crc_exp = crc16(&bytes[..5]);
                    self.buf.drain(..end);
                    if crc_got != crc_exp {
                        return ReadHeaderOutcome::BadCrc;
                    }
                    let Ok(kind) = FrameType::try_from(bytes[0]) else {
                        return ReadHeaderOutcome::BadCrc;
                    };
                    let hdr = ZHeader::new(kind, [bytes[1], bytes[2], bytes[3], bytes[4]]);
                    return ReadHeaderOutcome::Header(HeaderEncoding::Hex, hdr);
                }
                ZBIN => match decode_zdle_fixed::<7>(&slice[p + 1..]) {
                    ZdleFixed::NeedMore => {
                        self.buf.drain(..start);
                        if self.buf.len() > MAX_HEADER_WIRE_LEN {
                            self.buf.clear();
                            return ReadHeaderOutcome::BadCrc;
                        }
                        return ReadHeaderOutcome::NeedMore;
                    }
                    ZdleFixed::Abort(consumed) => {
                        self.buf.drain(..p + 1 + consumed);
                        return ReadHeaderOutcome::Abort;
                    }
                    ZdleFixed::FrameEnd(consumed) => {
                        self.buf.drain(..p + 1 + consumed);
                        return ReadHeaderOutcome::BadCrc;
                    }
                    ZdleFixed::Done(bytes, consumed) => {
                        self.buf.drain(..p + 1 + consumed);
                        let crc_got = u16::from_be_bytes([bytes[5], bytes[6]]);
                        if crc_got != crc16(&bytes[..5]) {
                            return ReadHeaderOutcome::BadCrc;
                        }
                        let Ok(kind) = FrameType::try_from(bytes[0]) else {
                            return ReadHeaderOutcome::BadCrc;
                        };
                        let hdr = ZHeader::new(kind, [bytes[1], bytes[2], bytes[3], bytes[4]]);
                        return ReadHeaderOutcome::Header(HeaderEncoding::Bin, hdr);
                    }
                },
                ZBIN32 => match decode_zdle_fixed::<9>(&slice[p + 1..]) {
                    ZdleFixed::NeedMore => {
                        self.buf.drain(..start);
                        if self.buf.len() > MAX_HEADER_WIRE_LEN {
                            self.buf.clear();
                            return ReadHeaderOutcome::BadCrc;
                        }
                        return ReadHeaderOutcome::NeedMore;
                    }
                    ZdleFixed::Abort(consumed) => {
                        self.buf.drain(..p + 1 + consumed);
                        return ReadHeaderOutcome::Abort;
                    }
                    ZdleFixed::FrameEnd(consumed) => {
                        self.buf.drain(..p + 1 + consumed);
                        return ReadHeaderOutcome::BadCrc;
                    }
                    ZdleFixed::Done(bytes, consumed) => {
                        self.buf.drain(..p + 1 + consumed);
                        let crc_got = u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
                        if crc_got != crc32(&bytes[..5]) {
                            return ReadHeaderOutcome::BadCrc;
                        }
                        let Ok(kind) = FrameType::try_from(bytes[0]) else {
                            return ReadHeaderOutcome::BadCrc;
                        };
                        let hdr = ZHeader::new(kind, [bytes[1], bytes[2], bytes[3], bytes[4]]);
                        return ReadHeaderOutcome::Header(HeaderEncoding::Bin32, hdr);
                    }
                },
                ZDLE => {
                    // 连续 CAN（可能是中止序列）。
                    i = p;
                    can_run = 1;
                    continue;
                }
                _ => {
                    i = p + 1;
                    continue;
                }
            }
        }

        // 末尾保留可能的 CAN 连续前缀（最多 4 个），避免跨片丢失 5 连 CAN。
        let keep = can_run.min(CAN_ABORT_COUNT - 1);
        let drop_to = slice.len().saturating_sub(keep);
        if drop_to > 0 {
            self.buf.drain(..drop_to);
        }
        ReadHeaderOutcome::NeedMore
    }

    /// 增量读取一个完整的数据/文件信息子包（含帧结束符与 CRC 校验）。
    ///
    /// 每字节只扫描一次，未转义的 XON/XOFF 当场丢弃、不留缓冲，且原始字节总量与解码长度均有硬上限。
    pub fn try_read_subpacket(&mut self, use_crc32: bool) -> ReadSubpacketOutcome {
        let cap_hint = self.buf.len().min(8192);
        let mut state = self.subpacket.take().unwrap_or_else(|| SubpacketState {
            data: Vec::with_capacity(cap_hint),
            wire_bytes: 0,
            phase: SubpacketPhase::Data { can_run: 0 },
        });
        let crc_needed = if use_crc32 { 4 } else { 2 };

        while let Some(b) = self.buf.pop_front() {
            state.wire_bytes = state.wire_bytes.saturating_add(1);
            if state.wire_bytes > MAX_SUBPACKET_WIRE_LEN {
                return ReadSubpacketOutcome::BadCrc;
            }
            // 未转义的 XON/XOFF 在子包里按线路流控直接丢弃，不留在缓冲里。
            if is_unquoted_flow_char(b) {
                continue;
            }

            match &mut state.phase {
                SubpacketPhase::Data { can_run } => {
                    if b == ZDLE {
                        *can_run += 1;
                        if *can_run >= CAN_ABORT_COUNT {
                            return ReadSubpacketOutcome::Abort;
                        }
                        continue;
                    }
                    if *can_run > 0 {
                        *can_run = 0;
                        if let Some(end) = SubpacketEnd::from_byte(b) {
                            state.phase = SubpacketPhase::Crc {
                                end,
                                crc_buf: [0; 4],
                                crc_len: 0,
                                can_run: 0,
                            };
                            continue;
                        }
                        let decoded = match b {
                            ZRUB0 => 0x7f,
                            ZRUB1 => 0xff,
                            other => other ^ 0x40,
                        };
                        if state.data.len() >= MAX_SUBPACKET_LEN {
                            return ReadSubpacketOutcome::BadCrc;
                        }
                        state.data.push(decoded);
                    } else {
                        if state.data.len() >= MAX_SUBPACKET_LEN {
                            return ReadSubpacketOutcome::BadCrc;
                        }
                        state.data.push(b);
                    }
                }
                SubpacketPhase::Crc {
                    end,
                    crc_buf,
                    crc_len,
                    can_run,
                } => {
                    if b == ZDLE {
                        *can_run += 1;
                        if *can_run >= CAN_ABORT_COUNT {
                            return ReadSubpacketOutcome::Abort;
                        }
                        continue;
                    }
                    let decoded = if *can_run > 0 {
                        *can_run = 0;
                        if SubpacketEnd::from_byte(b).is_some() {
                            return ReadSubpacketOutcome::BadCrc;
                        }
                        match b {
                            ZRUB0 => 0x7f,
                            ZRUB1 => 0xff,
                            other => other ^ 0x40,
                        }
                    } else {
                        b
                    };
                    crc_buf[*crc_len] = decoded;
                    *crc_len += 1;
                    if *crc_len == crc_needed {
                        let end = *end;
                        let crc_bytes = *crc_buf;
                        let data = state.data;
                        if use_crc32 {
                            let got = u32::from_le_bytes(crc_bytes);
                            let mut crc = super::crc::crc32_update(0xFFFF_FFFF, &data);
                            crc = !super::crc::crc32_byte(crc, end.as_byte());
                            return if got == crc {
                                ReadSubpacketOutcome::Subpacket { data, end }
                            } else {
                                ReadSubpacketOutcome::BadCrc
                            };
                        } else {
                            let got = u16::from_be_bytes([crc_bytes[0], crc_bytes[1]]);
                            let mut crc = crc16(&data);
                            crc = super::crc::crc16_byte(crc, end.as_byte());
                            return if got == crc {
                                ReadSubpacketOutcome::Subpacket { data, end }
                            } else {
                                ReadSubpacketOutcome::BadCrc
                            };
                        }
                    }
                }
            }
        }

        self.subpacket = Some(state);
        ReadSubpacketOutcome::NeedMore
    }
}

#[inline]
fn is_unquoted_flow_char(byte: u8) -> bool {
    matches!(byte, XON | 0x91 | XOFF | 0x93)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn decode_hex_7(hex: &[u8]) -> Option<[u8; 7]> {
    if hex.len() < 14 {
        return None;
    }
    let mut out = [0u8; 7];
    let (chunks, _) = hex[..14].as_chunks::<2>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[idx] = (hi << 4) | lo;
    }
    Some(out)
}

enum ZdleFixed<const N: usize> {
    NeedMore,
    Done([u8; N], usize),
    Abort(usize),
    FrameEnd(usize),
}

fn decode_zdle_fixed<const N: usize>(input: &[u8]) -> ZdleFixed<N> {
    let mut out = [0u8; N];
    let mut count = 0usize;
    let mut pos = 0usize;
    while count < N {
        if pos >= input.len() {
            return ZdleFixed::NeedMore;
        }
        let b = input[pos];
        pos += 1;
        if is_unquoted_flow_char(b) {
            continue;
        }
        if b != ZDLE {
            out[count] = b;
            count += 1;
            continue;
        }
        let mut can_count = 1usize;
        while pos < input.len() && input[pos] == ZDLE {
            can_count += 1;
            pos += 1;
            if can_count >= CAN_ABORT_COUNT {
                return ZdleFixed::Abort(pos);
            }
        }
        while pos < input.len() && is_unquoted_flow_char(input[pos]) {
            pos += 1;
        }
        if pos >= input.len() {
            return ZdleFixed::NeedMore;
        }
        let esc = input[pos];
        pos += 1;
        if SubpacketEnd::from_byte(esc).is_some() {
            return ZdleFixed::FrameEnd(pos);
        }
        out[count] = match esc {
            ZRUB0 => 0x7f,
            ZRUB1 => 0xff,
            other => other ^ 0x40,
        };
        count += 1;
    }
    ZdleFixed::Done(out, pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_header_roundtrip_and_split_reads() {
        let hdr = ZHeader::zrinit(CANFDX | CANOVIO | CANFC32, 0);
        let wire = hdr.encode_hex();
        assert_eq!(wire, b"**\x18B0100000023be50\r\n\x11");

        // 逐字节喂入也必须完整解析，且消费掉末尾 XON。
        let mut reader = FrameReader::new();
        for &b in &wire[..wire.len() - 1] {
            reader.push(&[b]);
            if matches!(reader.try_read_header(), ReadHeaderOutcome::Header(_, _)) {
                // 不含 XON 也算完整头，只确认后续剩余可继续工作。
                assert!(reader.is_empty() || reader.take_remaining() == b"\n");
                return;
            }
        }
        let mut reader = FrameReader::new();
        for &b in &wire {
            reader.push(&[b]);
        }
        let got = reader.try_read_header();
        assert_eq!(got, ReadHeaderOutcome::Header(HeaderEncoding::Hex, hdr));
        assert!(reader.is_empty());
    }

    #[test]
    fn bin_and_bin32_headers_roundtrip_with_control_escaping() {
        let hdr = ZHeader::with_pos(FrameType::Zdata, 0x11_13_18_7f);
        for esc_ctl in [false, true] {
            let bin = hdr.encode_bin(esc_ctl);
            let mut reader = FrameReader::new();
            reader.push(&bin);
            let got = reader.try_read_header();
            assert_eq!(got, ReadHeaderOutcome::Header(HeaderEncoding::Bin, hdr));
            assert!(reader.is_empty());

            let bin32 = hdr.encode_bin32(esc_ctl);
            let mut reader = FrameReader::new();
            reader.push(&bin32);
            let got32 = reader.try_read_header();
            assert_eq!(got32, ReadHeaderOutcome::Header(HeaderEncoding::Bin32, hdr));
            assert!(reader.is_empty());
        }
    }

    #[test]
    fn subpacket_roundtrip_covers_special_bytes_and_cr_at() {
        let mut payload = (0u8..=255).collect::<Vec<u8>>();
        payload.extend_from_slice(b"\r@\r\n\x18\x11\x13\x7f\xff");
        for use_crc32 in [false, true] {
            for esc_ctl in [false, true] {
                let wire = encode_subpacket(&payload, SubpacketEnd::Zcrcq, use_crc32, esc_ctl);
                let mut reader = FrameReader::new();
                // 拆成 3 字节一片喂入，验证跨片边界。
                for chunk in wire.chunks(3) {
                    reader.push(chunk);
                    if let ReadSubpacketOutcome::Subpacket { data, end } =
                        reader.try_read_subpacket(use_crc32)
                    {
                        assert_eq!(data, payload);
                        assert_eq!(end, SubpacketEnd::Zcrcq);
                        assert!(reader.is_empty());
                        return;
                    }
                }
                let expected = ReadSubpacketOutcome::Subpacket {
                    data: payload.clone(),
                    end: SubpacketEnd::Zcrcq,
                };
                assert_eq!(reader.try_read_subpacket(use_crc32), expected);
            }
        }
    }

    #[test]
    fn five_cans_trigger_abort_in_header_and_subpacket() {
        let mut reader = FrameReader::new();
        reader.push(&CAN_ABORT);
        assert_eq!(reader.try_read_header(), ReadHeaderOutcome::Abort);

        let mut reader = FrameReader::new();
        reader.push(b"abc\x18\x18\x18\x18\x18def");
        assert_eq!(reader.try_read_subpacket(true), ReadSubpacketOutcome::Abort);
    }

    #[test]
    fn zfile_info_roundtrip_and_partial_parse() {
        let encoded = format_zfile_info("demo.tar.gz", 4096, 0o14654321000, 2, 8192);
        let parsed = parse_zfile_info(&encoded);
        assert_eq!(parsed.name, "demo.tar.gz");
        assert_eq!(parsed.size, Some(4096));
        assert_eq!(parsed.mtime, Some(0o14654321000));
        assert_eq!(parsed.files_remaining, Some(2));
        assert_eq!(parsed.bytes_remaining, Some(8192));

        let minimal = parse_zfile_info(b"onlyname\0");
        assert_eq!(minimal.name, "onlyname");
        assert_eq!(minimal.size, None);
    }

    #[test]
    fn encode_zdle_escapes_cr_after_at_not_at_after_cr() {
        // `@` 后的 CR（\r 和 0x8d）必须转义。
        let mut out = Vec::new();
        encode_zdle_byte(&mut out, b'\r', b'@', false);
        assert_eq!(out, vec![ZDLE, b'\r' ^ 0x40]);

        out.clear();
        encode_zdle_byte(&mut out, 0x8d, 0xc0, false);
        assert_eq!(out, vec![ZDLE, 0x8d ^ 0x40]);

        // CR 后的 `@` 在 esc_ctl=false 时不应转义。
        out.clear();
        encode_zdle_byte(&mut out, b'@', b'\r', false);
        assert_eq!(out, vec![b'@']);

        // 普通字符后的 CR 在 esc_ctl=false 时不应转义。
        out.clear();
        encode_zdle_byte(&mut out, b'\r', b'a', false);
        assert_eq!(out, vec![b'\r']);
    }

    #[test]
    fn xon_flood_in_subpacket_does_not_grow_buffer_and_hits_cap() {
        let mut reader = FrameReader::new();
        let xon_chunk = vec![XON; 4096];
        let mut rejected = false;
        for _ in 0..100 {
            reader.push(&xon_chunk);
            match reader.try_read_subpacket(true) {
                ReadSubpacketOutcome::NeedMore => {
                    assert_eq!(
                        reader.buf_len(),
                        0,
                        "未转义 XON 应被增量消费，不能堆积在缓冲里"
                    );
                }
                ReadSubpacketOutcome::BadCrc => {
                    rejected = true;
                    break;
                }
                other => panic!("意外结果：{other:?}"),
            }
        }
        assert!(rejected, "持续 XON 洪水必须触发上限并报错");
    }

    #[test]
    fn xon_flood_in_header_is_bounded() {
        let mut reader = FrameReader::new();
        reader.push(&[ZPAD, ZDLE, ZBIN32]);
        let xon_chunk = vec![XON; 512];
        reader.push(&xon_chunk);
        assert_eq!(reader.try_read_header(), ReadHeaderOutcome::BadCrc);
        assert_eq!(reader.buf_len(), 0);
    }
}
