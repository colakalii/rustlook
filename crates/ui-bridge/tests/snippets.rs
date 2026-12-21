//! Önizleme: UTF-8 bildirip ham Windows baytı (0xA0 vb.) içeren iletiler
//! "�" göstermemeli; eski sürümde bozuk kaydedilmiş önizlemeler onarılmalı.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{AccountKind, AuthKind, FolderRole, MessageFlags, NewAccount, NewFolder};
use rustlook_core::ports::{BlobKey, MailSyncStore, ManualClock, StaticKeyProvider};
use rustlook_core::secret::{Secret, SecretKey, SecretStore};
use rustlook_core::{DomainResult, SystemEvent};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use storage_sync::Storage;
use tokio::sync::broadcast;
use ui_bridge::runtime::{AppRuntime, RuntimeDeps};

const T0: i64 = 1_798_000_000_000;

#[derive(Default)]
struct MemorySecrets(Mutex<HashMap<String, Vec<u8>>>);

#[async_trait::async_trait]
impl SecretStore for MemorySecrets {
    async fn get(&self, key: &SecretKey) -> DomainResult<Option<Secret>> {
        Ok(self.0.lock().unwrap().get(&key.to_string()).cloned().map(Secret::new))
    }
    async fn set(&self, key: &SecretKey, secret: &Secret) -> DomainResult<()> {
        self.0.lock().unwrap().insert(key.to_string(), secret.expose().to_vec());
        Ok(())
    }
    async fn delete(&self, key: &SecretKey) -> DomainResult<bool> {
        Ok(self.0.lock().unwrap().remove(&key.to_string()).is_some())
    }
}

async fn call(runtime: &AppRuntime, request: Value) -> Value {
    let text = runtime.dispatch_json(&request.to_string()).await;
    serde_json::from_str(&text).unwrap()
}

fn data(reply: &Value) -> &Value {
    assert_eq!(reply["ok"], true, "{reply}");
    &reply["data"]["data"]
}


#[tokio::test]
async fn stray_codepage_bytes_do_not_show_replacement_chars() {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("k", [1; 32], [2; 32]).unwrap()));
    let clock = Arc::new(ManualClock::new(T0));
    let (events, _) = broadcast::channel::<SystemEvent>(1024);
    let (storage, _) = Storage::open(StorageConfig::new(dir.path().join("data")), clock.clone(), keys.clone(), events.clone()).await.unwrap();
    let storage = Arc::new(storage);
    let account = AccountId::new();
    storage
        .writer()
        .upsert_account(NewAccount {
            id: account,
            kind: AccountKind::Pop3Smtp,
            display_name: "Ben".into(),
            email_address: "ben@ornek.com".into(),
            auth_kind: AuthKind::Password,
            credential_ref: "keyring:x".into(),
            config: json!({}),
        })
        .await
        .unwrap();
    let inbox = FolderId::new();
    storage
        .writer()
        .upsert_folder(NewFolder { id: inbox, account_id: account, parent_id: None, remote_id: None, name: "Gelen Kutusu".into(), role: FolderRole::Inbox })
        .await
        .unwrap();
    let mut raw = b"From: o@firma.com\r\nSubject: fiyat\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=\"utf-8\"\r\nContent-Transfer-Encoding: 8bit\r\n\r\n".to_vec();
    raw.extend_from_slice(b"\xA0 Say\xC4\xB1n\xA0Samet Bey Merhaba,\xA0 Emre Bey ile g\xC3\xB6r\xC3\xBC\xC5\x9Fmemize istinaden\r\n");
    let store: Arc<dyn MailSyncStore> = storage.clone();
    let meta = mail_protocols::ingest::RemoteMeta { uid: 0, flags: MessageFlags::default(), modseq: None, received_at: Some(T0), size: raw.len() as u64 };
    let mut message = mail_protocols::ingest::ingest_full(&store, Box::pin(std::io::Cursor::new(raw)), meta, &parser_engine::ParseLimits::default(), T0)
        .await
        .unwrap();
    message.remote_uid = None;
    assert_eq!(message.snippet, "Sayın Samet Bey Merhaba, Emre Bey ile görüşmemize istinaden");
    let id = storage.writer().ingest_messages(account, inbox, vec![message]).await.unwrap()[0];

    // Eski sürümün kaydettiği bozuk önizleme → açılış onarımı düzeltir.
    storage.writer().repair_message_body(id, "\u{fffd} Sayın \u{fffd}Samet".into(), None, None).await.unwrap();
    let fixed = ui_bridge::app::repair::repair_broken_snippets(storage.clone(), T0).await.unwrap();
    assert_eq!(fixed, 1);
    let runtime = AppRuntime::start(RuntimeDeps { storage: storage.clone(), events, clock, keys, secrets: Arc::new(MemorySecrets::default()), search: None })
        .await
        .unwrap();
    let listed = call(&runtime, json!({"cmd": "list_messages", "args": {"folder_id": inbox, "limit": 50}})).await;
    let snippet = data(&listed)["items"][0]["snippet"].as_str().unwrap().to_owned();
    assert!(!snippet.contains('\u{fffd}'), "{snippet}");
    assert!(snippet.starts_with("Sayın Samet Bey"), "{snippet}");
    let opened = call(&runtime, json!({"cmd": "open_message", "args": {"message_id": id}})).await;
    assert!(!data(&opened).to_string().contains('\u{fffd}'));
}
