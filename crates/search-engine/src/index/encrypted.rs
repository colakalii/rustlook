//! Şifreli tantivy dizini.
//!
//! [`EncryptedDirectory`] başka bir [`Directory`]'yi (diskte [`MmapDirectory`])
//! sarar; içine yazılan her dosya AES-256-GCM ile parça parça şifrelenir. Böylece
//! e-posta metninin indeksteki kopyası da SQLite (SQLCipher) ve blob deposu gibi
//! diskte şifreli durur.
//!
//! Dosya biçimi:
//!
//! ```text
//! "ORSI" | sürüm (1) | nonce öneki (8 rastgele bayt) | parça_0 | … | parça_n
//! parça_i = AES-256-GCM(düz metin ≤ 16 KiB, nonce = önek ‖ i (BE u32),
//!                       aad = dosya adı ‖ i ‖ son-parça-bayrağı) ‖ etiket (16)
//! ```
//!
//! Son parça her zaman vardır (boş olabilir) ve AAD'sinde “son” bayrağı taşır:
//! dosyanın sonundan kesilmesi, parçaların yer değiştirmesi veya dosyaların
//! birbirinin adına kopyalanması şifre çözmede yakalanır. Rastgele erişim
//! okumaları yalnızca gereken parçaları çözer; son çözülen parçalar dosya başına
//! küçük bir önbellekte tutulur.
//!
//! [`MmapDirectory`]: tantivy::directory::MmapDirectory

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use hmac::{Hmac, KeyInit, Mac};
use rustlook_core::ids::AccountId;
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use sha2::Sha256;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tantivy::HasLen;
use tantivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use tantivy::directory::{
    AntiCallToken, Directory, DirectoryLock, FileHandle, Lock, OwnedBytes, TerminatingWrite, WatchCallback,
    WatchHandle, WritePtr,
};
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"ORSI";
const VERSION: u8 = 1;
const PREFIX_LEN: usize = 8;
const HEADER_LEN: usize = MAGIC.len() + 1 + PREFIX_LEN;
/// Parça başına düz metin boyutu.
const CHUNK: usize = 16 * 1024;
const TAG_LEN: usize = 16;
const SEALED_CHUNK: usize = CHUNK + TAG_LEN;
/// Dosya tanıtıcısı başına önbellekte tutulan çözülmüş parça sayısı (≈1 MiB).
const CACHE_CHUNKS: usize = 64;

type HmacSha256 = Hmac<Sha256>;

/// İndeks şifreleme ana anahtarı (32 bayt). Hesap anahtarları bundan türetilir.
pub struct IndexKey(Zeroizing<[u8; 32]>);

impl IndexKey {
    /// Ham anahtardan.
    #[must_use]
    pub fn new(key: [u8; 32]) -> Self {
        Self(Zeroizing::new(key))
    }

    /// SQLCipher veritabanı anahtarından türetir (HMAC-SHA-256, ayrı etiketle).
    /// Böylece kasada yeni bir sır tutmak gerekmez ve veritabanı anahtarıyla
    /// aynı ömrü paylaşır; iki anahtar birbirinden hesaplanamaz.
    ///
    /// # Errors
    /// Anahtar boşsa [`DomainError::Crypto`].
    pub fn from_database_key(database_key: &Secret) -> DomainResult<Self> {
        if database_key.expose().is_empty() {
            return Err(DomainError::Crypto("boş veritabanı anahtarı".into()));
        }
        Ok(Self::new(hmac(database_key.expose(), &[b"outlookrs/search-index/v1"])?))
    }

    /// Hesaba özel anahtar: bir hesabın dosyaları başka hesabın dizinine
    /// kopyalanırsa çözülemez.
    ///
    /// # Errors
    /// HMAC başlatılamazsa (pratikte olmaz).
    pub fn for_account(&self, account_id: AccountId) -> DomainResult<Self> {
        Ok(Self::new(hmac(self.0.as_slice(), &[b"account", account_id.as_uuid().as_bytes()])?))
    }
}

impl std::fmt::Debug for IndexKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IndexKey(<gizli>)")
    }
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> DomainResult<[u8; 32]> {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key).map_err(|e| DomainError::Crypto(e.to_string()))?;
    for part in parts {
        mac.update(part);
    }
    let mut out = [0_u8; 32];
    out.copy_from_slice(&mac.finalize().into_bytes());
    Ok(out)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[derive(Clone)]
struct Cipher {
    key: Arc<LessSafeKey>,
}

impl Cipher {
    fn new(key: &IndexKey) -> io::Result<Self> {
        let unbound = UnboundKey::new(&AES_256_GCM, key.0.as_slice()).map_err(|_| invalid("geçersiz indeks anahtarı"))?;
        Ok(Self { key: Arc::new(LessSafeKey::new(unbound)) })
    }

    fn nonce(prefix: &[u8; PREFIX_LEN], index: u32) -> Nonce {
        let mut bytes = [0_u8; NONCE_LEN];
        bytes[..PREFIX_LEN].copy_from_slice(prefix);
        bytes[PREFIX_LEN..].copy_from_slice(&index.to_be_bytes());
        Nonce::assume_unique_for_key(bytes)
    }

    fn aad(name: &[u8], index: u32, last: bool) -> Vec<u8> {
        let mut aad = Vec::with_capacity(name.len() + 5);
        aad.extend_from_slice(name);
        aad.extend_from_slice(&index.to_be_bytes());
        aad.push(u8::from(last));
        aad
    }

    fn seal(&self, name: &[u8], prefix: &[u8; PREFIX_LEN], index: u32, last: bool, data: &mut Vec<u8>) -> io::Result<()> {
        self.key
            .seal_in_place_append_tag(Self::nonce(prefix, index), Aad::from(Self::aad(name, index, last)), data)
            .map_err(|_| invalid("indeks parçası şifrelenemedi"))
    }

    fn open(&self, name: &[u8], prefix: &[u8; PREFIX_LEN], index: u32, last: bool, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let mut data = sealed.to_vec();
        let len = self
            .key
            .open_in_place(Self::nonce(prefix, index), Aad::from(Self::aad(name, index, last)), &mut data)
            .map_err(|_| invalid("indeks parçası doğrulanamadı (yanlış anahtar veya bozuk dosya)"))?
            .len();
        data.truncate(len);
        Ok(data)
    }
}

fn file_name(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

fn random_prefix() -> io::Result<[u8; PREFIX_LEN]> {
    let mut prefix = [0_u8; PREFIX_LEN];
    aws_lc_rs::rand::fill(&mut prefix).map_err(|_| io::Error::other("rastgele nonce üretilemedi"))?;
    Ok(prefix)
}

/// Şifreleyerek yazan akış.
struct SealingWriter<W: Write> {
    inner: Option<W>,
    cipher: Cipher,
    name: Vec<u8>,
    prefix: [u8; PREFIX_LEN],
    index: u32,
    buffer: Vec<u8>,
}

impl<W: Write> SealingWriter<W> {
    fn new(mut inner: W, cipher: Cipher, name: Vec<u8>) -> io::Result<Self> {
        let prefix = random_prefix()?;
        inner.write_all(MAGIC)?;
        inner.write_all(&[VERSION])?;
        inner.write_all(&prefix)?;
        Ok(Self { inner: Some(inner), cipher, name, prefix, index: 0, buffer: Vec::with_capacity(SEALED_CHUNK) })
    }

    fn emit(&mut self, mut chunk: Vec<u8>, last: bool) -> io::Result<()> {
        self.cipher.seal(&self.name, &self.prefix, self.index, last, &mut chunk)?;
        self.index = self.index.checked_add(1).ok_or_else(|| invalid("indeks dosyası çok büyük"))?;
        self.inner.as_mut().ok_or_else(|| io::Error::other("yazıcı kapandı"))?.write_all(&chunk)
    }

    /// Kalan veriyi son parça olarak yazar ve iç akışı döndürür.
    fn finish(&mut self) -> io::Result<W> {
        let rest = std::mem::take(&mut self.buffer);
        self.emit(rest, true)?;
        self.inner.take().ok_or_else(|| io::Error::other("yazıcı zaten kapandı"))
    }
}

impl<W: Write> Write for SealingWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        // Tam bir parça ancak ardından veri geldiğinde yazılır; böylece dosyanın
        // son parçası (boş olsa bile) her zaman `finish` tarafından “son”
        // işaretiyle yazılır.
        while self.buffer.len() > CHUNK {
            let rest = self.buffer.split_off(CHUNK);
            let chunk = std::mem::replace(&mut self.buffer, rest);
            self.emit(chunk, false)?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // Yarım parça şifrelenemez; yalnız iç akış boşaltılır.
        match self.inner.as_mut() {
            Some(inner) => inner.flush(),
            None => Ok(()),
        }
    }
}

struct TerminatingSealer(SealingWriter<WritePtr>);

impl Write for TerminatingSealer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl TerminatingWrite for TerminatingSealer {
    fn terminate_ref(&mut self, token: AntiCallToken) -> io::Result<()> {
        let mut inner = self.0.finish()?;
        inner.terminate_ref(token)
    }
}

/// Şifreli dosyanın düzeni.
#[derive(Debug, Clone, Copy)]
struct Layout {
    chunks: usize,
    plain_len: usize,
}

impl Layout {
    fn of(sealed_len: usize) -> io::Result<Self> {
        let body = sealed_len.checked_sub(HEADER_LEN).ok_or_else(|| invalid("indeks dosyası başlığı eksik"))?;
        if body < TAG_LEN {
            return Err(invalid("indeks dosyası kesilmiş"));
        }
        let chunks = body.div_ceil(SEALED_CHUNK);
        let plain_len = body - chunks * TAG_LEN;
        Ok(Self { chunks, plain_len })
    }

    fn sealed_range(&self, index: usize, sealed_len: usize) -> Range<usize> {
        let start = HEADER_LEN + index * SEALED_CHUNK;
        start..(start + SEALED_CHUNK).min(sealed_len)
    }
}

fn read_header(bytes: &[u8]) -> io::Result<[u8; PREFIX_LEN]> {
    let header = bytes.get(..HEADER_LEN).ok_or_else(|| invalid("indeks dosyası başlığı eksik"))?;
    if header.get(..MAGIC.len()) != Some(MAGIC.as_slice()) {
        return Err(invalid("şifreli indeks dosyası değil"));
    }
    if header.get(MAGIC.len()) != Some(&VERSION) {
        return Err(invalid("desteklenmeyen şifreli indeks sürümü"));
    }
    let mut prefix = [0_u8; PREFIX_LEN];
    prefix.copy_from_slice(header.get(MAGIC.len() + 1..).ok_or_else(|| invalid("başlık"))?);
    Ok(prefix)
}

/// Şifreli dosyayı rastgele erişimle okuyan tanıtıcı.
struct DecryptingHandle {
    sealed: OwnedBytes,
    cipher: Cipher,
    name: Vec<u8>,
    prefix: [u8; PREFIX_LEN],
    layout: Layout,
    cache: Mutex<VecDeque<(usize, Arc<Vec<u8>>)>>,
}

impl std::fmt::Debug for DecryptingHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecryptingHandle").field("plain_len", &self.layout.plain_len).finish_non_exhaustive()
    }
}

impl DecryptingHandle {
    fn new(sealed: OwnedBytes, cipher: Cipher, name: Vec<u8>) -> io::Result<Self> {
        let prefix = read_header(sealed.as_slice())?;
        let layout = Layout::of(sealed.len())?;
        Ok(Self { sealed, cipher, name, prefix, layout, cache: Mutex::new(VecDeque::with_capacity(CACHE_CHUNKS)) })
    }

    fn chunk(&self, index: usize) -> io::Result<Arc<Vec<u8>>> {
        if let Ok(cache) = self.cache.lock()
            && let Some((_, data)) = cache.iter().find(|(i, _)| *i == index)
        {
            return Ok(Arc::clone(data));
        }
        let range = self.layout.sealed_range(index, self.sealed.len());
        let sealed = self.sealed.as_slice().get(range).ok_or_else(|| invalid("indeks parçası sınır dışı"))?;
        let last = index + 1 == self.layout.chunks;
        let counter = u32::try_from(index).map_err(|_| invalid("indeks dosyası çok büyük"))?;
        let data = Arc::new(self.cipher.open(&self.name, &self.prefix, counter, last, sealed)?);
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() >= CACHE_CHUNKS {
                cache.pop_front();
            }
            cache.push_back((index, Arc::clone(&data)));
        }
        Ok(data)
    }

    fn read(&self, range: Range<usize>) -> io::Result<Vec<u8>> {
        if range.start > range.end || range.end > self.layout.plain_len {
            return Err(invalid("indeks okuma aralığı geçersiz"));
        }
        let mut out = Vec::with_capacity(range.len());
        let mut position = range.start;
        while position < range.end {
            let index = position / CHUNK;
            let chunk = self.chunk(index)?;
            let offset = position - index * CHUNK;
            let take = (range.end - position).min(chunk.len().saturating_sub(offset));
            if take == 0 {
                return Err(invalid("indeks parçası beklenenden kısa"));
            }
            out.extend_from_slice(chunk.get(offset..offset + take).ok_or_else(|| invalid("parça sınırı"))?);
            position += take;
        }
        Ok(out)
    }
}

impl HasLen for DecryptingHandle {
    fn len(&self) -> usize {
        self.layout.plain_len
    }
}

impl FileHandle for DecryptingHandle {
    fn read_bytes(&self, range: Range<usize>) -> io::Result<OwnedBytes> {
        self.read(range).map(OwnedBytes::new)
    }
}

/// Başka bir dizini saran şifreli tantivy dizini.
#[derive(Clone)]
pub struct EncryptedDirectory {
    inner: Box<dyn Directory>,
    cipher: Cipher,
}

impl std::fmt::Debug for EncryptedDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedDirectory").field("inner", &self.inner).finish_non_exhaustive()
    }
}

impl EncryptedDirectory {
    /// `inner` içine şifreli yazan dizin.
    ///
    /// # Errors
    /// Anahtar AES-256-GCM için kullanılamazsa.
    pub fn new(inner: Box<dyn Directory>, key: &IndexKey) -> DomainResult<Self> {
        let cipher = Cipher::new(key).map_err(|e| DomainError::Crypto(e.to_string()))?;
        Ok(Self { inner, cipher })
    }

    fn seal_all(&self, path: &Path, data: &[u8]) -> io::Result<Vec<u8>> {
        let mut writer = SealingWriter::new(Vec::with_capacity(data.len() + HEADER_LEN + TAG_LEN), self.cipher.clone(), file_name(path))?;
        writer.write_all(data)?;
        writer.finish()
    }
}

impl Directory for EncryptedDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        let wrap = |e: io::Error| OpenReadError::wrap_io_error(e, path.to_path_buf());
        let sealed = self.inner.open_read(path)?.read_bytes().map_err(wrap)?;
        let handle = DecryptingHandle::new(sealed, self.cipher.clone(), file_name(path)).map_err(wrap)?;
        Ok(Arc::new(handle))
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.inner.delete(path)
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(path)
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        let inner = self.inner.open_write(path)?;
        let sealer = SealingWriter::new(inner, self.cipher.clone(), file_name(path))
            .map_err(|e| OpenWriteError::wrap_io_error(e, path.to_path_buf()))?;
        Ok(io::BufWriter::with_capacity(CHUNK, Box::new(TerminatingSealer(sealer))))
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        let sealed = self.inner.atomic_read(path)?;
        let wrap = |e: io::Error| OpenReadError::wrap_io_error(e, PathBuf::from(path));
        let handle = DecryptingHandle::new(OwnedBytes::new(sealed), self.cipher.clone(), file_name(path)).map_err(wrap)?;
        handle.read(0..handle.layout.plain_len).map_err(wrap)
    }

    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let sealed = self.seal_all(path, data)?;
        self.inner.atomic_write(path, &sealed)
    }

    fn sync_directory(&self) -> io::Result<()> {
        self.inner.sync_directory()
    }

    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        self.inner.acquire_lock(lock)
    }

    fn watch(&self, watch_callback: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.inner.watch(watch_callback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tantivy::directory::RamDirectory;

    fn dir(key: u8) -> (RamDirectory, EncryptedDirectory) {
        let ram = RamDirectory::create();
        let enc = EncryptedDirectory::new(Box::new(ram.clone()), &IndexKey::new([key; 32])).unwrap();
        (ram, enc)
    }

    fn write(dir: &EncryptedDirectory, path: &str, data: &[u8]) {
        let mut w = dir.open_write(Path::new(path)).unwrap();
        // Parça sınırlarını zorlamak için düzensiz parçalarla yaz.
        for piece in data.chunks(7_001) {
            w.write_all(piece).unwrap();
        }
        w.terminate().unwrap();
    }

    #[test]
    fn round_trip_all_sizes_and_random_ranges() {
        let (ram, enc) = dir(1);
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK, 3 * CHUNK + 17] {
            let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
            let name = format!("f{size}");
            write(&enc, &name, &data);
            let raw = ram.open_read(Path::new(&name)).unwrap().read_bytes().unwrap();
            assert!(size < 64 || !raw.as_slice().windows(64).any(|w| data.windows(64).next() == Some(w)), "düz metin sızdı");
            let slice = enc.open_read(Path::new(&name)).unwrap();
            assert_eq!(slice.len(), size);
            assert_eq!(slice.read_bytes().unwrap().as_slice(), data.as_slice(), "boyut {size}");
            if size > 10 {
                let mid = size / 2;
                let r = (mid - 5)..(mid + 5).min(size);
                assert_eq!(slice.read_bytes_slice(r.clone()).unwrap().as_slice(), &data[r]);
            }
        }
    }

    #[test]
    fn atomic_files_round_trip_and_are_encrypted() {
        let (ram, enc) = dir(2);
        enc.atomic_write(Path::new("meta.json"), b"{\"segments\":[]}").unwrap();
        assert_eq!(enc.atomic_read(Path::new("meta.json")).unwrap(), b"{\"segments\":[]}");
        let raw = ram.atomic_read(Path::new("meta.json")).unwrap();
        assert!(!raw.windows(8).any(|w| w == b"segments"));
    }

    #[test]
    fn wrong_key_truncation_and_renaming_are_detected() {
        let (ram, enc) = dir(3);
        let data = vec![7_u8; 2 * CHUNK + 100];
        write(&enc, "a", &data);

        let other = EncryptedDirectory::new(Box::new(ram.clone()), &IndexKey::new([4; 32])).unwrap();
        assert!(other.open_read(Path::new("a")).unwrap().read_bytes().is_err(), "yanlış anahtar");

        let raw = ram.open_read(Path::new("a")).unwrap().read_bytes().unwrap();
        let cut = raw.as_slice()[..HEADER_LEN + 2 * SEALED_CHUNK].to_vec();
        let mut w = ram.open_write(Path::new("cut")).unwrap();
        w.write_all(&cut).unwrap();
        w.terminate().unwrap();
        assert!(enc.open_read(Path::new("cut")).unwrap().read_bytes().is_err(), "kesilmiş dosya");

        let mut w = ram.open_write(Path::new("b")).unwrap();
        w.write_all(raw.as_slice()).unwrap();
        w.terminate().unwrap();
        assert!(enc.open_read(Path::new("b")).unwrap().read_bytes().is_err(), "başka adla kopya");
    }

    #[test]
    fn account_keys_differ() {
        let master = IndexKey::from_database_key(&Secret::new(vec![9; 32])).unwrap();
        let a = master.for_account(AccountId::new()).unwrap();
        let b = master.for_account(AccountId::new()).unwrap();
        assert_ne!(*a.0, *b.0);
        assert!(IndexKey::from_database_key(&Secret::new(Vec::new())).is_err());
    }
}
