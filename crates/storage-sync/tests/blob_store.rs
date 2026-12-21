//! Akış tabanlı şifreli blob deposu: büyük akış, tekilleştirme, kurcalama tespiti, eksik blob.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{Harness, noise};
use rustlook_core::DomainError;
use rustlook_core::model::BlobHash;
use std::io::Cursor;
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn multi_mib_stream_roundtrip_and_dedupe() {
    let h = Harness::new().await;
    let data = noise(3 * 1024 * 1024 + 123, 42);
    let blob = h.storage.store_blob(Cursor::new(data.clone())).await.unwrap();
    assert_eq!(blob.size_plain, data.len() as u64);
    assert_eq!(blob.key_id, "test-1");

    let mut reader = h.storage.blobs().open_reader(&blob.hash).await.unwrap();
    let mut out = Vec::new();
    reader.read_to_end(&mut out).await.unwrap();
    assert_eq!(out, data);

    // Aynı içerik → aynı adres, tek dosya, tek satır.
    let again = h.storage.store_blob(Cursor::new(data)).await.unwrap();
    assert_eq!(again.hash, blob.hash);
    assert_eq!(h.count("SELECT COUNT(*) FROM blobs").await, 1);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn compressible_content_is_stored_smaller() {
    let h = Harness::new().await;
    let data = "Merhaba dünya! ".repeat(100_000).into_bytes();
    let blob = h.storage.store_blob(Cursor::new(data.clone())).await.unwrap();
    assert!(blob.size_stored < blob.size_plain / 10, "{blob:?}");
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn tampered_file_is_rejected_on_read() {
    let h = Harness::new().await;
    // Paket sınırını (1 MiB) aşan, sıkıştırılamaz içerik → ayrı dosya.
    let blob = h.storage.store_blob(Cursor::new(noise(1_500_000, 7))).await.unwrap();
    let path = h.storage.blobs().path_for(&blob.hash);
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x01;
    std::fs::write(&path, bytes).unwrap();

    let mut reader = h.storage.blobs().open_reader(&blob.hash).await.unwrap();
    let mut out = Vec::new();
    assert!(reader.read_to_end(&mut out).await.is_err());
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_blob_is_not_found() {
    let h = Harness::new().await;
    let result = h.storage.blobs().open_reader(&BlobHash::from_bytes([1; 32])).await;
    assert!(matches!(result, Err(DomainError::NotFound { .. })));
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn register_without_file_is_conflict() {
    let h = Harness::new().await;
    let mut blob = h.storage.store_blob(Cursor::new(b"kucuk".to_vec())).await.unwrap();
    blob.hash = BlobHash::from_bytes([3; 32]);
    let result = h.storage.writer().register_blob(blob).await;
    assert!(matches!(result, Err(DomainError::Conflict(_))));
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_blobs_live_in_pack_not_files() {
    let h = Harness::new().await;
    let data = noise(200_000, 11);
    let blob = h.storage.store_blob(Cursor::new(data.clone())).await.unwrap();
    assert!(!h.storage.blobs().path_for(&blob.hash).exists(), "küçük blob ayrı dosya olmamalı");
    assert!(h.dir.path().join("blobs").join(storage_sync::blob::PACK_FILE).exists());
    assert!(h.storage.blobs().contains(&blob.hash).await.unwrap());
    let mut out = Vec::new();
    h.storage.blobs().open_reader(&blob.hash).await.unwrap().read_to_end(&mut out).await.unwrap();
    assert_eq!(out, data);
    // Tekilleştirme pakette de geçerli.
    let again = h.storage.store_blob(Cursor::new(data)).await.unwrap();
    assert_eq!(again.hash, blob.hash);
    h.storage.blobs().remove(&blob.hash).await.unwrap();
    assert!(!h.storage.blobs().contains(&blob.hash).await.unwrap());
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_loose_files_are_packed_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let clock = std::sync::Arc::new(rustlook_core::ports::ManualClock::new(common::T0));
    let keys = common::test_keys();
    let (events, _) = tokio::sync::broadcast::channel(64);
    // Eski davranış: her blob ayrı dosya.
    let mut legacy = common::config(&dir);
    legacy.blob_inline_max = 0;
    let (storage, _) = storage_sync::Storage::open(legacy, clock.clone(), keys.clone(), events.clone()).await.unwrap();
    let small = noise(50_000, 3);
    let big = noise(1_500_000, 4);
    let small_ref = storage.store_blob(Cursor::new(small.clone())).await.unwrap();
    let big_ref = storage.store_blob(Cursor::new(big.clone())).await.unwrap();
    let small_path = storage.blobs().path_for(&small_ref.hash);
    let big_path = storage.blobs().path_for(&big_ref.hash);
    assert!(small_path.exists() && big_path.exists());
    storage.shutdown().await.unwrap();

    let (storage, _) = storage_sync::Storage::open(common::config(&dir), clock, keys, events).await.unwrap();
    for _ in 0..100 {
        if !small_path.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!small_path.exists(), "küçük dosya pakete taşınmalı");
    assert!(big_path.exists(), "büyük dosya yerinde kalmalı");
    for (hash, data) in [(small_ref.hash, small), (big_ref.hash, big)] {
        let mut out = Vec::new();
        storage.blobs().open_reader(&hash).await.unwrap().read_to_end(&mut out).await.unwrap();
        assert_eq!(out, data);
    }
    storage.shutdown().await.unwrap();
}
