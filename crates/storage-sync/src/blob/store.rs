//! Blob deposu: asenkron API, senkron (`spawn_blocking`) iş hattı.

use super::format::{ChunkOpener, ChunkSealer, Header, PREFIX_LEN};
use crate::error::{db_err, join_err};
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use rustlook_core::model::{BlobHash, BlobRef};
use rustlook_core::ports::{BlobKey, KeyProvider};
use rustlook_core::{DomainError, DomainResult};
use sha2::Sha256;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::{StreamReader, SyncIoBridge};

type HmacSha256 = Hmac<Sha256>;

/// Okuma tamponu ve akış parçası boyutu.
const IO_BUF: usize = 64 * 1024;
/// Okuyucu ile `spawn_blocking` arasındaki en fazla parça (backpressure).
const STREAM_DEPTH: usize = 4;
/// Küçük blob'ların tutulduğu tek dosyalık paket veritabanı (`blobs/` altında).
pub const PACK_FILE: &str = "pack.sqlite";
/// Varsayılan paket sınırı: şifreli ve sıkıştırılmış hâli bu boyuta kadar olan
/// blob'lar ayrı dosya yerine paket veritabanında tutulur.
pub const DEFAULT_INLINE_MAX: u64 = 1024 * 1024;

/// Şifresi çözülmüş blob içeriğini akış olarak veren okuyucu.
///
/// Bozulma veya kesilme tespit edilirse akış `io::ErrorKind::InvalidData` ile biter.
pub type BlobReader = StreamReader<ReceiverStream<io::Result<Bytes>>, Bytes>;

/// İçerik adreslenebilir, şifreli, sıkıştırılmış blob deposu.
///
/// Küçük blob'lar (şifreli hâli [`DEFAULT_INLINE_MAX`]'a kadar; e-posta
/// gövdelerinin ve ham iletilerin çoğu) tek bir SQLite dosyasında
/// ([`PACK_FILE`]) tutulur; yalnız büyükler `objects/` altında ayrı dosyadır.
/// Paketteki baytlar dosya biçimiyle aynıdır (zaten şifreli ve doğrulanır).
pub struct BlobStore {
    objects_dir: PathBuf,
    tmp_dir: PathBuf,
    keys: Arc<dyn KeyProvider>,
    zstd_level: i32,
    inline_max: u64,
    pack: SqlitePool,
}

/// Blob'un saklandığı yer (yedekleme için ham, şifreli baytlar).
#[derive(Debug)]
pub enum StoredBlob {
    /// Paket veritabanındaki baytlar.
    Packed(Vec<u8>),
    /// Ayrı dosya.
    File(PathBuf),
}

/// Yazımın sonucu: bellekte kaldıysa pakete girecek baytlar.
enum Staged {
    Inline(Vec<u8>),
    Placed,
}

/// Sınıra kadar bellekte biriktiren, aşınca geçici dosyaya geçen yazıcı.
enum Spool {
    Memory { data: Vec<u8>, limit: u64, tmp_path: PathBuf },
    File(BufWriter<File>),
    Poisoned,
}

impl Write for Spool {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Self::Memory { data, limit, .. } = self {
            if (data.len() + buf.len()) as u64 <= *limit {
                data.extend_from_slice(buf);
                return Ok(buf.len());
            }
            if let Self::Memory { data, tmp_path, .. } = std::mem::replace(self, Self::Poisoned) {
                let mut file = BufWriter::new(File::create(&tmp_path)?);
                file.write_all(&data)?;
                *self = Self::File(file);
            }
        }
        match self {
            Self::File(file) => file.write(buf),
            _ => Err(io::Error::other("blob yazıcısı kullanılamaz durumda")),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::File(file) => file.flush(),
            _ => Ok(()),
        }
    }
}

impl std::fmt::Debug for BlobStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobStore")
            .field("objects_dir", &self.objects_dir)
            .field("zstd_level", &self.zstd_level)
            .finish_non_exhaustive()
    }
}

impl BlobStore {
    /// `root` altında (`objects/`, `tmp/`) depoyu açar, dizinleri oluşturur.
    ///
    /// # Errors
    /// Dizinler oluşturulamazsa [`DomainError::Io`].
    pub async fn open(root: impl Into<PathBuf>, keys: Arc<dyn KeyProvider>, zstd_level: i32, inline_max: u64) -> DomainResult<Self> {
        let root = root.into();
        let objects_dir = root.join("objects");
        let tmp_dir = root.join("tmp");
        for dir in [&objects_dir, &tmp_dir] {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|e| DomainError::io("blob dizini oluşturma", &e))?;
        }
        let options = SqliteConnectOptions::new()
            .filename(root.join(PACK_FILE))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(30));
        let pack = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(db_err("blob paketi açma"))?;
        sqlx::query("CREATE TABLE IF NOT EXISTS packed (hash BLOB PRIMARY KEY NOT NULL, data BLOB NOT NULL)")
            .execute(&pack)
            .await
            .map_err(db_err("blob paketi şeması"))?;
        Ok(Self {
            objects_dir,
            tmp_dir,
            keys,
            zstd_level,
            inline_max,
            pack,
        })
    }

    /// Paket veritabanını kapatır.
    pub async fn close(&self) {
        self.pack.close().await;
    }

    async fn packed(&self, hash: &BlobHash) -> DomainResult<Option<Vec<u8>>> {
        sqlx::query_scalar("SELECT data FROM packed WHERE hash = ?")
            .bind(hash.as_bytes().as_slice())
            .fetch_optional(&self.pack)
            .await
            .map_err(db_err("paketten blob okuma"))
    }

    async fn is_packed(&self, hash: &BlobHash) -> DomainResult<bool> {
        let found: Option<i64> = sqlx::query_scalar("SELECT 1 FROM packed WHERE hash = ?")
            .bind(hash.as_bytes().as_slice())
            .fetch_optional(&self.pack)
            .await
            .map_err(db_err("paket denetimi"))?;
        Ok(found.is_some())
    }

    /// Blob'un ham (şifreli) baytlarının yeri; yoksa `None`. Paketleme işiyle
    /// yarışa karşı dosya bulunamazsa paket yeniden sorulur.
    ///
    /// # Errors
    /// Paket veritabanı okunamazsa.
    pub async fn stored(&self, hash: &BlobHash) -> DomainResult<Option<StoredBlob>> {
        if let Some(data) = self.packed(hash).await? {
            return Ok(Some(StoredBlob::Packed(data)));
        }
        let path = self.path_for(hash);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(Some(StoredBlob::File(path)));
        }
        Ok(self.packed(hash).await?.map(StoredBlob::Packed))
    }

    /// Blob'un dosya yolu: `objects/ab/cd/<64 hex>`.
    #[must_use]
    pub fn path_for(&self, hash: &BlobHash) -> PathBuf {
        object_path(&self.objects_dir, hash)
    }

    /// Akışı okuyup sıkıştırır, şifreler ve içerik adresiyle kaydeder.
    ///
    /// Bellekte yalnızca birkaç 64 KiB'lık parça tutulur. Aynı içerik zaten
    /// varsa yeni dosya yazılmaz (tekilleştirme). Dönen [`BlobRef`], yazıcı
    /// aktöre `RegisterBlob` ile kaydedilmelidir.
    ///
    /// # Errors
    /// Okuma, şifreleme veya disk hatasında; yarım geçici dosya silinir.
    pub async fn put<R>(&self, reader: R) -> DomainResult<BlobRef>
    where
        R: AsyncRead + Send + Unpin + 'static,
    {
        let key = self.keys.current_blob_key().await?;
        let bridge = SyncIoBridge::new(reader);
        let objects_dir = self.objects_dir.clone();
        let tmp_path = self.tmp_dir.join(format!("{}.part", uuid::Uuid::now_v7()));
        let level = self.zstd_level;
        let inline_max = self.inline_max;
        let key_id = key.key_id().to_owned();
        let (hash, size_plain, size_stored, staged) = tokio::task::spawn_blocking(move || {
            let result = write_blob(bridge, &objects_dir, &tmp_path, &key, level, inline_max);
            if result.is_err() {
                // En iyi çaba: yarım dosya kalmasın.
                let _ = fs::remove_file(&tmp_path);
            }
            result
        })
        .await
        .map_err(join_err("blob yazma"))??;
        if let Staged::Inline(data) = staged {
            sqlx::query("INSERT OR IGNORE INTO packed (hash, data) VALUES (?, ?)")
                .bind(hash.as_bytes().as_slice())
                .bind(data)
                .execute(&self.pack)
                .await
                .map_err(db_err("blob paketine yazma"))?;
        }
        Ok(BlobRef {
            hash,
            size_plain,
            size_stored,
            key_id,
            mime_type: None,
        })
    }

    /// Küçük, zaten bellekte olan bir içeriği kaydeder (ör. önizleme, küçük metin gövdesi).
    ///
    /// # Errors
    /// [`BlobStore::put`] ile aynı.
    pub async fn put_bytes(&self, data: Bytes) -> DomainResult<BlobRef> {
        self.put(io::Cursor::new(data)).await
    }

    /// Blob'u akış olarak açar.
    ///
    /// # Errors
    /// Dosya yoksa [`DomainError::NotFound`], başlık bozuksa [`DomainError::Integrity`],
    /// anahtar bulunamazsa [`DomainError::Crypto`].
    pub async fn open_reader(&self, hash: &BlobHash) -> DomainResult<BlobReader> {
        let source = match self.stored(hash).await? {
            Some(source) => source,
            None => {
                return Err(DomainError::NotFound {
                    entity: "blob",
                    id: self.path_for(hash).display().to_string(),
                });
            }
        };
        let (header, source) = tokio::task::spawn_blocking(move || -> DomainResult<(Header, StoredBlob)> {
            let header = match &source {
                StoredBlob::Packed(data) => Header::read_from(&mut Cursor::new(data.as_slice())),
                StoredBlob::File(path) => {
                    let mut file = File::open(path).map_err(|e| match e.kind() {
                        io::ErrorKind::NotFound => DomainError::NotFound {
                            entity: "blob",
                            id: path.display().to_string(),
                        },
                        _ => DomainError::io("blob açma", &e),
                    })?;
                    Header::read_from(&mut file)
                }
            }
            .map_err(|e| DomainError::Integrity(format!("blob başlığı: {e}")))?;
            Ok((header, source))
        })
        .await
        .map_err(join_err("blob başlığı okuma"))??;

        let key = self.keys.blob_key(&header.key_id).await?;
        let expected = *hash;
        let (tx, rx) = mpsc::channel(STREAM_DEPTH);
        tokio::task::spawn_blocking(move || {
            let result = match source {
                StoredBlob::Packed(data) => stream_blob(Cursor::new(data), &key, &expected, &tx),
                StoredBlob::File(path) => File::open(&path).and_then(|file| stream_blob(BufReader::new(file), &key, &expected, &tx)),
            };
            if let Err(error) = result {
                // Alıcı gitmiş olabilir; bu durumda iletecek kimse yok.
                let _ = tx.blocking_send(Err(error));
            }
        });
        Ok(StreamReader::new(ReceiverStream::new(rx)))
    }

    /// Blob dosyası diskte var mı?
    ///
    /// # Errors
    /// Dosya sistemi sorgulanamazsa.
    pub async fn contains(&self, hash: &BlobHash) -> DomainResult<bool> {
        if self.is_packed(hash).await? {
            return Ok(true);
        }
        if tokio::fs::try_exists(self.path_for(hash))
            .await
            .map_err(|e| DomainError::io("blob varlık denetimi", &e))?
        {
            return Ok(true);
        }
        self.is_packed(hash).await
    }

    /// Blob dosyasını siler (yoksa hata değildir).
    ///
    /// # Errors
    /// Silme başka bir nedenle başarısız olursa.
    pub async fn remove(&self, hash: &BlobHash) -> DomainResult<()> {
        sqlx::query("DELETE FROM packed WHERE hash = ?")
            .bind(hash.as_bytes().as_slice())
            .execute(&self.pack)
            .await
            .map_err(db_err("paketten blob silme"))?;
        match tokio::fs::remove_file(self.path_for(hash)).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(DomainError::io("blob silme", &e)),
        }
    }

    /// Eski sürümlerden kalan küçük blob dosyalarını paket veritabanına taşır
    /// ve dosyaları siler; taşınan dosya sayısını döndürür. Uygulama açıkken
    /// arka planda çalışabilir: dosya ancak paket commit edildikten sonra
    /// silinir, okuyucular önce paketi sonra dosyayı (sonra yine paketi) dener.
    ///
    /// # Errors
    /// Paket veritabanına yazılamazsa.
    pub async fn pack_loose_files(&self, batch: usize) -> DomainResult<u64> {
        let objects_dir = self.objects_dir.clone();
        let limit = self.inline_max;
        let candidates = tokio::task::spawn_blocking(move || loose_candidates(&objects_dir, limit))
            .await
            .map_err(join_err("blob dosyalarını tarama"))?;
        let mut moved = 0_u64;
        for chunk in candidates.chunks(batch.max(1)) {
            let paths: Vec<(BlobHash, PathBuf)> = chunk.to_vec();
            let loaded = tokio::task::spawn_blocking(move || {
                paths
                    .into_iter()
                    .filter_map(|(hash, path)| {
                        let data = fs::read(&path).ok()?;
                        Header::read_from(&mut Cursor::new(data.as_slice())).ok()?;
                        Some((hash, path, data))
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(join_err("blob dosyalarını okuma"))?;
            let mut tx = self.pack.begin().await.map_err(db_err("blob paketi"))?;
            for (hash, _, data) in &loaded {
                sqlx::query("INSERT OR IGNORE INTO packed (hash, data) VALUES (?, ?)")
                    .bind(hash.as_bytes().as_slice())
                    .bind(data.as_slice())
                    .execute(&mut *tx)
                    .await
                    .map_err(db_err("blob paketine taşıma"))?;
            }
            tx.commit().await.map_err(db_err("blob paketi"))?;
            let paths: Vec<PathBuf> = loaded.into_iter().map(|(_, path, _)| path).collect();
            moved += tokio::task::spawn_blocking(move || paths.iter().filter(|p| fs::remove_file(p).is_ok()).count() as u64)
                .await
                .map_err(join_err("blob dosyalarını silme"))?;
        }
        let objects_dir = self.objects_dir.clone();
        tokio::task::spawn_blocking(move || remove_empty_dirs(&objects_dir))
            .await
            .map_err(join_err("boş blob dizinleri"))?;
        Ok(moved)
    }

    /// Çökmeden kalan yarım geçici dosyaları siler; silinen dosya sayısını döndürür.
    ///
    /// # Errors
    /// Dizin okunamazsa.
    pub async fn clear_temp(&self) -> DomainResult<u64> {
        let tmp_dir = self.tmp_dir.clone();
        tokio::task::spawn_blocking(move || -> DomainResult<u64> {
            let mut removed = 0;
            let entries = fs::read_dir(&tmp_dir).map_err(|e| DomainError::io("tmp dizini okuma", &e))?;
            for entry in entries {
                let entry = entry.map_err(|e| DomainError::io("tmp dizini okuma", &e))?;
                if fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
            Ok(removed)
        })
        .await
        .map_err(join_err("tmp temizleme"))?
    }
}

/// `objects/ab/cd/<hex>` altındaki, sınırı aşmayan blob dosyaları.
fn loose_candidates(objects_dir: &Path, limit: u64) -> Vec<(BlobHash, PathBuf)> {
    let mut out = Vec::new();
    let Ok(first) = fs::read_dir(objects_dir) else { return out };
    for a in first.flatten() {
        let Ok(second) = fs::read_dir(a.path()) else { continue };
        for b in second.flatten() {
            let Ok(files) = fs::read_dir(b.path()) else { continue };
            for file in files.flatten() {
                let small = file.metadata().is_ok_and(|m| m.is_file() && m.len() <= limit);
                let hash = file.file_name().to_str().and_then(|n| BlobHash::from_hex(n).ok());
                if let (true, Some(hash)) = (small, hash) {
                    out.push((hash, file.path()));
                }
            }
        }
    }
    out
}

/// Boşalan `objects/ab/cd` ve `objects/ab` dizinlerini siler (dolu olanlar kalır).
fn remove_empty_dirs(objects_dir: &Path) {
    let Ok(first) = fs::read_dir(objects_dir) else { return };
    for a in first.flatten() {
        if let Ok(second) = fs::read_dir(a.path()) {
            for b in second.flatten() {
                let _ = fs::remove_dir(b.path());
            }
        }
        let _ = fs::remove_dir(a.path());
    }
}

pub(crate) fn object_path(objects_dir: &Path, hash: &BlobHash) -> PathBuf {
    let hex = hash.to_hex();
    let first = hex.get(0..2).unwrap_or("00");
    let second = hex.get(2..4).unwrap_or("00");
    objects_dir.join(first).join(second).join(&hex)
}

fn io_err(context: &'static str) -> impl Fn(io::Error) -> DomainError {
    move |e| DomainError::io(context, &e)
}

/// Senkron yazım iş hattı: kaynak → HMAC + zstd → parçalı AES-GCM → geçici dosya → fsync → rename.
fn write_blob(
    mut source: impl Read,
    objects_dir: &Path,
    tmp_path: &Path,
    key: &BlobKey,
    zstd_level: i32,
    inline_max: u64,
) -> DomainResult<(BlobHash, u64, u64, Staged)> {
    let mut nonce_prefix = [0u8; PREFIX_LEN];
    aws_lc_rs::rand::fill(&mut nonce_prefix).map_err(|_| DomainError::Crypto("rastgele nonce üretilemedi".into()))?;

    let mut out = Spool::Memory {
        data: Vec::new(),
        limit: inline_max,
        tmp_path: tmp_path.to_path_buf(),
    };
    let header_len = Header {
        key_id: key.key_id().to_owned(),
        nonce_prefix,
    }
    .write_to(&mut out)
    .map_err(io_err("blob başlığı yazma"))?;

    let sealer = ChunkSealer::new(out, key.encryption_key(), nonce_prefix).map_err(io_err("şifreleyici"))?;
    let mut encoder = zstd::stream::write::Encoder::new(sealer, zstd_level).map_err(io_err("zstd başlatma"))?;
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key.mac_key())
        .map_err(|_| DomainError::Crypto("HMAC anahtarı geçersiz".into()))?;

    let mut buf = vec![0u8; IO_BUF];
    let mut size_plain: u64 = 0;
    loop {
        let n = match source.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(DomainError::io("blob kaynağını okuma", &e)),
        };
        let data = buf.get(..n).ok_or_else(|| DomainError::Integrity("okuma tamponu taştı".into()))?;
        mac.update(data);
        encoder.write_all(data).map_err(io_err("blob sıkıştırma"))?;
        size_plain += n as u64;
    }

    let sealer = encoder.finish().map_err(io_err("zstd bitirme"))?;
    let (out, cipher_len) = sealer.finish().map_err(io_err("son parça"))?;
    let hash = BlobHash::from_slice(&mac.finalize().into_bytes())?;
    let stored = header_len + cipher_len;
    let file = match out {
        Spool::Memory { data, .. } => return Ok((hash, size_plain, stored, Staged::Inline(data))),
        Spool::File(file) => file,
        Spool::Poisoned => return Err(DomainError::Integrity("blob yazıcısı yarım kaldı".into())),
    };
    let file = file.into_inner().map_err(|e| DomainError::io("blob boşaltma", e.error()))?;
    file.sync_all().map_err(io_err("blob fsync"))?;
    drop(file);

    let final_path = object_path(objects_dir, &hash);
    if final_path.exists() {
        // Tekilleştirme: aynı içerik zaten kayıtlı. (Windows'ta açık dosyanın üzerine yazılamaz.)
        fs::remove_file(tmp_path).map_err(io_err("geçici blob silme"))?;
    } else {
        let parent = final_path
            .parent()
            .ok_or_else(|| DomainError::Integrity("blob yolu üst dizinsiz".into()))?;
        fs::create_dir_all(parent).map_err(io_err("blob dizini"))?;
        fs::rename(tmp_path, &final_path).map_err(io_err("blob yerleştirme"))?;
        sync_dir(parent)?;
    }
    Ok((hash, size_plain, stored, Staged::Placed))
}

/// Rename'in kalıcı olması için üst dizini fsync'ler (yalnızca Unix'te mümkün).
fn sync_dir(dir: &Path) -> DomainResult<()> {
    #[cfg(unix)]
    {
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(io_err("dizin fsync"))?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// Senkron okuma iş hattı: dosya/paket → parça doğrulama/çözme → zstd açma → kanal; sonda HMAC doğrulaması.
fn stream_blob(
    mut reader: impl Read,
    key: &BlobKey,
    expected: &BlobHash,
    tx: &mpsc::Sender<io::Result<Bytes>>,
) -> io::Result<()> {
    let header = Header::read_from(&mut reader)?;
    if header.key_id != key.key_id() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "blob anahtar kimliği uyuşmuyor"));
    }
    let opener = ChunkOpener::new(reader, key.encryption_key(), header.nonce_prefix)?;
    let mut decoder = zstd::stream::read::Decoder::new(opener)?;
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key.mac_key())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "HMAC anahtarı geçersiz"))?;
    let mut buf = vec![0u8; IO_BUF];
    loop {
        let n = match decoder.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let data = buf.get(..n).unwrap_or_default();
        mac.update(data);
        if tx.blocking_send(Ok(Bytes::copy_from_slice(data))).is_err() {
            // Okuyucu bıraktı: işi durdur.
            return Ok(());
        }
    }
    mac.verify_slice(expected.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "blob içerik adresi doğrulanamadı"))
}
