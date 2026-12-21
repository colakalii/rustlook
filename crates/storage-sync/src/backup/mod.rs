//! Tam şifreli yedekleme paketi: oluşturma, doğrulama ve geri yükleme.
//!
//! Paket (`.olrbak`) tek dosyadır ve parolayla şifrelenir
//! ([`archive`] biçimi: PBKDF2-HMAC-SHA256 + 64 KiB AES-256-GCM parçaları).
//! İçeriği:
//!
//! - `manifest.json`: biçim sürümü, şema sürümü, sayımlar ve **anahtarlar**
//!   (SQLCipher veritabanı anahtarı ve kullanılan blob anahtarları). Anahtarlar
//!   yalnız paketin şifreli akışında bulunur; yeni bilgisayarda işletim sistemi
//!   kasasına yazılmak üzere [`RestoredBackup`] ile döner.
//! - `outlook.sqlite3`: `VACUUM INTO` ile alınmış tutarlı anlık görüntü
//!   (SQLCipher ile şifreli kalır).
//! - `blobs/<hash>`: blob dosyaları olduğu gibi (zaten şifreli ve sıkıştırılmış;
//!   içerik adresi HMAC anahtarına bağlı olduğu için yeniden şifrelenmez).
//!
//! Arama dizini pakete girmez; geri yüklemeden sonra açılışta yeniden kurulur.
//! Tüm dosya işleri `spawn_blocking` içinde akışla yapılır.
//!
//! [`schedule`]: parolası işletim sistemi kasasında duran zamanlanmış otomatik yedek.

mod archive;
pub mod schedule;

use crate::blob::StoredBlob;
use crate::blob::store::object_path;
use crate::db::key_pragma;
use crate::error::{db_err, join_err};
use crate::storage::{BLOB_DIR, DATABASE_FILE, Storage};
use archive::{ArchiveReader, ArchiveWriter, DEFAULT_ITERATIONS};
use rustlook_core::model::BlobHash;
use rustlook_core::ports::{BlobKey, KeyProvider};
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read};
use std::path::Path;
use std::sync::Arc;
use zeroize::Zeroizing;

/// Paket biçim sürümü.
pub const BACKUP_FORMAT: u32 = 1;
/// Önerilen dosya uzantısı.
pub const BACKUP_EXTENSION: &str = "olrbak";
const MANIFEST: &str = "manifest.json";
const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
/// Yedek parolası için en az uzunluk.
pub const MIN_PASSPHRASE_CHARS: usize = 8;

/// Paket bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupInfo {
    /// Oluşturulma zamanı (Unix ms).
    pub created_at: i64,
    /// Veritabanı şema (son migrasyon) sürümü.
    pub schema_version: i64,
    /// Blob sayısı.
    pub blob_count: u64,
    /// Pakette eksik kalan blob'lar (oluşturma sırasında silinmiş).
    pub missing_blobs: u64,
    /// Paket boyutu (bayt).
    pub package_bytes: u64,
}

/// Geri yükleme sonucu. Anahtarlar işletim sistemi kasasına yazılmalı, sonra
/// [`Storage::open`] hedef dizinle çağrılmalıdır.
#[derive(Debug)]
pub struct RestoredBackup {
    /// Paket bilgisi.
    pub info: BackupInfo,
    /// SQLCipher veritabanı anahtarı.
    pub database_key: Secret,
    /// Blob anahtarları (eski anahtarlar dahil).
    pub blob_keys: Vec<BlobKey>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct KeyEntry {
    id: String,
    encryption_key: String,
    mac_key: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Manifest {
    format: u32,
    created_at: i64,
    schema_version: i64,
    blob_count: u64,
    missing_blobs: u64,
    database_key: String,
    blob_keys: Vec<KeyEntry>,
}

fn io_err(context: &'static str) -> impl Fn(io::Error) -> DomainError {
    move |e| match e.kind() {
        io::ErrorKind::PermissionDenied => DomainError::Crypto(e.to_string()),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => DomainError::Integrity(format!("{context}: {e}")),
        _ => DomainError::io(context, &e),
    }
}

fn hex32(text: &str) -> DomainResult<[u8; 32]> {
    let bytes = Zeroizing::new(hex::decode(text).map_err(|_| DomainError::Integrity("yedekteki anahtar onaltılık değil".into()))?);
    <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| DomainError::Integrity("yedekteki anahtar 32 bayt değil".into()))
}

/// Veritabanının ve blob'ların şifreli yedeğini `out` dosyasına yazar.
/// Uygulama çalışırken alınabilir (anlık görüntü tutarlıdır).
///
/// # Errors
/// Parola kısaysa, hedef dosya varsa, depolama veya G/Ç hatası.
pub async fn create_backup(storage: &Storage, keys: &dyn KeyProvider, out: &Path, passphrase: &str, now_ms: i64) -> DomainResult<BackupInfo> {
    create_backup_with(storage, keys, out, passphrase, now_ms, DEFAULT_ITERATIONS).await
}

/// [`create_backup`]; PBKDF2 iterasyonu verilerek (testler için).
///
/// # Errors
/// [`create_backup`] ile aynı.
pub async fn create_backup_with(
    storage: &Storage,
    keys: &dyn KeyProvider,
    out: &Path,
    passphrase: &str,
    now_ms: i64,
    iterations: u32,
) -> DomainResult<BackupInfo> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(DomainError::Validation(format!("yedek parolası en az {MIN_PASSPHRASE_CHARS} karakter olmalı")));
    }
    if tokio::fs::try_exists(out).await.unwrap_or(false) {
        return Err(DomainError::Validation("hedef yedek dosyası zaten var".into()));
    }
    let snapshot = out.with_extension("snapshot.tmp");
    let _ = tokio::fs::remove_file(&snapshot).await;
    let path_text = snapshot.to_str().ok_or_else(|| DomainError::Validation("yedek yolu UTF-8 değil".into()))?.to_owned();
    sqlx::query("VACUUM INTO ?").bind(&path_text).execute(storage.read().pool()).await.map_err(db_err("veritabanı anlık görüntüsü"))?;
    let result = pack(storage, keys, out, &snapshot, passphrase, now_ms, iterations).await;
    let _ = tokio::fs::remove_file(&snapshot).await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(out).await;
    }
    result
}

async fn pack(
    storage: &Storage,
    keys: &dyn KeyProvider,
    out: &Path,
    snapshot: &Path,
    passphrase: &str,
    now_ms: i64,
    iterations: u32,
) -> DomainResult<BackupInfo> {
    // Blob listesi anlık görüntüden okunur: yedeklenen veritabanının başvurduğu blob'lar.
    let database_key = keys.database_key().await?;
    let pragma = key_pragma(&database_key)?;
    let mut conn = SqliteConnectOptions::new()
        .pragma("key", pragma.as_str().to_owned())
        .filename(snapshot)
        .read_only(true)
        .connect()
        .await
        .map_err(db_err("anlık görüntü açma"))?;
    let blobs: Vec<(Vec<u8>, String)> = sqlx::query_as("SELECT hash, key_id FROM blobs WHERE state = 'committed' ORDER BY hash")
        .fetch_all(&mut conn)
        .await
        .map_err(db_err("yedeklenecek blob'lar"))?;
    let schema_version: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations")
        .fetch_one(&mut conn)
        .await
        .map_err(db_err("şema sürümü"))?;
    let _ = conn.close().await;

    let mut key_ids: Vec<&str> = blobs.iter().map(|(_, id)| id.as_str()).collect();
    key_ids.sort_unstable();
    key_ids.dedup();
    let mut blob_keys = Vec::with_capacity(key_ids.len());
    for id in key_ids {
        let key = keys.blob_key(id).await?;
        blob_keys.push(KeyEntry {
            id: id.to_owned(),
            encryption_key: hex::encode(key.encryption_key()),
            mac_key: hex::encode(key.mac_key()),
        });
    }
    let hashes: Vec<BlobHash> = blobs.iter().map(|(hash, _)| BlobHash::from_slice(hash)).collect::<DomainResult<_>>()?;
    let mut present = 0_u64;
    for hash in &hashes {
        if storage.blobs().contains(hash).await? {
            present += 1;
        }
    }
    let total = u64::try_from(hashes.len()).unwrap_or(0);
    let blob_store = Arc::clone(storage.blobs());
    let runtime = tokio::runtime::Handle::current();
    let manifest = Manifest {
        format: BACKUP_FORMAT,
        created_at: now_ms,
        schema_version,
        blob_count: present,
        missing_blobs: total - present,
        database_key: hex::encode(database_key.expose()),
        blob_keys,
    };
    let manifest = Zeroizing::new(serde_json::to_vec(&manifest).map_err(|e| DomainError::Integrity(format!("manifest: {e}")))?);
    let out = out.to_path_buf();
    let snapshot = snapshot.to_path_buf();
    let passphrase = Zeroizing::new(passphrase.to_owned());
    let info = BackupInfo { created_at: now_ms, schema_version, blob_count: present, missing_blobs: total - present, package_bytes: 0 };
    tokio::task::spawn_blocking(move || -> DomainResult<BackupInfo> {
        let file = File::options().write(true).create_new(true).open(&out).map_err(io_err("yedek dosyası"))?;
        let mut writer = ArchiveWriter::new(BufWriter::new(file), &passphrase, iterations).map_err(io_err("yedek yazma"))?;
        let manifest_len = u64::try_from(manifest.len()).unwrap_or(u64::MAX);
        writer.add(MANIFEST, manifest_len, manifest.as_slice()).map_err(io_err("yedek yazma"))?;
        let db = File::open(&snapshot).map_err(io_err("anlık görüntü"))?;
        let db_len = db.metadata().map_err(io_err("anlık görüntü"))?.len();
        writer.add(DATABASE_FILE, db_len, BufReader::new(db)).map_err(io_err("yedek yazma"))?;
        for hash in hashes {
            let name = format!("blobs/{}", hash.to_hex());
            // Oluşturma sırasında GC ile silinmiş blob atlanır (manifest'te sayıldı).
            match runtime.block_on(blob_store.stored(&hash))? {
                Some(StoredBlob::Packed(data)) => {
                    let len = u64::try_from(data.len()).unwrap_or(u64::MAX);
                    writer.add(&name, len, data.as_slice()).map_err(io_err("yedek yazma"))?;
                }
                Some(StoredBlob::File(path)) => {
                    let Ok(blob) = File::open(&path) else { continue };
                    let len = blob.metadata().map_err(io_err("blob"))?.len();
                    writer.add(&name, len, BufReader::new(blob)).map_err(io_err("yedek yazma"))?;
                }
                None => {}
            }
        }
        let (buffer, _) = writer.finish().map_err(io_err("yedek yazma"))?;
        let file = buffer.into_inner().map_err(|e| io_err("yedek yazma")(e.into_error()))?;
        file.sync_all().map_err(io_err("yedek fsync"))?;
        let package_bytes = file.metadata().map_err(io_err("yedek dosyası"))?.len();
        Ok(BackupInfo { package_bytes, ..info })
    })
    .await
    .map_err(join_err("yedek oluşturma"))?
}

/// Ad → hedef yol (yalnız bilinen adlar; dizin aşımı imkânsız).
enum Target {
    Manifest,
    Database,
    Blob(BlobHash),
}

fn classify(name: &str) -> DomainResult<Target> {
    match name {
        MANIFEST => Ok(Target::Manifest),
        DATABASE_FILE => Ok(Target::Database),
        _ => match name.strip_prefix("blobs/") {
            Some(hex) if hex.len() == 64 => Ok(Target::Blob(BlobHash::from_hex(hex)?)),
            _ => Err(DomainError::Integrity(format!("yedekte beklenmeyen kayıt: {name}"))),
        },
    }
}

struct Unpacked {
    manifest: Manifest,
    blobs: u64,
    package_bytes: u64,
    has_database: bool,
}

/// Paketi baştan sona okur; `target` verilirse dosyaları oraya yazar.
fn unpack(package: &Path, passphrase: &str, target: Option<&Path>) -> DomainResult<Unpacked> {
    let file = File::open(package).map_err(io_err("yedek dosyası"))?;
    let package_bytes = file.metadata().map_err(io_err("yedek dosyası"))?.len();
    let mut reader = ArchiveReader::new(BufReader::new(file), passphrase).map_err(io_err("yedek okuma"))?;
    let mut manifest: Option<Manifest> = None;
    let mut blobs = 0_u64;
    let mut has_database = false;
    while let Some(entry) = reader.next_entry().map_err(io_err("yedek okuma"))? {
        match classify(&entry.name)? {
            Target::Manifest => {
                if entry.size > MAX_MANIFEST || manifest.is_some() {
                    return Err(DomainError::Integrity("yedek manifest'i geçersiz".into()));
                }
                let mut bytes = Zeroizing::new(Vec::new());
                reader.copy_entry(entry.size, &mut *bytes).map_err(io_err("yedek okuma"))?;
                let parsed: Manifest = serde_json::from_slice(&bytes).map_err(|e| DomainError::Integrity(format!("yedek manifest'i: {e}")))?;
                if parsed.format != BACKUP_FORMAT {
                    return Err(DomainError::Validation(format!("desteklenmeyen yedek sürümü {}", parsed.format)));
                }
                manifest = Some(parsed);
            }
            Target::Database => {
                has_database = true;
                match target {
                    Some(dir) => {
                        let path = dir.join(format!("{DATABASE_FILE}.restoring"));
                        let mut out = BufWriter::new(File::create(&path).map_err(io_err("veritabanı yazma"))?);
                        reader.copy_entry(entry.size, &mut out).map_err(io_err("veritabanı yazma"))?;
                        let file = out.into_inner().map_err(|e| io_err("veritabanı yazma")(e.into_error()))?;
                        file.sync_all().map_err(io_err("veritabanı fsync"))?;
                    }
                    None => reader.copy_entry(entry.size, &mut io::sink()).map_err(io_err("yedek okuma"))?,
                }
            }
            Target::Blob(hash) => {
                blobs += 1;
                match target {
                    Some(dir) => {
                        let path = object_path(&dir.join(BLOB_DIR).join("objects"), &hash);
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent).map_err(io_err("blob dizini"))?;
                        }
                        let mut out = BufWriter::new(File::create(&path).map_err(io_err("blob yazma"))?);
                        reader.copy_entry(entry.size, &mut out).map_err(io_err("blob yazma"))?;
                        out.into_inner().map_err(|e| io_err("blob yazma")(e.into_error()))?;
                    }
                    None => reader.copy_entry(entry.size, &mut io::sink()).map_err(io_err("yedek okuma"))?,
                }
            }
        }
    }
    let manifest = manifest.ok_or_else(|| DomainError::Integrity("yedekte manifest yok".into()))?;
    if !has_database || blobs != manifest.blob_count {
        return Err(DomainError::Integrity(format!(
            "yedek eksik: veritabanı {}, blob {}/{}",
            if has_database { "var" } else { "yok" },
            blobs,
            manifest.blob_count
        )));
    }
    Ok(Unpacked { manifest, blobs, package_bytes, has_database })
}

fn info_of(unpacked: &Unpacked) -> BackupInfo {
    BackupInfo {
        created_at: unpacked.manifest.created_at,
        schema_version: unpacked.manifest.schema_version,
        blob_count: unpacked.blobs,
        missing_blobs: unpacked.manifest.missing_blobs,
        package_bytes: unpacked.package_bytes,
    }
}

/// Paketin tamamını çözerek doğrular (parola, bütünlük, eksiksizlik); hiçbir şey yazmaz.
///
/// # Errors
/// Parola yanlışsa [`DomainError::Crypto`], paket bozuk/kesikse [`DomainError::Integrity`].
pub async fn verify_backup(package: &Path, passphrase: &str) -> DomainResult<BackupInfo> {
    let package = package.to_path_buf();
    let passphrase = Zeroizing::new(passphrase.to_owned());
    tokio::task::spawn_blocking(move || unpack(&package, &passphrase, None).map(|u| info_of(&u)))
        .await
        .map_err(join_err("yedek doğrulama"))?
}

/// Paketi boş (veya olmayan) `target_dir` veri dizinine geri yükler.
/// Veritabanı dosyası ancak paketin tamamı doğrulandıktan sonra yerine konur.
///
/// # Errors
/// Hedefte veritabanı varsa, parola yanlışsa, paket bozuksa veya G/Ç hatası.
pub async fn restore_backup(package: &Path, passphrase: &str, target_dir: &Path) -> DomainResult<RestoredBackup> {
    if tokio::fs::try_exists(target_dir.join(DATABASE_FILE)).await.unwrap_or(false) {
        return Err(DomainError::Validation("hedef dizinde zaten bir veritabanı var".into()));
    }
    tokio::fs::create_dir_all(target_dir).await.map_err(|e| DomainError::io("geri yükleme dizini", &e))?;
    let package = package.to_path_buf();
    let target = target_dir.to_path_buf();
    let passphrase = Zeroizing::new(passphrase.to_owned());
    let unpacked = tokio::task::spawn_blocking(move || -> DomainResult<Unpacked> {
        let unpacked = unpack(&package, &passphrase, Some(&target));
        let staged = target.join(format!("{DATABASE_FILE}.restoring"));
        match &unpacked {
            Ok(u) if u.has_database => std::fs::rename(&staged, target.join(DATABASE_FILE)).map_err(io_err("veritabanı yerleştirme"))?,
            _ => {
                let _ = std::fs::remove_file(&staged);
            }
        }
        unpacked
    })
    .await
    .map_err(join_err("geri yükleme"))??;
    let info = info_of(&unpacked);
    let manifest = unpacked.manifest;
    let database_key =
        Secret::new(hex::decode(&manifest.database_key).map_err(|_| DomainError::Integrity("veritabanı anahtarı bozuk".into()))?);
    let mut blob_keys = Vec::with_capacity(manifest.blob_keys.len());
    for entry in &manifest.blob_keys {
        blob_keys.push(BlobKey::new(entry.id.clone(), hex32(&entry.encryption_key)?, hex32(&entry.mac_key)?)?);
    }
    Ok(RestoredBackup { info, database_key, blob_keys })
}

/// Dosyanın bir yedek paketi olup olmadığını (parola gerektirmeden) imzasından anlar.
///
/// # Errors
/// G/Ç hatası.
pub async fn is_backup_file(path: &Path) -> DomainResult<bool> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> DomainResult<bool> {
        let mut magic = [0_u8; 8];
        let mut file = File::open(&path).map_err(io_err("dosya"))?;
        Ok(file.read_exact(&mut magic).is_ok() && &magic == archive::MAGIC)
    })
    .await
    .map_err(join_err("yedek imzası"))?
}
