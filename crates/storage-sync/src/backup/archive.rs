//! Yedek paketinin ikili biçimi (senkron; `spawn_blocking` içinde kullanılır).
//!
//! ```text
//! dosya   := "OLRBAK01" | iterasyon u32 BE | tuz [16] | nonce öneki [8] | mühürlü akış
//! akış    := blob biçimiyle aynı 64 KiB AES-256-GCM parçaları (son parça bayraklı)
//! düz     := kayıt* | 'E'
//! kayıt   := 'F' | ad uzunluğu u16 BE | ad (UTF-8) | boyut u64 BE | içerik
//! ```
//!
//! Anahtar paroladan PBKDF2-HMAC-SHA256 ile türetilir. Başlıktaki herhangi bir
//! değişiklik yanlış anahtar üretir ve ilk parçada yakalanır; kesilmiş veya
//! değiştirilmiş paket son parça bayrağı ve GCM etiketleriyle reddedilir.

use crate::blob::format::{ChunkOpener, ChunkSealer, PREFIX_LEN};
use aws_lc_rs::pbkdf2;
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use zeroize::Zeroizing;

/// Paket imzası ve sürümü.
pub(crate) const MAGIC: &[u8; 8] = b"OLRBAK01";
/// Varsayılan PBKDF2 iterasyonu (OWASP 2023: SHA-256 için 600 000).
pub(crate) const DEFAULT_ITERATIONS: u32 = 600_000;
/// Kabul edilen en düşük iterasyon (bozuk/kötü niyetli başlığa karşı).
const MIN_ITERATIONS: u32 = 10_000;
/// Kabul edilen en yüksek iterasyon (CPU tüketme saldırısına karşı).
const MAX_ITERATIONS: u32 = 10_000_000;
const SALT_LEN: usize = 16;
/// En uzun kayıt adı.
const MAX_NAME: usize = 512;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn derive(passphrase: &str, salt: &[u8; SALT_LEN], iterations: u32) -> io::Result<Zeroizing<[u8; 32]>> {
    let rounds = NonZeroU32::new(iterations).ok_or_else(|| invalid("iterasyon sıfır"))?;
    let mut key = Zeroizing::new([0_u8; 32]);
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, rounds, salt, passphrase.as_bytes(), key.as_mut());
    Ok(key)
}

/// Paket yazıcısı.
pub(crate) struct ArchiveWriter<W: Write> {
    sealer: ChunkSealer<W>,
}

impl<W: Write> ArchiveWriter<W> {
    /// Başlığı yazar ve mühürlü akışı başlatır.
    pub(crate) fn new(mut out: W, passphrase: &str, iterations: u32) -> io::Result<Self> {
        let rng = SystemRandom::new();
        let mut salt = [0_u8; SALT_LEN];
        let mut prefix = [0_u8; PREFIX_LEN];
        rng.fill(&mut salt).map_err(|_| invalid("rastgele tuz üretilemedi"))?;
        rng.fill(&mut prefix).map_err(|_| invalid("rastgele nonce üretilemedi"))?;
        let key = derive(passphrase, &salt, iterations)?;
        out.write_all(MAGIC)?;
        out.write_all(&iterations.to_be_bytes())?;
        out.write_all(&salt)?;
        out.write_all(&prefix)?;
        Ok(Self { sealer: ChunkSealer::new(out, &key, prefix)? })
    }

    /// Kaydı akıştan yazar; `size` bayt okunamazsa hata.
    pub(crate) fn add(&mut self, name: &str, size: u64, mut content: impl Read) -> io::Result<()> {
        let name_bytes = name.as_bytes();
        if name_bytes.is_empty() || name_bytes.len() > MAX_NAME {
            return Err(invalid("kayıt adı geçersiz"));
        }
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| invalid("kayıt adı çok uzun"))?;
        self.sealer.write_all(b"F")?;
        self.sealer.write_all(&name_len.to_be_bytes())?;
        self.sealer.write_all(name_bytes)?;
        self.sealer.write_all(&size.to_be_bytes())?;
        let copied = io::copy(&mut (&mut content).take(size), &mut self.sealer)?;
        if copied != size {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "kayıt içeriği beklenenden kısa"));
        }
        Ok(())
    }

    /// Bitiş işaretini yazar ve akışı kapatır; şifreli bayt sayısını döndürür.
    pub(crate) fn finish(mut self) -> io::Result<(W, u64)> {
        self.sealer.write_all(b"E")?;
        self.sealer.finish()
    }
}

/// Paket okuyucusu.
pub(crate) struct ArchiveReader<R: Read> {
    opener: ChunkOpener<R>,
    done: bool,
}

/// Okunan kaydın başı.
pub(crate) struct EntryHeader {
    pub(crate) name: String,
    pub(crate) size: u64,
}

impl<R: Read> ArchiveReader<R> {
    /// Başlığı okur ve anahtarı türetir.
    pub(crate) fn new(mut input: R, passphrase: &str) -> io::Result<Self> {
        let mut magic = [0_u8; 8];
        input.read_exact(&mut magic).map_err(|_| invalid("yedek paketi değil (kısa dosya)"))?;
        if &magic != MAGIC {
            return Err(invalid("yedek paketi değil veya desteklenmeyen sürüm"));
        }
        let mut iterations = [0_u8; 4];
        input.read_exact(&mut iterations)?;
        let iterations = u32::from_be_bytes(iterations);
        if !(MIN_ITERATIONS..=MAX_ITERATIONS).contains(&iterations) {
            return Err(invalid("yedek başlığındaki PBKDF2 iterasyonu geçersiz"));
        }
        let mut salt = [0_u8; SALT_LEN];
        input.read_exact(&mut salt)?;
        let mut prefix = [0_u8; PREFIX_LEN];
        input.read_exact(&mut prefix)?;
        let key = derive(passphrase, &salt, iterations)?;
        Ok(Self { opener: ChunkOpener::new(input, &key, prefix)?, done: false })
    }

    /// Sıradaki kaydın başı; bitiş işaretinde `None`.
    pub(crate) fn next_entry(&mut self) -> io::Result<Option<EntryHeader>> {
        if self.done {
            return Ok(None);
        }
        let mut tag = [0_u8; 1];
        self.opener.read_exact(&mut tag).map_err(|e| wrong_key(&e))?;
        match tag {
            [b'E'] => {
                // Bitişten sonra veri olmamalı.
                let mut extra = [0_u8; 1];
                if self.opener.read(&mut extra)? != 0 {
                    return Err(invalid("bitiş işaretinden sonra veri var"));
                }
                self.done = true;
                Ok(None)
            }
            [b'F'] => {
                let mut len = [0_u8; 2];
                self.opener.read_exact(&mut len)?;
                let len = usize::from(u16::from_be_bytes(len));
                if len == 0 || len > MAX_NAME {
                    return Err(invalid("kayıt adı geçersiz"));
                }
                let mut name = vec![0_u8; len];
                self.opener.read_exact(&mut name)?;
                let name = String::from_utf8(name).map_err(|_| invalid("kayıt adı UTF-8 değil"))?;
                let mut size = [0_u8; 8];
                self.opener.read_exact(&mut size)?;
                Ok(Some(EntryHeader { name, size: u64::from_be_bytes(size) }))
            }
            _ => Err(invalid("bilinmeyen kayıt türü")),
        }
    }

    /// Geçerli kaydın içeriğini `out`'a kopyalar.
    pub(crate) fn copy_entry(&mut self, size: u64, out: &mut impl Write) -> io::Result<()> {
        let copied = io::copy(&mut (&mut self.opener).take(size), out)?;
        if copied == size { Ok(()) } else { Err(invalid("kayıt içeriği kesik")) }
    }
}

/// İlk parçadaki doğrulama hatası çoğunlukla yanlış paroladır.
fn wrong_key(error: &io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::InvalidData {
        io::Error::new(io::ErrorKind::PermissionDenied, "parola yanlış veya paket bozuk")
    } else {
        io::Error::new(error.kind(), error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(entries: &[(&str, Vec<u8>)]) -> io::Result<Vec<u8>> {
        let mut writer = ArchiveWriter::new(Vec::new(), "parola", MIN_ITERATIONS)?;
        for (name, data) in entries {
            writer.add(name, data.len() as u64, data.as_slice())?;
        }
        Ok(writer.finish()?.0)
    }

    fn unpack(data: &[u8], passphrase: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        let mut reader = ArchiveReader::new(data, passphrase)?;
        let mut out = Vec::new();
        while let Some(entry) = reader.next_entry()? {
            let mut buf = Vec::new();
            reader.copy_entry(entry.size, &mut buf)?;
            out.push((entry.name, buf));
        }
        Ok(out)
    }

    #[test]
    fn roundtrip_wrong_passphrase_and_tampering() -> io::Result<()> {
        let big: Vec<u8> = (0..200_000_u32).map(|i| (i % 253) as u8).collect();
        let packed = pack(&[("manifest.json", b"{}".to_vec()), ("blobs/ab", big.clone()), ("bos", Vec::new())])?;
        let entries = unpack(&packed, "parola")?;
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].1, big);
        assert!(!packed.windows(13).any(|w| w == b"manifest.json"), "adlar şifreli olmalı");

        let wrong = unpack(&packed, "yanlis").err().map(|e| e.kind());
        assert_eq!(wrong, Some(io::ErrorKind::PermissionDenied));
        let mut tampered = packed.clone();
        let last = tampered.len() - 3;
        tampered[last] ^= 1;
        assert!(unpack(&tampered, "parola").is_err());
        assert!(unpack(&packed[..packed.len() - 20], "parola").is_err());
        let mut header = packed.clone();
        header[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(unpack(&header, "parola").is_err());
        Ok(())
    }
}
