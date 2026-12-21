//! Blob dosya biçimi: başlık ve parçalı AEAD akışları (senkron, `spawn_blocking` içinde kullanılır).

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use std::io::{self, Read, Write};

/// Dosya imzası.
pub(crate) const MAGIC: &[u8; 4] = b"OLRB";
/// Biçim sürümü.
pub(crate) const VERSION: u8 = 1;
/// Düz metin parça boyutu.
pub(crate) const CHUNK_SIZE: usize = 64 * 1024;
/// AES-GCM etiket boyutu.
const TAG_LEN: usize = 16;
/// Nonce'un blob başına rastgele kısmı.
pub(crate) const PREFIX_LEN: usize = 8;

/// Dosya başlığı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) key_id: String,
    pub(crate) nonce_prefix: [u8; PREFIX_LEN],
}

impl Header {
    /// Başlığı yazar, yazılan bayt sayısını döndürür.
    pub(crate) fn write_to(&self, out: &mut impl Write) -> io::Result<u64> {
        let key_id = self.key_id.as_bytes();
        let key_len = u8::try_from(key_id.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "key_id 255 baytı aşıyor"))?;
        out.write_all(MAGIC)?;
        out.write_all(&[VERSION, key_len])?;
        out.write_all(key_id)?;
        out.write_all(&self.nonce_prefix)?;
        Ok((MAGIC.len() + 2 + key_id.len() + PREFIX_LEN) as u64)
    }

    /// Başlığı okur ve doğrular.
    pub(crate) fn read_from(input: &mut impl Read) -> io::Result<Self> {
        let mut magic = [0u8; 4];
        input.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(invalid("blob imzası geçersiz"));
        }
        let mut meta = [0u8; 2];
        input.read_exact(&mut meta)?;
        let [version, key_len] = meta;
        if version != VERSION {
            return Err(invalid("desteklenmeyen blob sürümü"));
        }
        let mut key_id = vec![0u8; usize::from(key_len)];
        input.read_exact(&mut key_id)?;
        let key_id = String::from_utf8(key_id).map_err(|_| invalid("key_id UTF-8 değil"))?;
        let mut nonce_prefix = [0u8; PREFIX_LEN];
        input.read_exact(&mut nonce_prefix)?;
        Ok(Self { key_id, nonce_prefix })
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn aead_key(key: &[u8; 32]) -> io::Result<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| invalid("AES-256-GCM anahtarı oluşturulamadı"))
}

fn nonce_for(prefix: &[u8; PREFIX_LEN], counter: u32) -> Nonce {
    let mut bytes = [0u8; NONCE_LEN];
    let (head, tail) = bytes.split_at_mut(PREFIX_LEN);
    head.copy_from_slice(prefix);
    tail.copy_from_slice(&counter.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

fn aad_for(counter: u32, last: bool) -> [u8; 5] {
    let [a, b, c, d] = counter.to_be_bytes();
    [a, b, c, d, u8::from(last)]
}

/// Düz metni 64 KiB parçalara bölüp her birini AES-256-GCM ile mühürleyen yazıcı.
///
/// Son parçayı ancak `finish` çağrıldığında bilir: bu yüzden her zaman bir parça
/// geriden gelir ve `CHUNK_SIZE`'ı *aşan* veri biriktiğinde bir parça yazar.
pub(crate) struct ChunkSealer<W: Write> {
    inner: W,
    key: LessSafeKey,
    prefix: [u8; PREFIX_LEN],
    counter: u32,
    pending: Vec<u8>,
    written: u64,
}

impl<W: Write> ChunkSealer<W> {
    pub(crate) fn new(inner: W, key: &[u8; 32], prefix: [u8; PREFIX_LEN]) -> io::Result<Self> {
        Ok(Self {
            inner,
            key: aead_key(key)?,
            prefix,
            counter: 0,
            pending: Vec::with_capacity(CHUNK_SIZE + TAG_LEN),
            written: 0,
        })
    }

    fn seal(&mut self, mut data: Vec<u8>, last: bool) -> io::Result<()> {
        let nonce = nonce_for(&self.prefix, self.counter);
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(aad_for(self.counter, last)), &mut data)
            .map_err(|_| invalid("parça şifrelenemedi"))?;
        let len = u32::try_from(data.len()).map_err(|_| invalid("parça çok büyük"))?;
        self.inner.write_all(&len.to_be_bytes())?;
        self.inner.write_all(&data)?;
        self.written += 4 + u64::from(len);
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| invalid("parça sayacı taştı"))?;
        Ok(())
    }

    /// Kalan veriyi son parça olarak mühürler; iç yazıcıyı ve yazılan şifreli bayt sayısını döndürür.
    pub(crate) fn finish(mut self) -> io::Result<(W, u64)> {
        let last = std::mem::take(&mut self.pending);
        self.seal(last, true)?;
        self.inner.flush()?;
        Ok((self.inner, self.written))
    }
}

impl<W: Write> Write for ChunkSealer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while self.pending.len() > CHUNK_SIZE {
            let rest = self.pending.split_off(CHUNK_SIZE);
            let chunk = std::mem::replace(&mut self.pending, rest);
            self.seal(chunk, false)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// [`ChunkSealer`]'ın tersi: parçaları doğrulayıp çözerek düz metin üretir.
///
/// Bir parçanın son olup olmadığı, ardından gelen uzunluk alanı okunarak (EOF)
/// belirlenir; son parça bayrağı AAD'de doğrulandığı için kesilmiş dosya yakalanır.
pub(crate) struct ChunkOpener<R: Read> {
    inner: R,
    key: LessSafeKey,
    prefix: [u8; PREFIX_LEN],
    counter: u32,
    next_len: Option<u32>,
    plain: Vec<u8>,
    pos: usize,
    finished: bool,
}

impl<R: Read> ChunkOpener<R> {
    pub(crate) fn new(mut inner: R, key: &[u8; 32], prefix: [u8; PREFIX_LEN]) -> io::Result<Self> {
        let next_len = read_len(&mut inner)?;
        if next_len.is_none() {
            return Err(invalid("blob boş: son parça yok"));
        }
        Ok(Self {
            inner,
            key: aead_key(key)?,
            prefix,
            counter: 0,
            next_len,
            plain: Vec::new(),
            pos: 0,
            finished: false,
        })
    }

    fn open_next(&mut self) -> io::Result<()> {
        let Some(len) = self.next_len.take() else {
            self.finished = true;
            return Ok(());
        };
        let len = usize::try_from(len).map_err(|_| invalid("parça uzunluğu geçersiz"))?;
        if !(TAG_LEN..=CHUNK_SIZE + TAG_LEN).contains(&len) {
            return Err(invalid("parça uzunluğu sınır dışında"));
        }
        let mut data = vec![0u8; len];
        self.inner.read_exact(&mut data)?;
        self.next_len = read_len(&mut self.inner)?;
        let last = self.next_len.is_none();
        let nonce = nonce_for(&self.prefix, self.counter);
        let plain_len = self
            .key
            .open_in_place(nonce, Aad::from(aad_for(self.counter, last)), &mut data)
            .map_err(|_| invalid("parça doğrulanamadı (bozulma, kesilme veya yanlış anahtar)"))?
            .len();
        data.truncate(plain_len);
        self.plain = data;
        self.pos = 0;
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| invalid("parça sayacı taştı"))?;
        if last {
            self.finished = true;
        }
        Ok(())
    }
}

impl<R: Read> Read for ChunkOpener<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(available) = self.plain.get(self.pos..).filter(|rest| !rest.is_empty()) {
                let n = available.len().min(out.len());
                if let (Some(dst), Some(src)) = (out.get_mut(..n), available.get(..n)) {
                    dst.copy_from_slice(src);
                }
                self.pos += n;
                return Ok(n);
            }
            if self.finished {
                return Ok(0);
            }
            self.open_next()?;
        }
    }
}

/// 4 baytlık uzunluk alanını okur. Hiç bayt yoksa `None` (EOF), yarımsa hata.
fn read_len(input: &mut impl Read) -> io::Result<Option<u32>> {
    let mut buf = [0u8; 4];
    let mut filled = 0;
    while filled < buf.len() {
        let Some(slot) = buf.get_mut(filled..) else { break };
        match input.read(slot) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(invalid("parça başlığı kesilmiş")),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Some(u32::from_be_bytes(buf)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const KEY: [u8; 32] = [3; 32];
    const PREFIX: [u8; PREFIX_LEN] = [1, 2, 3, 4, 5, 6, 7, 8];

    fn seal(data: &[u8]) -> io::Result<Vec<u8>> {
        let mut sealer = ChunkSealer::new(Vec::new(), &KEY, PREFIX)?;
        sealer.write_all(data)?;
        Ok(sealer.finish()?.0)
    }

    fn open(data: &[u8]) -> io::Result<Vec<u8>> {
        let mut opener = ChunkOpener::new(Cursor::new(data), &KEY, PREFIX)?;
        let mut out = Vec::new();
        opener.read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn roundtrip_across_chunk_boundaries() -> io::Result<()> {
        for size in [0, 1, CHUNK_SIZE - 1, CHUNK_SIZE, CHUNK_SIZE + 1, 3 * CHUNK_SIZE + 17] {
            let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            assert_eq!(open(&seal(&data)?)?, data, "boyut {size}");
        }
        Ok(())
    }

    #[test]
    fn detects_truncation_and_tampering() -> io::Result<()> {
        let data = vec![42u8; 2 * CHUNK_SIZE + 5];
        let sealed = seal(&data)?;
        // Son parçayı tamamen kesmek: önceki parça "son değil" diye mühürlendiği için reddedilir.
        let first_two = 2 * (4 + CHUNK_SIZE + TAG_LEN);
        assert!(open(&sealed[..first_two]).is_err());
        // Tek bit değiştirmek.
        let mut tampered = sealed.clone();
        tampered[10] ^= 1;
        assert!(open(&tampered).is_err());
        Ok(())
    }

    #[test]
    fn header_roundtrip() -> io::Result<()> {
        let header = Header { key_id: "k1".into(), nonce_prefix: PREFIX };
        let mut buf = Vec::new();
        let written = header.write_to(&mut buf)?;
        assert_eq!(written as usize, buf.len());
        assert_eq!(Header::read_from(&mut Cursor::new(buf))?, header);
        Ok(())
    }
}
