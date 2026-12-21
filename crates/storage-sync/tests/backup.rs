//! Şifreli yedek paketi: oluştur → doğrula → geri yükle → aç; yanlış parola,
//! bozulma ve kesilme.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{Harness, T0};
use rustlook_core::DomainError;
use rustlook_core::model::FolderRole;
use rustlook_core::ports::{ManualClock, StaticKeyProvider};
use std::sync::Arc;
use storage_sync::Storage;
use storage_sync::backup::{create_backup_with, is_backup_file, restore_backup, verify_backup};
use tokio::io::AsyncReadExt;
use tokio::sync::broadcast;

const PASS: &str = "çok-gizli-parola";

#[tokio::test]
async fn backup_roundtrip_restores_database_and_blobs() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let body = h.storage.store_blob(std::io::Cursor::new(b"Merhaba yedek!".repeat(10_000))).await.unwrap();
    let mut message = common::message(1, T0, "a@x");
    message.raw_blob = Some(body.hash);
    h.storage.writer().ingest_messages(account, inbox, vec![message, common::message(2, T0 + 1, "b@x")]).await.unwrap();

    let out_dir = tempfile::tempdir().unwrap();
    let package = out_dir.path().join("yedek.olrbak");
    assert!(matches!(
        create_backup_with(&h.storage, h.keys.as_ref(), &package, "kisa", T0, 10_000).await,
        Err(DomainError::Validation(_))
    ));
    let info = create_backup_with(&h.storage, h.keys.as_ref(), &package, PASS, T0, 10_000).await.unwrap();
    assert_eq!((info.blob_count, info.missing_blobs), (1, 0));
    assert!(info.schema_version >= 6);
    assert!(is_backup_file(&package).await.unwrap());
    assert!(!out_dir.path().join("yedek.snapshot.tmp").exists(), "geçici anlık görüntü silinmeli");
    // Var olan dosyanın üzerine yazılmaz.
    assert!(create_backup_with(&h.storage, h.keys.as_ref(), &package, PASS, T0, 10_000).await.is_err());

    // Paket düz metin içermez.
    let raw = std::fs::read(&package).unwrap();
    assert!(!raw.windows(7).any(|w| w == b"Merhaba"));
    assert!(!raw.windows(13).any(|w| w == b"manifest.json"));

    assert_eq!(verify_backup(&package, PASS).await.unwrap().blob_count, 1);
    assert!(matches!(verify_backup(&package, "yanlış-parola").await, Err(DomainError::Crypto(_))));
    let tampered = out_dir.path().join("bozuk.olrbak");
    let mut bytes = raw.clone();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x40;
    std::fs::write(&tampered, &bytes).unwrap();
    assert!(matches!(verify_backup(&tampered, PASS).await, Err(DomainError::Integrity(_))));
    let truncated = out_dir.path().join("kesik.olrbak");
    std::fs::write(&truncated, &raw[..raw.len() - 100]).unwrap();
    assert!(verify_backup(&truncated, PASS).await.is_err());

    // Geri yükle ve kurtarılan anahtarlarla aç.
    let target = tempfile::tempdir().unwrap();
    let restored = restore_backup(&package, PASS, target.path()).await.unwrap();
    assert_eq!(restored.blob_keys.len(), 1);
    assert_eq!(restored.blob_keys[0].key_id(), "test-1");
    let mut db_key = [0_u8; 32];
    db_key.copy_from_slice(restored.database_key.expose());
    let keys = Arc::new(StaticKeyProvider::with_database_key(restored.blob_keys.into_iter().next().unwrap(), db_key));
    let (events, _) = broadcast::channel(16);
    let (storage, _) =
        Storage::open(common::config(&target), Arc::new(ManualClock::new(T0)), keys, events).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages").fetch_one(storage.read().pool()).await.unwrap();
    assert_eq!(count, 2);
    let mut reader = storage.blobs().open_reader(&body.hash).await.unwrap();
    let mut text = Vec::new();
    reader.read_to_end(&mut text).await.unwrap();
    assert_eq!(text, b"Merhaba yedek!".repeat(10_000));
    storage.shutdown().await.unwrap();

    // Dolu hedefe geri yükleme reddedilir.
    assert!(matches!(restore_backup(&package, PASS, target.path()).await, Err(DomainError::Validation(_))));
    // Yanlış parolayla geri yükleme hedefte veritabanı bırakmaz.
    let other = tempfile::tempdir().unwrap();
    assert!(restore_backup(&package, "yanlış-parola", other.path()).await.is_err());
    assert!(!other.path().join(storage_sync::DATABASE_FILE).exists());
    h.storage.shutdown().await.unwrap();
}
