//! ZMODEM CRC-16 (XMODEM `0x1021`) 与 CRC-32 (IEEE `0xEDB88320`) 计算。

const CRC16_POLY: u16 = 0x1021;
const CRC32_POLY_REFLECTED: u32 = 0xEDB8_8320;

const CRC16_TABLE: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ CRC16_POLY;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ CRC32_POLY_REFLECTED;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// 单字节更新 CRC-16（初值为 `0`）。
#[inline]
pub fn crc16_byte(crc: u16, byte: u8) -> u16 {
    let idx = ((crc >> 8) ^ u16::from(byte)) as usize;
    (crc << 8) ^ CRC16_TABLE[idx]
}

/// 计算整段字节的 ZMODEM CRC-16。
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |acc, &b| crc16_byte(acc, b))
}

/// 单字节更新未取反的 CRC-32（初值为 `0xFFFF_FFFF`）。
#[inline]
pub fn crc32_byte(crc: u32, byte: u8) -> u32 {
    let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
    (crc >> 8) ^ CRC32_TABLE[idx]
}

/// 批量更新未取反的 CRC-32。
pub fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = crc32_byte(crc, b);
    }
    crc
}

/// 计算整段字节的标准 IEEE CRC-32。
pub fn crc32(data: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_matches_lrzsz_vectors() {
        // `rz` 发出的标准 ZRINIT（CANFDX | CANOVIO | CANFC32 = 0x23）校验值应为 0xbe50。
        assert_eq!(crc16(&[0x01, 0x00, 0x00, 0x00, 0x23]), 0xbe50);
        // ZFIN（[0x08, 0, 0, 0, 0]）校验值应为 0x022d。
        assert_eq!(crc16(&[0x08, 0x00, 0x00, 0x00, 0x00]), 0x022d);
        // ZRQINIT（[0x00, 0, 0, 0, 0]）校验值应为 0x0000。
        assert_eq!(crc16(&[0x00, 0x00, 0x00, 0x00, 0x00]), 0x0000);
    }

    #[test]
    fn crc32_matches_ieee_standard_vector() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }
}
