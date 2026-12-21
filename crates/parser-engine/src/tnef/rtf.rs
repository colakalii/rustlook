//! Sıkıştırılmış RTF (MS-OXRTFCP, "LZFu") açıcı.
//!
//! Outlook, RTF gövdeyi `PR_RTF_COMPRESSED` özelliğinde LZ77 türevi bir biçimle
//! saklar: 4096 baytlık dairesel sözlük sabit bir RTF önekiyle başlatılır; her
//! kontrol baytının 8 biti sırasıyla "düz bayt" veya "sözlükten (konum, uzunluk)
//! kopya" belirtir. Sıkıştırılmış veri CRC-32 ile doğrulanır.

use rustlook_core::{DomainError, DomainResult};

const MAGIC_COMPRESSED: u32 = 0x7546_5A4C; // "LZFu"
const MAGIC_UNCOMPRESSED: u32 = 0x414C_454D; // "MELA"
const HEADER_LEN: usize = 16;
const DICT_LEN: usize = 4096;

/// Sözlüğün başlangıç içeriği (207 bayt).
pub(crate) const PREBUF: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

fn u32_at(data: &[u8], offset: usize) -> DomainResult<u32> {
    data.get(offset..offset + 4)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| DomainError::Integrity("sıkıştırılmış RTF başlığı kısa".into()))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in data {
        let mut c = (crc ^ u32::from(byte)) & 0xFF;
        for _ in 0..8 {
            c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        crc = c ^ (crc >> 8);
    }
    crc
}

/// `PR_RTF_COMPRESSED` değerini açar.
///
/// # Errors
/// Bozuk başlık, CRC uyuşmazlığı veya `max_output`'u aşan bildirilmiş boyut.
pub fn decompress(data: &[u8], max_output: usize) -> DomainResult<Vec<u8>> {
    let comp_size = u32_at(data, 0)? as usize;
    let raw_size = u32_at(data, 4)? as usize;
    let magic = u32_at(data, 8)?;
    let crc = u32_at(data, 12)?;
    if raw_size > max_output {
        return Err(DomainError::Validation(format!("RTF gövdesi çok büyük ({raw_size} bayt)")));
    }
    let end = comp_size.saturating_add(4).min(data.len());
    let payload = data.get(HEADER_LEN..end).unwrap_or_default();

    if magic == MAGIC_UNCOMPRESSED {
        return Ok(payload.get(..raw_size.min(payload.len())).unwrap_or_default().to_vec());
    }
    if magic != MAGIC_COMPRESSED {
        return Err(DomainError::Integrity(format!("bilinmeyen RTF sıkıştırma imzası {magic:#010x}")));
    }
    if crc32(payload) != crc {
        return Err(DomainError::Integrity("sıkıştırılmış RTF CRC uyuşmuyor".into()));
    }

    let mut dict = [0u8; DICT_LEN];
    for (slot, &byte) in dict.iter_mut().zip(PREBUF) {
        *slot = byte;
    }
    let mut write = PREBUF.len();
    let mut out = Vec::with_capacity(raw_size);
    let mut input = payload.iter().copied();

    'outer: while let Some(control) = input.next() {
        for bit in 0..8 {
            if control & (1 << bit) == 0 {
                let Some(byte) = input.next() else { break 'outer };
                out.push(byte);
                if let Some(slot) = dict.get_mut(write) {
                    *slot = byte;
                }
                write = (write + 1) % DICT_LEN;
            } else {
                let (Some(hi), Some(lo)) = (input.next(), input.next()) else { break 'outer };
                let token = u16::from_be_bytes([hi, lo]);
                let offset = usize::from(token >> 4);
                let length = usize::from(token & 0x0F) + 2;
                if offset == write {
                    break 'outer;
                }
                for i in 0..length {
                    let byte = dict.get((offset + i) % DICT_LEN).copied().unwrap_or_default();
                    out.push(byte);
                    if let Some(slot) = dict.get_mut(write) {
                        *slot = byte;
                    }
                    write = (write + 1) % DICT_LEN;
                }
            }
            if out.len() >= raw_size {
                break 'outer;
            }
        }
    }
    out.truncate(raw_size);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prebuf_has_spec_length() {
        assert_eq!(PREBUF.len(), 207);
    }

    #[test]
    fn decompresses_spec_example() -> DomainResult<()> {
        // MS-OXRTFCP 3.1.1: "{\rtf1\ansi\ansicpg1252\pard hello world}\r\n"
        let compressed: [u8; 51] = [
            0x2d, 0x00, 0x00, 0x00, 0x2b, 0x00, 0x00, 0x00, 0x4c, 0x5a, 0x46, 0x75, 0xf1, 0xc5, 0xc7, 0xa7, 0x03, 0x00,
            0x0a, 0x00, 0x72, 0x63, 0x70, 0x67, 0x31, 0x32, 0x35, 0x42, 0x32, 0x0a, 0xf3, 0x20, 0x68, 0x65, 0x6c, 0x09,
            0x00, 0x20, 0x62, 0x77, 0x05, 0xb0, 0x6c, 0x64, 0x7d, 0x0a, 0x80, 0x0f, 0xa0, 0x00, 0x00,
        ];
        let out = decompress(&compressed, 1024)?;
        assert_eq!(out, b"{\\rtf1\\ansi\\ansicpg1252\\pard hello world}\r\n");
        Ok(())
    }

    #[test]
    fn uncompressed_and_corrupt() -> DomainResult<()> {
        let mut mela = Vec::new();
        mela.extend_from_slice(&(12u32 + 5).to_le_bytes());
        mela.extend_from_slice(&5u32.to_le_bytes());
        mela.extend_from_slice(&MAGIC_UNCOMPRESSED.to_le_bytes());
        mela.extend_from_slice(&0u32.to_le_bytes());
        mela.extend_from_slice(b"{rtf}");
        assert_eq!(decompress(&mela, 100)?, b"{rtf}");
        assert!(decompress(&mela, 2).is_err());
        assert!(decompress(b"kisa", 100).is_err());
        Ok(())
    }
}
