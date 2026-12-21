//! TNEF içindeki MAPI özellik bloklarının (`attMAPIProps`, `attAttachment`) okunması.

use crate::mime::encoding_for_codepage;

/// Okunan değer (yalnızca ihtiyaç duyulan türler ayrıntılı).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MapiValue {
    Int(i64),
    Bool(bool),
    Text(String),
    Binary(Vec<u8>),
    Other,
}

/// Tek değerli özellik.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MapiProp {
    pub(crate) id: u16,
    pub(crate) value: MapiValue,
}

const PT_SHORT: u16 = 0x0002;
const PT_LONG: u16 = 0x0003;
const PT_ERROR: u16 = 0x000A;
const PT_BOOLEAN: u16 = 0x000B;
const PT_OBJECT: u16 = 0x000D;
const PT_I8: u16 = 0x0014;
const PT_STRING8: u16 = 0x001E;
const PT_UNICODE: u16 = 0x001F;
const PT_BINARY: u16 = 0x0102;
const MV_FLAG: u16 = 0x1000;

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or("taşma")?;
        let slice = self.data.get(self.pos..end).ok_or_else(|| format!("{n} bayt beklenirken veri bitti"))?;
        self.pos = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b.first().copied().unwrap_or(0), b.get(1).copied().unwrap_or(0)]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        <[u8; 4]>::try_from(b).map(u32::from_le_bytes).map_err(|_| "u32".to_owned())
    }

    fn align4(&mut self) -> Result<(), String> {
        let pad = (4 - self.pos % 4) % 4;
        self.take(pad.min(self.data.len().saturating_sub(self.pos))).map(|_| ())
    }

    fn done(&self) -> bool {
        self.pos >= self.data.len()
    }
}

/// UTF-16LE → metin (sondaki NUL'lar atılır).
pub(crate) fn utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&units).trim_end_matches('\0').to_owned()
}

/// 8 bitlik metin → UTF-8 (kod sayfasıyla; bilinmiyorsa windows-1252).
pub(crate) fn ansi(bytes: &[u8], codepage: Option<u32>) -> String {
    let encoding = codepage.and_then(encoding_for_codepage).unwrap_or(encoding_rs::WINDOWS_1252);
    let (text, _, _) = encoding.decode(bytes);
    text.trim_end_matches('\0').to_owned()
}

fn fixed_len(kind: u16) -> Option<usize> {
    Some(match kind {
        0x0001 | PT_SHORT | PT_LONG | 0x0004 | PT_ERROR | PT_BOOLEAN => 4,
        0x0005 | 0x0006 | 0x0007 | PT_I8 | 0x0040 => 8,
        0x0048 => 16,
        _ => return None,
    })
}

fn read_fixed(reader: &mut Reader<'_>, kind: u16) -> Result<MapiValue, String> {
    let len = fixed_len(kind).ok_or_else(|| format!("bilinmeyen MAPI türü {kind:#06x}"))?;
    let bytes = reader.take(len)?;
    let int = |n: usize| -> i64 {
        let mut buf = [0u8; 8];
        for (dst, src) in buf.iter_mut().zip(bytes.iter().take(n)) {
            *dst = *src;
        }
        i64::from_le_bytes(buf)
    };
    Ok(match kind {
        PT_SHORT => MapiValue::Int(int(2)),
        PT_LONG | PT_ERROR => MapiValue::Int(int(4)),
        PT_I8 => MapiValue::Int(int(8)),
        PT_BOOLEAN => MapiValue::Bool(int(2) != 0),
        _ => MapiValue::Other,
    })
}

fn read_variable(reader: &mut Reader<'_>, kind: u16, codepage: Option<u32>) -> Result<MapiValue, String> {
    let len = reader.u32()? as usize;
    let bytes = reader.take(len)?;
    reader.align4()?;
    Ok(match kind {
        PT_STRING8 => MapiValue::Text(ansi(bytes, codepage)),
        PT_UNICODE => MapiValue::Text(utf16(bytes)),
        PT_BINARY | PT_OBJECT => MapiValue::Binary(bytes.to_vec()),
        _ => MapiValue::Other,
    })
}

fn is_variable(kind: u16) -> bool {
    matches!(kind, PT_STRING8 | PT_UNICODE | PT_BINARY | PT_OBJECT)
}

/// MAPI özellik bloğunu okur. Okunamayan bir noktada o ana kadarki özellikler ve
/// hata açıklaması döner (tanınmayan türün boyutu bilinemediği için devam edilemez).
pub(crate) fn parse(data: &[u8], codepage: Option<u32>) -> (Vec<MapiProp>, Option<String>) {
    let mut reader = Reader { data, pos: 0 };
    let mut props = Vec::new();
    let result = (|| -> Result<(), String> {
        let count = reader.u32()?;
        for _ in 0..count {
            if reader.done() {
                return Err("özellik sayısı veriden fazla".into());
            }
            let kind = reader.u16()?;
            let id = reader.u16()?;
            if id >= 0x8000 {
                reader.take(16)?; // GUID
                match reader.u32()? {
                    0 => {
                        reader.u32()?;
                    }
                    _ => {
                        let len = reader.u32()? as usize;
                        reader.take(len)?;
                        reader.align4()?;
                    }
                }
            }
            let base = kind & !MV_FLAG;
            if kind & MV_FLAG != 0 {
                let values = reader.u32()?;
                for _ in 0..values {
                    if is_variable(base) {
                        read_variable(&mut reader, base, codepage)?;
                    } else {
                        read_fixed(&mut reader, base)?;
                    }
                }
                continue;
            }
            let value = if is_variable(base) {
                // Tek değerli değişken türler de TNEF'te değer sayısıyla başlar.
                let values = reader.u32()?;
                let mut first = MapiValue::Other;
                for i in 0..values {
                    let value = read_variable(&mut reader, base, codepage)?;
                    if i == 0 {
                        first = value;
                    }
                }
                first
            } else {
                read_fixed(&mut reader, base)?
            };
            props.push(MapiProp { id, value });
        }
        Ok(())
    })();
    (props, result.err())
}

#[cfg(test)]
pub(crate) mod build {
    //! Testler için MAPI özellik bloğu üretici.

    /// (tür, kimlik, değer baytları) listesinden blok.
    pub(crate) fn props(items: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&u32::try_from(items.len()).unwrap_or(0).to_le_bytes());
        for (kind, id, value) in items {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
            if matches!(*kind, 0x001E | 0x001F | 0x0102 | 0x000D) {
                out.extend_from_slice(&1u32.to_le_bytes());
                out.extend_from_slice(&u32::try_from(value.len()).unwrap_or(0).to_le_bytes());
                out.extend_from_slice(value);
                out.resize(out.len().div_ceil(4) * 4, 0);
            } else {
                out.extend_from_slice(value);
            }
        }
        out
    }

    /// UTF-16LE + NUL.
    pub(crate) fn unicode(text: &str) -> Vec<u8> {
        text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_strings_ints_and_named_props() {
        let mut data = build::props(&[
            (PT_UNICODE, 0x3707, build::unicode("rapor_özet.pdf")),
            (PT_LONG, 0x3705, 1u32.to_le_bytes().to_vec()),
            (PT_STRING8, 0x370E, b"application/pdf\0".to_vec()),
        ]);
        // Sona adlandırılmış (id >= 0x8000) bir özellik ekle.
        let count = 4u32.to_le_bytes();
        data[..4].copy_from_slice(&count);
        data.extend_from_slice(&PT_LONG.to_le_bytes());
        data.extend_from_slice(&0x8001u16.to_le_bytes());
        data.extend_from_slice(&[0u8; 16]);
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0x1234u32.to_le_bytes());
        data.extend_from_slice(&7u32.to_le_bytes());

        let (props, error) = parse(&data, None);
        assert_eq!(error, None);
        assert_eq!(props.len(), 4);
        assert_eq!(props[0].value, MapiValue::Text("rapor_özet.pdf".into()));
        assert_eq!(props[1].value, MapiValue::Int(1));
        assert_eq!(props[2].value, MapiValue::Text("application/pdf".into()));
        assert_eq!(props[3], MapiProp { id: 0x8001, value: MapiValue::Int(7) });
    }

    #[test]
    fn truncated_block_returns_partial_and_error() {
        let data = build::props(&[(PT_LONG, 0x3705, 1u32.to_le_bytes().to_vec()), (PT_UNICODE, 0x3707, build::unicode("x"))]);
        let (props, error) = parse(data.get(..data.len() - 6).unwrap_or_default(), None);
        assert_eq!(props.len(), 1);
        assert!(error.is_some());
    }
}
