//! Okuma bölmesinde ekler: farklı istemcilerin ürettiği MIME biçimlerinde ekler
//! listelenmeli; yalnızca gövdede gerçekten gösterilen satır içi görseller
//! listeden düşmeli.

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

const PDF: &str = "JVBERi0xLjQKJcfsj6IKMSAwIG9iago8PD4+CmVuZG9iagp0cmFpbGVyCjw8Pj4KJSVFT0YK";
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// (konu, ham ileti, listede görünmesi gereken ek adları)
fn samples() -> Vec<(&'static str, String, Vec<&'static str>)> {
    vec![
        (
            "gmail",
            format!(
                "From: a@gmail.com\r\nSubject: gmail\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"B1\"\r\n\r\n\
--B1\r\nContent-Type: multipart/alternative; boundary=\"B2\"\r\n\r\n\
--B2\r\nContent-Type: text/plain; charset=\"UTF-8\"\r\n\r\nMerhaba\r\n\
--B2\r\nContent-Type: text/html; charset=\"UTF-8\"\r\n\r\n<div>Merhaba</div>\r\n--B2--\r\n\
--B1\r\nContent-Type: application/pdf; name=\"Teklif.pdf\"\r\nContent-Disposition: attachment; filename=\"Teklif.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\nContent-ID: <f_m1abc>\r\nX-Attachment-Id: f_m1abc\r\n\r\n{PDF}\r\n\
--B1\r\nContent-Type: image/png; name=\"foto.png\"\r\nContent-Disposition: attachment; filename=\"foto.png\"\r\n\
Content-Transfer-Encoding: base64\r\nContent-ID: <f_m1abd>\r\n\r\n{PNG}\r\n--B1--\r\n"
            ),
            vec!["Teklif.pdf", "foto.png"],
        ),
        (
            "outlook",
            format!(
                "From: b@firma.com\r\nSubject: outlook\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"O1\"\r\n\r\n\
--O1\r\nContent-Type: multipart/related; boundary=\"O2\"; type=\"text/html\"\r\n\r\n\
--O2\r\nContent-Type: text/html; charset=\"utf-8\"\r\n\r\n<p>Logo: <img src=\"cid:image001.png@01DB\"></p>\r\n\
--O2\r\nContent-Type: image/png; name=\"image001.png\"\r\nContent-Description: image001.png\r\n\
Content-Disposition: inline; filename=\"image001.png\"; size=70\r\nContent-ID: <image001.png@01DB>\r\nContent-Transfer-Encoding: base64\r\n\r\n{PNG}\r\n\
--O2\r\nContent-Type: image/png; name=\"image002.png\"\r\nContent-Disposition: inline; filename=\"image002.png\"\r\n\
Content-ID: <image002.png@01DB>\r\nContent-Transfer-Encoding: base64\r\n\r\n{PNG}\r\n--O2--\r\n\
--O1\r\nContent-Type: application/vnd.openxmlformats-officedocument.spreadsheetml.sheet; name=\"Fiyat Listesi.xlsx\"\r\n\
Content-Description: Fiyat Listesi.xlsx\r\nContent-Disposition: attachment; filename=\"=?utf-8?B?Rml5YXQgTGlzdGVzaS54bHN4?=\"; size=50\r\n\
Content-Transfer-Encoding: base64\r\n\r\n{PDF}\r\n--O1--\r\n"
            ),
            // image002 gövdede kullanılmıyor: Outlook gibi ek olarak gösterilmeli.
            vec!["Fiyat Listesi.xlsx", "image002.png"],
        ),
        (
            "apple",
            format!(
                "From: c@icloud.com\r\nSubject: apple\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"A1\"\r\n\r\n\
--A1\r\nContent-Type: text/html; charset=us-ascii\r\n\r\n<div>Ekte</div>\r\n\
--A1\r\nContent-Disposition: inline; filename=Rapor.pdf\r\nContent-Type: application/pdf; x-unix-mode=0644; name=\"Rapor.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\n{PDF}\r\n\
--A1\r\nContent-Type: text/html; charset=us-ascii\r\n\r\n<div>Son</div>\r\n--A1--\r\n"
            ),
            vec!["Rapor.pdf"],
        ),
        (
            "nameonly",
            format!(
                "From: d@ornek.com\r\nSubject: nameonly\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"N1\"\r\n\r\n\
--N1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nFatura ekte\r\n\
--N1\r\nContent-Type: application/pdf; name=\"Fatura.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{PDF}\r\n\
--N1\r\nContent-Type: text/plain; charset=utf-8; name=\"notlar.txt\"\r\n\r\nnot\r\n--N1--\r\n"
            ),
            vec!["Fatura.pdf", "notlar.txt"],
        ),
    ]
}

#[tokio::test]
async fn reader_lists_attachments_from_common_clients() {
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
    let store: Arc<dyn MailSyncStore> = storage.clone();
    let samples = samples();
    for (i, (_, raw, _)) in samples.iter().enumerate() {
        let meta = mail_protocols::ingest::RemoteMeta {
            uid: 0,
            flags: MessageFlags::default(),
            modseq: None,
            received_at: Some(T0 + i64::try_from(i).unwrap() * 1000),
            size: raw.len() as u64,
        };
        let mut message = mail_protocols::ingest::ingest_full(
            &store,
            Box::pin(std::io::Cursor::new(raw.clone().into_bytes())),
            meta,
            &parser_engine::ParseLimits::default(),
            T0,
        )
        .await
        .unwrap();
        message.remote_uid = None;
        storage.writer().ingest_messages(account, inbox, vec![message]).await.unwrap();
    }
    let runtime = AppRuntime::start(RuntimeDeps {
        storage: storage.clone(),
        events,
        clock,
        keys,
        secrets: Arc::new(MemorySecrets::default()),
        search: None,
    })
    .await
    .unwrap();

    let listed = call(&runtime, json!({"cmd": "list_messages", "args": {"folder_id": inbox, "limit": 50}})).await;
    let items = data(&listed)["items"].as_array().unwrap().clone();
    for (subject, _, expected) in &samples {
        let item = items.iter().find(|m| m["subject"] == *subject).unwrap();
        assert_eq!(item["has_attachments"], true, "{subject}: liste ataç göstermeli");
        let opened = call(&runtime, json!({"cmd": "open_message", "args": {"message_id": item["id"]}})).await;
        let view = data(&opened);
        let mut shown: Vec<String> = view["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["inline"] != true)
            .map(|a| a["filename"].as_str().unwrap_or("?").to_owned())
            .collect();
        shown.sort();
        let mut want: Vec<String> = expected.iter().map(|s| (*s).to_owned()).collect();
        want.sort();
        assert_eq!(shown, want, "{subject}: {view}");
    }
}
