//! Depolama cephesi: açılış sırası, kurtarma, blob kaydı, GC ve kapanış.

use crate::blob::BlobStore;
use crate::db::ops::RecoveryReport;
use crate::db::read_pool::ReadPool;
use crate::db::writer::{self, WriterHandle, WriterSettings};
use crate::db::{connect_options, key_pragma};
use crate::error::{db_err, join_err};
use crate::MIGRATOR;
use rustlook_core::config::StorageConfig;
use rustlook_core::model::{BlobHash, BlobRef};
use rustlook_core::ports::{Clock, KeyProvider};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::{ConnectOptions, SqliteConnection};
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio::sync::{Mutex, broadcast};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Veritabanı dosyasının adı (`data_dir` altında).
pub const DATABASE_FILE: &str = "outlook.sqlite3";
/// Blob deposunun dizini (`data_dir` altında).
pub const BLOB_DIR: &str = "blobs";

/// Açılış hatası: SQLCipher'in "file is not a database" (26) hatası yanlış
/// anahtar veya şifresiz/bozuk dosya demektir.
fn open_err(error: sqlx::Error) -> DomainError {
    if let sqlx::Error::Database(db) = &error
        && db.code().as_deref() == Some("26")
    {
        return DomainError::Crypto("veritabanı açılamadı: anahtar yanlış veya dosya şifresiz/bozuk".into());
    }
    db_err("yazıcı bağlantısı")(error)
}

/// Bir GC turunun raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Bu turda dosyası ve satırı silinen blob'lar.
    pub deleted: Vec<BlobHash>,
    /// Bu turda yeni "orphan" işaretlenen blob sayısı (bir sonraki turda silinir).
    pub newly_marked: u64,
}

/// Açık depolama: okuma havuzu, yazıcı tutamacı ve blob deposu.
///
/// Klonlanabilir değildir; paylaşmak için `Arc<Storage>` kullanın. Kapanışta
/// [`Storage::shutdown`] çağrılmalıdır (çağrılmazsa yazıcı, iptal edilmeden
/// süreç sonuna kadar yaşar; veri kaybı olmaz, ama WAL checkpoint ertelenir).
#[derive(Debug)]
pub struct Storage {
    read: ReadPool,
    writer: WriterHandle,
    blobs: Arc<BlobStore>,
    cancel: CancellationToken,
    writer_task: Mutex<Option<JoinHandle<()>>>,
}

impl Storage {
    /// Depolamayı açar.
    ///
    /// Sıra: dizin → yazıcı bağlantısı → migrasyonlar → blob deposu (yarım geçici
    /// dosyalar silinir) → yazıcı aktör → çökme kurtarma → okuma havuzu. Okuyucular
    /// yarım şemayı veya kurtarılmamış durumu hiçbir zaman görmez.
    ///
    /// # Errors
    /// Dizin, veritabanı, migrasyon veya anahtar hatası.
    pub async fn open(
        config: StorageConfig,
        clock: Arc<dyn Clock>,
        keys: Arc<dyn KeyProvider>,
        events: broadcast::Sender<SystemEvent>,
    ) -> DomainResult<(Self, RecoveryReport)> {
        tokio::fs::create_dir_all(&config.data_dir)
            .await
            .map_err(|e| DomainError::io("veri dizini", &e))?;
        let db_path = config.data_dir.join(DATABASE_FILE);

        let database_key = keys.database_key().await?;
        let key = key_pragma(&database_key)?;
        let mut conn: SqliteConnection = connect_options(&db_path, &config, &key)
            .connect()
            .await
            .map_err(open_err)?;
        // Anahtar yanlışsa SQLCipher ilk okumada "file is not a database" verir.
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sqlite_schema")
            .fetch_one(&mut conn)
            .await
            .map_err(open_err)?;
        MIGRATOR
            .run(&mut conn)
            .await
            .map_err(|e| DomainError::storage("migrasyon", e.to_string()))?;

        let blobs = Arc::new(
            BlobStore::open(config.data_dir.join(BLOB_DIR), keys, config.zstd_level, config.blob_inline_max).await?,
        );
        let removed_temp_files = blobs.clear_temp().await?;

        let cancel = CancellationToken::new();
        let settings = WriterSettings {
            channel_capacity: config.writer_channel_capacity,
            max_batch: config.writer_max_batch,
            lease_ms: config.command_lease_ms,
        };
        let (writer, task) = writer::spawn(conn, &settings, events, clock, Arc::clone(&blobs), cancel.clone());

        let mut report = match writer.recover().await {
            Ok(report) => report,
            Err(error) => {
                cancel.cancel();
                let _ = task.await;
                return Err(error);
            }
        };
        report.removed_temp_files = removed_temp_files;

        let read = match ReadPool::connect(&db_path, &config, &database_key).await {
            Ok(read) => read,
            Err(error) => {
                cancel.cancel();
                let _ = task.await;
                return Err(error);
            }
        };

        // Eski sürümlerden kalan küçük blob dosyalarını arka planda pakete taşı.
        if config.blob_inline_max > 0 {
            let packer = Arc::clone(&blobs);
            let stop = cancel.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = stop.cancelled() => {}
                    result = packer.pack_loose_files(500) => match result {
                        Ok(0) => {}
                        Ok(moved) => tracing::info!(moved, "küçük blob dosyaları pakete taşındı"),
                        Err(error) => tracing::warn!(%error, "blob paketleme"),
                    },
                }
            });
        }

        let storage = Self {
            read,
            writer,
            blobs,
            cancel,
            writer_task: Mutex::new(Some(task)),
        };
        Ok((storage, report))
    }

    /// Salt okunur sorgular.
    #[must_use]
    pub fn read(&self) -> &ReadPool {
        &self.read
    }

    /// Tek yazıcı tutamacı (klonlanabilir).
    #[must_use]
    pub fn writer(&self) -> &WriterHandle {
        &self.writer
    }

    /// Blob deposu.
    #[must_use]
    pub fn blobs(&self) -> &Arc<BlobStore> {
        &self.blobs
    }

    /// Akışı şifreli blob olarak yazar ve veritabanına kaydeder.
    ///
    /// Nadir yarış: içerik zaten diskte "orphan" olarak duruyorsa (tekilleştirme)
    /// ve GC tam yazma ile kayıt arasında onu silerse kayıt
    /// [`DomainError::Conflict`] döner. Akış tüketildiği için burada yeniden
    /// denenemez; çağıran içeriği yeniden sağlayıp tekrar denemelidir.
    ///
    /// # Errors
    /// G/Ç, şifreleme veya depolama hatası.
    pub async fn store_blob<R>(&self, reader: R) -> DomainResult<BlobRef>
    where
        R: AsyncRead + Send + Unpin + 'static,
    {
        let blob = self.blobs.put(reader).await?;
        self.writer.register_blob(blob.clone()).await?;
        Ok(blob)
    }

    /// Bir GC turu: önce önceki turda işaretlenmiş ve hâlâ referanssız blob'ları
    /// siler (en fazla `limit`), sonra yeni referanssızları işaretler.
    ///
    /// İki aşama arasındaki tur aralığı, işaretlenip hemen ardından tekrar
    /// referans alan blob'ların silinmesini önler.
    ///
    /// # Errors
    /// Depolama veya dosya silme hatası.
    pub async fn collect_garbage(&self, limit: u32) -> DomainResult<GcReport> {
        let deleted = self.writer.forget_orphan_blobs(limit).await?;
        let newly_marked = self.writer.mark_orphan_blobs().await?;
        Ok(GcReport { deleted, newly_marked })
    }

    /// Düzgün kapanış: yazıcı kuyruğundaki istekleri işler, bağlantıları kapatır.
    /// Birden fazla çağrı güvenlidir.
    ///
    /// # Errors
    /// Yazıcı görevi panik veya iptal ile bittiyse.
    pub async fn shutdown(&self) -> DomainResult<()> {
        self.cancel.cancel();
        let task = self.writer_task.lock().await.take();
        if let Some(task) = task {
            task.await.map_err(join_err("yazıcı kapanışı"))?;
        }
        self.read.close().await;
        self.blobs.close().await;
        Ok(())
    }
}
