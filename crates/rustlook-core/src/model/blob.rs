//! İçerik adreslenebilir blob referansları.

use crate::DomainError;
use std::fmt;

/// Blob içerik anahtarı: düz metnin HMAC-SHA-256 özeti (32 bayt).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlobHash([u8; 32]);

impl BlobHash {
    /// Ham baytlardan oluşturur.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Dilimden oluşturur.
    ///
    /// # Errors
    /// Dilim 32 bayt değilse [`DomainError::Integrity`].
    pub fn from_slice(bytes: &[u8]) -> Result<Self, DomainError> {
        <[u8; 32]>::try_from(bytes)
            .map(Self)
            .map_err(|_| DomainError::Integrity(format!("blob özeti 32 bayt olmalı, {} geldi", bytes.len())))
    }

    /// Ham baytlar.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Küçük harfli onaltılık gösterim (dosya adı).
    #[must_use]
    pub fn to_hex(&self) -> String {
        hex_lower(&self.0)
    }

    /// Onaltılık gösterimden çözer (büyük/küçük harf duyarsız).
    ///
    /// # Errors
    /// Uzunluk 64 değilse veya geçersiz karakter varsa [`DomainError::Integrity`].
    pub fn from_hex(text: &str) -> Result<Self, DomainError> {
        let bytes = text.as_bytes();
        if bytes.len() != 64 {
            return Err(DomainError::Integrity(format!("blob özeti 64 hex karakter olmalı, {} geldi", bytes.len())));
        }
        let mut out = [0_u8; 32];
        let (pairs, _) = bytes.as_chunks::<2>();
        for (slot, [high, low]) in out.iter_mut().zip(pairs) {
            *slot = (hex_value(*high)? << 4) | hex_value(*low)?;
        }
        Ok(Self(out))
    }
}

fn hex_value(digit: u8) -> Result<u8, DomainError> {
    match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        b'A'..=b'F' => Ok(digit - b'A' + 10),
        _ => Err(DomainError::Integrity("blob özetinde geçersiz hex karakteri".into())),
    }
}

impl serde::Serialize for BlobHash {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> serde::Deserialize<'de> for BlobHash {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        Self::from_hex(&text).map_err(serde::de::Error::custom)
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        for nibble in [byte >> 4, byte & 0x0f] {
            if let Some(digit) = DIGITS.get(usize::from(nibble)) {
                out.push(char::from(*digit));
            }
        }
    }
    out
}

impl fmt::Debug for BlobHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlobHash({})", self.to_hex())
    }
}

impl fmt::Display for BlobHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Diske yazılmış bir blob'un üstverisi (`blobs` satırı).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRef {
    /// İçerik anahtarı.
    pub hash: BlobHash,
    /// Düz metin boyutu (bayt).
    pub size_plain: u64,
    /// Diskteki (sıkıştırılmış + şifreli) boyut.
    pub size_stored: u64,
    /// Şifreleme anahtarının kimliği.
    pub key_id: String,
    /// İsteğe bağlı MIME tipi.
    pub mime_type: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip() -> Result<(), DomainError> {
        let mut bytes = [0u8; 32];
        bytes[0] = 0xab;
        bytes[31] = 0x0f;
        let hash = BlobHash::from_slice(&bytes)?;
        let hex = hash.to_hex();
        assert_eq!(hex.len(), 64);
        assert!(hex.starts_with("ab00"));
        assert!(hex.ends_with("0f"));
        assert_eq!(BlobHash::from_hex(&hex)?, hash);
        assert_eq!(BlobHash::from_hex(&hex.to_uppercase())?, hash);
        assert!(BlobHash::from_hex("zz").is_err());
        let json = serde_json::to_string(&hash).map_err(|e| DomainError::Integrity(e.to_string()))?;
        let back: BlobHash = serde_json::from_str(&json).map_err(|e| DomainError::Integrity(e.to_string()))?;
        assert_eq!(back, hash);
        Ok(())
    }
}
