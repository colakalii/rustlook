//! Entegrasyon testleri için ortak düzenek: geçici dizinde gerçek SQLite + blob deposu.

#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rustlook_core::SystemEvent;
use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, FolderId, MessageId};
use rustlook_core::model::{
    AccountKind, AuthKind, BodyState, EmailAddress, FolderRole, Importance, MessageFlags, NewAccount, NewFolder,
    NewMessage,
};
use rustlook_core::ports::{BlobKey, ManualClock, StaticKeyProvider};
use std::sync::Arc;
use storage_sync::Storage;
use storage_sync::db::ops::RecoveryReport;
use tempfile::TempDir;
use tokio::sync::broadcast;

/// Test başlangıç zamanı (epoch ms).
pub const T0: i64 = 1_765_000_000_000;

/// Açık depolama ve yardımcıları.
pub struct Harness {
    pub dir: TempDir,
    pub clock: Arc<ManualClock>,
    pub keys: Arc<StaticKeyProvider>,
    pub events: broadcast::Sender<SystemEvent>,
    pub storage: Storage,
    pub recovery: RecoveryReport,
}

pub fn test_keys() -> Arc<StaticKeyProvider> {
    Arc::new(StaticKeyProvider::new(BlobKey::new("test-1", [7; 32], [9; 32]).unwrap()))
}

pub fn config(dir: &TempDir) -> StorageConfig {
    let mut config = StorageConfig::new(dir.path());
    config.command_lease_ms = 60_000;
    config
}

impl Harness {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(T0));
        let keys = test_keys();
        let (events, _) = broadcast::channel(1024);
        let (storage, recovery) = Storage::open(config(&dir), clock.clone(), keys.clone(), events.clone())
            .await
            .unwrap();
        Self {
            dir,
            clock,
            keys,
            events,
            storage,
            recovery,
        }
    }

    /// Depolamayı kapatıp aynı dizinde yeniden açar (çökme/yeniden başlatma benzetimi).
    pub async fn reopen(self) -> Self {
        self.storage.shutdown().await.unwrap();
        let Self {
            dir, clock, keys, events, ..
        } = self;
        let (storage, recovery) = Storage::open(config(&dir), clock.clone(), keys.clone(), events.clone())
            .await
            .unwrap();
        Self {
            dir,
            clock,
            keys,
            events,
            storage,
            recovery,
        }
    }

    /// Zaten kapatılmış depolamayı aynı dizinde yeniden açar.
    pub async fn reopen_after_shutdown(self) -> Self {
        let Self {
            dir, clock, keys, events, ..
        } = self;
        let (storage, recovery) = Storage::open(config(&dir), clock.clone(), keys.clone(), events.clone())
            .await
            .unwrap();
        Self {
            dir,
            clock,
            keys,
            events,
            storage,
            recovery,
        }
    }

    pub async fn account(&self) -> AccountId {
        let id = AccountId::new();
        self.storage
            .writer()
            .upsert_account(NewAccount {
                id,
                kind: AccountKind::ImapSmtp,
                display_name: "Test".into(),
                email_address: "test@example.com".into(),
                auth_kind: AuthKind::Password,
                credential_ref: "keyring:test".into(),
                config: serde_json::json!({}),
            })
            .await
            .unwrap();
        id
    }

    pub async fn folder(&self, account_id: AccountId, name: &str, role: FolderRole) -> FolderId {
        let id = FolderId::new();
        self.storage
            .writer()
            .upsert_folder(NewFolder {
                id,
                account_id,
                parent_id: None,
                remote_id: None,
                name: name.into(),
                role,
            })
            .await
            .unwrap();
        id
    }

    pub async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(self.storage.read().pool()).await.unwrap()
    }
}

/// Asgari alanlarla sunucu e-postası.
pub fn message(uid: u32, received_at: i64, message_id: &str) -> NewMessage {
    NewMessage {
        id: MessageId::new(),
        remote_uid: Some(uid),
        remote_id: None,
        modseq: None,
        remote_conversation_id: None,
        message_id_header: Some(format!("<{message_id}>")),
        in_reply_to: None,
        list_unsubscribe: None,
        references: Vec::new(),
        subject: format!("Konu {uid}"),
        snippet: String::new(),
        from: Some(EmailAddress {
            name: Some("Gönderen".into()),
            address: "sender@example.com".into(),
        }),
        recipients: Vec::new(),
        sent_at: Some(received_at),
        received_at,
        size_bytes: 1024,
        flags: MessageFlags::default(),
        importance: Importance::Normal,
        body_state: BodyState::Headers,
        raw_blob: None,
        body_text_blob: None,
        body_html_blob: None,
        attachments: Vec::new(),
    }
}

/// Sıkıştırılamaz, belirlenimci test verisi (xorshift).
pub fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.max(1);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(len);
    out
}
