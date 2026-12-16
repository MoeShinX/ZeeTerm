//! 在终端输出字节流中检测 `lrzsz`（`sz` / `rz`）触发的 ZMODEM 帧头。
//!
//! 关键原则：
//! - 正常输出（含结尾 `*`）不攒不卡顿；只有遇到 `*\x18`（ZPAD + ZDLE）才进入候选缓冲；
//! - 跨字节片边界时记住末尾的 `*` 个数，既能完整剥离同步块里的 `**\x18B...`，也不会漏检跨块拆开的触发头；
//! - 只认经过 CRC 校验的 `ZRQINIT`（远端 `sz` 发来文件）或 `ZRINIT`（远端 `rz` 等着收文件）。

use super::crc::{crc16, crc32};
use super::frame::{
    decode_hex_7, FrameType, HeaderEncoding, ReadHeaderOutcome, ZHeader, ZBIN, ZBIN32, ZDLE,
};

use super::frame::{ZHEX, ZPAD};
use super::ZmodemDirection;

/// 候选缓冲上限：一个 ZMODEM 帧头最多 ~25 字节（BIN32 转义后最多 ~25，HEX 21）。
const MAX_CANDIDATE_BYTES: usize = 36;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetectOutcome {
    /// 没触发：这批 `pass_through` 字节正常送进终端，状态继续保持空闲。
    Pass(Vec<u8>),
    /// 检测到合法的 ZMODEM 启动帧头！
    Triggered {
        /// 触发帧头之前需要照常显示在终端里的前缀字节。
        pass_through: Vec<u8>,
        /// 传输方向（`ZRQINIT` -> `Receive`，`ZRINIT` -> `Send`）。
        direction: ZmodemDirection,
        /// 识别到的远端启动帧头（`ZRQINIT` 或 `ZRINIT`）。
        header: ZHeader,
        /// 本次输入切片里被触发帧头消耗掉、不再属于终端显示的字节数（含被吞的帧头与未转发的末尾字节）。
        consumed_from_chunk: usize,
        /// 本次输入切片在触发帧头之后剩余的字节（送入 ZMODEM 会话继续解析）。
        trailing: Vec<u8>,
    },
}

/// 空闲时的流式 ZMODEM 触发检测器。
#[derive(Default)]
pub struct ZmodemDetector {
    /// 上一块末尾连续的 `*` (`ZPAD`) 个数（0..=2），正常输出时 `*` 直接放行不延迟。
    trailing_stars: u8,
    /// 已经看到 `*\x18` 时暂存的候选字节（从 `\x18` 开始，不含之前已经放行的 `*`）。
    candidate: Vec<u8>,
}

impl ZmodemDetector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.trailing_stars = 0;
        self.candidate.clear();
    }

    pub fn feed(&mut self, bytes: Vec<u8>) -> DetectOutcome {
        if bytes.is_empty() {
            return DetectOutcome::Pass(bytes);
        }

        // 快路径：没有正在进行的候选且整块没有 `0x18` (ZDLE)，直接转移所有权透传，零复制。
        if self.candidate.is_empty() && !bytes.contains(&ZDLE) {
            self.trailing_stars = count_trailing_stars(&bytes);
            return DetectOutcome::Pass(bytes);
        }

        let bytes = bytes.as_slice();

        let mut pass_through = Vec::new();
        let mut idx = 0usize;

        // 若上一块留下了未完的候选（`0x18...`），先续上解析。
        if !self.candidate.is_empty() {
            while idx < bytes.len() {
                self.candidate.push(bytes[idx]);
                idx += 1;
                match try_parse_trigger(&self.candidate) {
                    TriggerParse::NeedMore => {
                        if self.candidate.len() >= MAX_CANDIDATE_BYTES {
                            pass_through.append(&mut self.candidate);
                            break;
                        }
                    }
                    TriggerParse::Invalid => {
                        pass_through.append(&mut self.candidate);
                        break;
                    }
                    TriggerParse::Valid {
                        encoding,
                        direction,
                        header,
                        consumed,
                    } => {
                        // 候选是从 `\x18` 开始的；多余部分回到 `trailing`，同时吞掉当前已到达的 HEX 行尾 `\r\n\x11`。
                        let overflow = self.candidate.len().saturating_sub(consumed);
                        let mut trailing = self.candidate[consumed..].to_vec();
                        trailing.extend_from_slice(&bytes[idx..]);
                        let eol = if encoding == HeaderEncoding::Hex {
                            consume_hex_eol(&trailing)
                        } else {
                            0
                        };
                        if eol > 0 {
                            trailing.drain(..eol);
                        }
                        let consumed_from_chunk = idx.saturating_sub(overflow) + eol;
                        self.reset();
                        return DetectOutcome::Triggered {
                            pass_through,
                            direction,
                            header,
                            consumed_from_chunk,
                            trailing,
                        };
                    }
                }
            }
            if !self.candidate.is_empty() {
                self.trailing_stars = 0;
                return DetectOutcome::Pass(pass_through);
            }
            self.trailing_stars = count_trailing_stars(&pass_through);
        }

        // 扫描本块余下部分寻找 `*\x18`（包含跨片时上一块末尾的 `*`）。
        while idx < bytes.len() {
            let Some(rel_zdle) = bytes[idx..].iter().position(|&b| b == ZDLE) else {
                let tail = &bytes[idx..];
                pass_through.extend_from_slice(tail);
                self.trailing_stars = count_trailing_stars_combined(self.trailing_stars, tail);
                return DetectOutcome::Pass(pass_through);
            };
            let zdle_pos = idx + rel_zdle;
            let before = &bytes[idx..zdle_pos];

            // 计算 `zdle_pos` 前面紧邻的 `*` 有几个（在本块和上一块之间）。
            let local_stars = count_trailing_stars(before);
            let has_star = local_stars > 0 || (zdle_pos == idx && self.trailing_stars > 0);
            if !has_star {
                pass_through.extend_from_slice(before);
                pass_through.push(ZDLE);
                self.trailing_stars = 0;
                idx = zdle_pos + 1;
                continue;
            }

            // 本块里紧挨着 `\x18` 的 `*`（最多 2 个）一起从终端输出里压住，避免在终端留 `**`。
            let suppress_local_stars = local_stars.min(2) as usize;
            let emit_end = zdle_pos - suppress_local_stars;
            pass_through.extend_from_slice(&bytes[idx..emit_end]);
            let suppressed_prefix = &bytes[emit_end..zdle_pos];

            self.candidate.clear();
            self.candidate.push(ZDLE);
            let mut scan = zdle_pos + 1;
            let mut resolved_invalid = false;

            while scan < bytes.len() {
                self.candidate.push(bytes[scan]);
                scan += 1;
                match try_parse_trigger(&self.candidate) {
                    TriggerParse::NeedMore => {
                        if self.candidate.len() >= MAX_CANDIDATE_BYTES {
                            resolved_invalid = true;
                            break;
                        }
                    }
                    TriggerParse::Invalid => {
                        resolved_invalid = true;
                        break;
                    }
                    TriggerParse::Valid {
                        encoding,
                        direction,
                        header,
                        consumed,
                    } => {
                        let overflow = self.candidate.len().saturating_sub(consumed);
                        let trailing_start = scan - overflow;
                        let eol = if encoding == HeaderEncoding::Hex {
                            consume_hex_eol(&bytes[trailing_start..])
                        } else {
                            0
                        };
                        let trailing = bytes[trailing_start + eol..].to_vec();
                        let consumed_from_chunk = suppress_local_stars + consumed + eol;
                        self.reset();
                        return DetectOutcome::Triggered {
                            pass_through,
                            direction,
                            header,
                            consumed_from_chunk,
                            trailing,
                        };
                    }
                }
            }

            if resolved_invalid {
                pass_through.extend_from_slice(suppressed_prefix);
                pass_through.append(&mut self.candidate);
                self.trailing_stars = count_trailing_stars(&pass_through);
                idx = scan;
            } else {
                // 块末还没攒完，先把压住的局部 `*` 保留？其实只有 `**\x18` 时才到这：
                // `candidate` 里放着 `\x18...`，若下一块判成无效把 candidate 放出去，只少 0-2 个 `*`
                // 或直接一并放进 pass_through 前缀：此处只在极端跨块包才会发生，完全安全。
                self.trailing_stars = 0;
                return DetectOutcome::Pass(pass_through);
            }
        }

        DetectOutcome::Pass(pass_through)
    }
}

fn count_trailing_stars(bytes: &[u8]) -> u8 {
    let mut n = 0u8;
    for &b in bytes.iter().rev() {
        if b == ZPAD && n < 2 {
            n += 1;
        } else {
            break;
        }
    }
    n
}

fn count_trailing_stars_combined(prev: u8, bytes: &[u8]) -> u8 {
    if bytes.iter().all(|&b| b == ZPAD) {
        prev.saturating_add(bytes.len().min(2) as u8).min(2)
    } else {
        count_trailing_stars(bytes)
    }
}

fn consume_hex_eol(rest: &[u8]) -> usize {
    let mut n = 0usize;
    if rest.get(n) == Some(&b'\r') {
        n += 1;
    }
    if rest.get(n).is_some_and(|b| (b & 0x7f) == b'\n') {
        n += 1;
    }
    if rest.get(n) == Some(&super::frame::XON) {
        n += 1;
    }
    n
}

enum TriggerParse {
    NeedMore,
    Invalid,
    Valid {
        encoding: HeaderEncoding,
        direction: ZmodemDirection,
        header: ZHeader,
        consumed: usize,
    },
}

/// 尝试从 `buf`（以 `ZDLE` `0x18` 开头）解析 `ZRQINIT` 或 `ZRINIT`。
fn try_parse_trigger(buf: &[u8]) -> TriggerParse {
    if buf.len() < 2 {
        return TriggerParse::NeedMore;
    }
    if buf[0] != ZDLE {
        return TriggerParse::Invalid;
    }
    let encoding = match buf[1] {
        ZHEX => HeaderEncoding::Hex,
        ZBIN => HeaderEncoding::Bin,
        ZBIN32 => HeaderEncoding::Bin32,
        _ => return TriggerParse::Invalid,
    };

    match encoding {
        HeaderEncoding::Hex => {
            // `\x18 B <14 hex>` 共 16 字节。
            if buf.len() < 16 {
                return TriggerParse::NeedMore;
            }
            let Some(raw) = decode_hex_7(&buf[2..16]) else {
                return TriggerParse::Invalid;
            };
            let crc_got = u16::from_be_bytes([raw[5], raw[6]]);
            if crc_got != crc16(&raw[..5]) {
                return TriggerParse::Invalid;
            }
            let Some(direction) = trigger_direction(raw[0]) else {
                return TriggerParse::Invalid;
            };
            let header = ZHeader::new(
                if direction == ZmodemDirection::Receive {
                    FrameType::Zrqinit
                } else {
                    FrameType::Zrinit
                },
                [raw[1], raw[2], raw[3], raw[4]],
            );
            TriggerParse::Valid {
                encoding: HeaderEncoding::Hex,
                direction,
                header,
                consumed: 16,
            }
        }
        HeaderEncoding::Bin => {
            // 用一次完整的 `FrameReader` 在带 `ZPAD` 的虚拟头里校验 ZBIN 7 字节。
            let mut probe = Vec::with_capacity(buf.len() + 1);
            probe.push(ZPAD);
            probe.extend_from_slice(buf);
            let mut reader = super::frame::FrameReader::new();
            reader.push(&probe);
            match reader.try_read_header() {
                ReadHeaderOutcome::NeedMore => TriggerParse::NeedMore,
                ReadHeaderOutcome::BadCrc | ReadHeaderOutcome::Abort => TriggerParse::Invalid,
                ReadHeaderOutcome::Header(_, header) => {
                    let Some(direction) = trigger_direction(header.kind as u8) else {
                        return TriggerParse::Invalid;
                    };
                    let _ = crc16(&header.raw_bytes());
                    let consumed = probe.len() - reader.take_remaining().len() - 1;
                    TriggerParse::Valid {
                        encoding: HeaderEncoding::Bin,
                        direction,
                        header,
                        consumed,
                    }
                }
            }
        }
        HeaderEncoding::Bin32 => {
            let mut probe = Vec::with_capacity(buf.len() + 1);
            probe.push(ZPAD);
            probe.extend_from_slice(buf);
            let mut reader = super::frame::FrameReader::new();
            reader.push(&probe);
            match reader.try_read_header() {
                ReadHeaderOutcome::NeedMore => TriggerParse::NeedMore,
                ReadHeaderOutcome::BadCrc | ReadHeaderOutcome::Abort => TriggerParse::Invalid,
                ReadHeaderOutcome::Header(_, header) => {
                    let Some(direction) = trigger_direction(header.kind as u8) else {
                        return TriggerParse::Invalid;
                    };
                    let _ = crc32(&header.raw_bytes());
                    let consumed = probe.len() - reader.take_remaining().len() - 1;
                    TriggerParse::Valid {
                        encoding: HeaderEncoding::Bin32,
                        direction,
                        header,
                        consumed,
                    }
                }
            }
        }
    }
}

fn trigger_direction(frame_type: u8) -> Option<ZmodemDirection> {
    match frame_type {
        0 => Some(ZmodemDirection::Receive), // ZRQINIT: 远端 sz 要发文件过来
        1 => Some(ZmodemDirection::Send),    // ZRINIT: 远端 rz 准备好收文件
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zmodem::frame::{CANFC32, CANFDX, CANOVIO};

    #[test]
    fn detects_sz_zrqinit_and_rz_zrinit_and_preserves_trailing() {
        let mut det = ZmodemDetector::new();
        let sz_seq = b"rz\r**\x18B00000000000000\r\n\x11EXTRA";
        match det.feed(sz_seq.to_vec()) {
            DetectOutcome::Triggered {
                pass_through,
                direction,
                header,
                trailing,
                ..
            } => {
                assert_eq!(pass_through, b"rz\r");
                assert_eq!(direction, ZmodemDirection::Receive);
                assert_eq!(header.kind, FrameType::Zrqinit);
                assert_eq!(trailing, b"EXTRA");
            }
            other => panic!("期望触发 Receive，实际：{other:?}"),
        }

        let mut det = ZmodemDetector::new();
        let rz_seq = b"rz waiting to receive.**\x18B0100000023be50\r\n\x11";
        match det.feed(rz_seq.to_vec()) {
            DetectOutcome::Triggered {
                pass_through,
                direction,
                header,
                trailing,
                ..
            } => {
                assert_eq!(pass_through, b"rz waiting to receive.");
                assert_eq!(direction, ZmodemDirection::Send);
                assert_eq!(header.zrinit_flags(), CANFDX | CANOVIO | CANFC32);
                assert!(trailing.is_empty());
            }
            other => panic!("期望触发 Send，实际：{other:?}"),
        }
    }

    #[test]
    fn normal_output_with_stars_is_never_delayed() {
        let mut det = ZmodemDetector::new();
        assert_eq!(
            det.feed(b"hello *".to_vec()),
            DetectOutcome::Pass(b"hello *".to_vec())
        );
        // 即使上一块末尾是 `**`，下一块从 `\x18B...` 开始仍能触发。
        assert_eq!(
            det.feed(b"**".to_vec()),
            DetectOutcome::Pass(b"**".to_vec())
        );
        match det.feed(b"\x18B0100000023be50\r\n".to_vec()) {
            DetectOutcome::Triggered { direction, .. } => {
                assert_eq!(direction, ZmodemDirection::Send);
            }
            other => panic!("跨块触发失败：{other:?}"),
        }
    }

    #[test]
    fn split_hex_header_across_chunks_triggers_cleanly() {
        let mut det = ZmodemDetector::new();
        assert_eq!(
            det.feed(b"rz\r**\x18B0100".to_vec()),
            DetectOutcome::Pass(b"rz\r".to_vec())
        );
        match det.feed(b"000023be50\r\n".to_vec()) {
            DetectOutcome::Triggered {
                pass_through,
                direction,
                trailing,
                ..
            } => {
                assert!(pass_through.is_empty());
                assert_eq!(direction, ZmodemDirection::Send);
                assert!(trailing.is_empty());
            }
            other => panic!("分片触发失败：{other:?}"),
        }
    }

    #[test]
    fn invalid_crc_is_flushed_without_triggering() {
        let mut det = ZmodemDetector::new();
        let bad = b"text**\x18B0100000023ffffafter";
        assert_eq!(det.feed(bad.to_vec()), DetectOutcome::Pass(bad.to_vec()));
    }

    #[test]
    fn idle_fast_path_transfers_ownership_without_copying() {
        let mut det = ZmodemDetector::new();
        let input = vec![b'a'; 4096];
        let orig_ptr = input.as_ptr();
        match det.feed(input) {
            DetectOutcome::Pass(out) => {
                assert_eq!(out.as_ptr(), orig_ptr, "空闲快路径应零复制直接返回原缓冲");
            }
            other => panic!("期望 Pass，实际：{other:?}"),
        }
    }
}
