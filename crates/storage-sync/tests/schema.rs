//! Şema/migrasyon bütünlüğü: tablo sayısı, enum ↔ CHECK uyumu, CASCADE silme, salt okunur havuz.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::Harness;
use rustlook_core::model::{AccountKind, AuthKind, CommandState, FolderRole, Importance, OpKind, TargetKind};

#[tokio::test]
async fn migrations_create_full_schema() {
    let h = Harness::new().await;
    let tables = h
        .count("SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_sqlx%'")
        .await;
    assert_eq!(tables, 41);
    assert_eq!(h.count("SELECT COUNT(*) FROM pragma_foreign_key_check").await, 0);
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(h.storage.read().pool())
        .await
        .unwrap();
    assert_eq!(journal, "wal");
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn read_pool_rejects_writes() {
    let h = Harness::new().await;
    let result = sqlx::query("DELETE FROM accounts").execute(h.storage.read().pool()).await;
    assert!(result.is_err(), "okuma havuzu yazabilmemeli");
    h.storage.shutdown().await.unwrap();
}

/// Rust enum değerlerinin tamamı SQL CHECK kısıtlarınca kabul edilmeli (ve tersi:
/// geçersiz değer reddedilmeli). Kontrol, şemadaki CHECK metninde değerin geçmesiyle yapılır.
#[tokio::test]
async fn enum_values_match_check_constraints() {
    let h = Harness::new().await;
    let sql_of = |table: &'static str| {
        let pool = h.storage.read().pool().clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?")
                .bind(table)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let check = |sql: &str, values: &[&str]| {
        for value in values {
            assert!(sql.contains(&format!("'{value}'")), "CHECK içinde '{value}' yok");
        }
    };
    let accounts = sql_of("accounts").await;
    check(&accounts, &AccountKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&accounts, &AuthKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&sql_of("folders").await, &FolderRole::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&sql_of("messages").await, &Importance::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    let queue = sql_of("sync_queue").await;
    check(&queue, &OpKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&queue, &TargetKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&queue, &CommandState::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    let runs = sql_of("import_runs").await;
    check(&runs, &rustlook_core::model::ImportSourceKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&runs, &rustlook_core::model::ImportRunState::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&sql_of("import_items").await, &rustlook_core::model::ImportItemKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    check(&sql_of("backup_schedule").await, &rustlook_core::model::BackupRunStatus::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_account_cascades_everything() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let archive = h.folder(account, "Arşiv", FolderRole::Archive).await;
    let ids = h
        .storage
        .writer()
        .ingest_messages(account, inbox, vec![common::message(1, common::T0, "a@x"), common::message(2, common::T0 + 1, "b@x")])
        .await
        .unwrap();
    h.storage.writer().move_messages(vec![ids[0]], archive).await.unwrap();
    assert!(h.count("SELECT COUNT(*) FROM sync_queue").await > 0);

    h.storage.writer().delete_account(account).await.unwrap();
    for sql in [
        "SELECT COUNT(*) FROM accounts",
        "SELECT COUNT(*) FROM folders",
        "SELECT COUNT(*) FROM messages",
        "SELECT COUNT(*) FROM threads",
        "SELECT COUNT(*) FROM sync_queue",
        "SELECT COUNT(*) FROM message_references",
    ] {
        assert_eq!(h.count(sql).await, 0, "{sql}");
    }
    assert_eq!(h.count("SELECT COUNT(*) FROM pragma_foreign_key_check").await, 0);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn database_file_is_encrypted_and_needs_the_key() {
    let h = Harness::new().await;
    h.account().await;
    h.storage.shutdown().await.unwrap();

    let path = h.dir.path().join(storage_sync::DATABASE_FILE);
    let header = std::fs::read(&path).unwrap();
    assert!(!header.starts_with(b"SQLite format 3\0"), "dosya düz SQLite olmamalı");
    let all = std::fs::read(&path).unwrap();
    assert!(!all.windows(b"test@example.com".len()).any(|w| w == b"test@example.com"), "meta veri düz metin olmamalı");

    // Yanlış anahtar: açılış kripto hatasıyla reddedilir.
    let wrong = std::sync::Arc::new(rustlook_core::ports::StaticKeyProvider::with_database_key(
        rustlook_core::ports::BlobKey::new("test-1", [7; 32], [9; 32]).unwrap(),
        [1; 32],
    ));
    let (events, _) = tokio::sync::broadcast::channel(16);
    let result = storage_sync::Storage::open(common::config(&h.dir), h.clock.clone(), wrong, events).await;
    assert!(matches!(result, Err(rustlook_core::DomainError::Crypto(_))), "{:?}", result.err());

    // Doğru anahtarla veri yerinde.
    let h = h.reopen_after_shutdown().await;
    assert_eq!(h.count("SELECT COUNT(*) FROM accounts").await, 1);
    h.storage.shutdown().await.unwrap();
}
