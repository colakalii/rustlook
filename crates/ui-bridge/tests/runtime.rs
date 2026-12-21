//! Bileşim kökü uçtan uca: JSON köprüsü, imleçli sayfalama, okuma bölmesi
//! temizliği, arama (açılışta dizin doğrulama + indeksleme), kısayollar,
//! yedek ayarı ve UI olayları.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{AccountKind, AuthKind, FolderRole, MessageFlags, NewAccount, NewFolder};
use rustlook_core::ports::{BlobKey, MailSyncStore, ManualClock, StaticKeyProvider};
use rustlook_core::secret::{Secret, SecretKey, SecretStore};
use rustlook_core::{DomainResult, SystemEvent};
use search_engine::{IndexKey, SearchEngine, SearchEngineConfig};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use storage_sync::Storage;
use tokio::sync::broadcast;
use ui_bridge::bridge::contract::UiEvent;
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
async fn bridge_end_to_end() {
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
    for i in 0..3_i64 {
        let raw = format!(
            "From: Ayşe <ayse@firma.com>\r\nSubject: Rapor {i}\r\nMessage-ID: <r{i}@firma.com>\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
<p onclick=\"x()\">Bütçe raporu {i}</p><script>alert(1)</script><img src=\"https://iz.example/p.gif\">"
        );
        let meta = mail_protocols::ingest::RemoteMeta {
            uid: 0,
            flags: MessageFlags::default(),
            modseq: None,
            received_at: Some(T0 + i * 1000),
            size: raw.len() as u64,
        };
        let mut message =
            mail_protocols::ingest::ingest_full(&store, Box::pin(std::io::Cursor::new(raw.into_bytes())), meta, &parser_engine::ParseLimits::default(), T0)
                .await
                .unwrap();
        message.remote_uid = None;
        storage.writer().ingest_messages(account, inbox, vec![message]).await.unwrap();
    }

    let search = Arc::new(SearchEngine::new(
        SearchEngineConfig {
            root: Some(dir.path().join("index")),
            encryption_key: Some(Arc::new(IndexKey::from_database_key(&Secret::new(vec![2; 32])).unwrap())),
            ..SearchEngineConfig::default()
        },
        storage.clone(),
    ));
    let runtime = AppRuntime::start(RuntimeDeps {
        storage: storage.clone(),
        events,
        clock: clock.clone(),
        keys,
        secrets: Arc::new(MemorySecrets::default()),
        search: Some(search),
    })
    .await
    .unwrap();
    let mut ui = runtime.subscribe();

    // Hesap ve klasör ağacı.
    let accounts = call(&runtime, json!({"cmd": "list_accounts"})).await;
    assert_eq!(data(&accounts)[0]["email_address"], "ben@ornek.com");
    let folders = call(&runtime, json!({"cmd": "list_folders", "args": {"account_id": account}})).await;
    assert_eq!((data(&folders)[0]["unread"].as_u64(), data(&folders)[0]["role"].as_str()), (Some(3), Some("inbox")));

    // İmleçli sayfalama: 2 + 1, yeniden eskiye.
    let first = call(&runtime, json!({"cmd": "list_messages", "args": {"folder_id": inbox, "limit": 2}})).await;
    let page = data(&first);
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][0]["subject"], "Rapor 2");
    let cursor = page["next"].as_str().unwrap().to_owned();
    let second = call(&runtime, json!({"cmd": "list_messages", "args": {"folder_id": inbox, "cursor": cursor, "limit": 2}})).await;
    assert_eq!(data(&second)["items"][0]["subject"], "Rapor 0");
    assert!(data(&second)["next"].is_null());
    let bad = call(&runtime, json!({"cmd": "list_messages", "args": {"folder_id": inbox, "cursor": "çöp"}})).await;
    assert_eq!((bad["ok"].as_bool(), bad["error"]["code"].as_str()), (Some(false), Some("invalid")));

    // Okuma bölmesi: betik/olay öznitelikleri ve takip görseli temizlenir.
    let id = data(&first)["items"][0]["id"].clone();
    let opened = call(&runtime, json!({"cmd": "open_message", "args": {"message_id": id}})).await;
    let html = data(&opened)["html"].as_str().unwrap();
    assert!(html.contains("Bütçe raporu 2"));
    assert!(!html.contains("script") && !html.contains("onclick") && !html.contains("iz.example"), "{html}");

    // Bayrak → commit olayı UI'ya akar.
    let flagged = call(&runtime, json!({"cmd": "set_flags", "args": {"message_ids": [id], "change": {"read": true}}})).await;
    assert_eq!(flagged["data"]["kind"], "done");
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(UiEvent::Changed(SystemEvent::FolderChanged { folder_id, .. })) = ui.recv().await {
                return folder_id;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(event, inbox);

    // Arama: açılışta doğrulanan dizin arka planda doldurulur.
    let mut found = 0;
    for _ in 0..50 {
        let reply = call(&runtime, json!({"cmd": "search", "args": {"query": "bütçe"}})).await;
        found = data(&reply)["items"].as_array().map_or(0, Vec::len);
        if found == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(found, 3);

    // Kısayollar: bağlam + akor.
    let reply = call(&runtime, json!({"cmd": "resolve_shortcut", "args": {"context": "message_list", "chord": "Ctrl+Shift+R"}})).await;
    assert_eq!(data(&reply), "reply_all");

    // Yedek ayarı: parola kasaya, dönüşte parola yok; "şimdi yedekle".
    let backup_dir = dir.path().join("yedekler");
    let save = json!({"cmd": "save_backup_schedule", "args": {
        "schedule": {"enabled": true, "interval_hours": 24, "target_dir": backup_dir, "keep_count": 3},
        "passphrase": "çok-gizli-parola"}});
    assert_eq!(call(&runtime, save).await["ok"], true);
    let schedule = call(&runtime, json!({"cmd": "get_backup_schedule"})).await;
    assert!(!schedule.to_string().contains("çok-gizli"));
    assert_eq!(data(&schedule)["keep_count"], 3);

    // Yazma penceresi: alıcı denetimi, gönderim Giden Kutusu'na, yanıt zinciri.
    let empty = call(&runtime, json!({"cmd": "send_message", "args": {"draft": {"account_id": account, "to": ["yanlış"], "subject": "x", "body_text": "y"}}})).await;
    assert_eq!(empty["error"]["code"], "invalid");
    let sent = call(&runtime, json!({"cmd": "send_message", "args": {"draft": {
        "account_id": account, "to": ["Ayşe <ayse@ornek.com>"], "bcc": ["gizli@ornek.com"],
        "subject": "Re: Rapor 2", "body_text": "Teşekkürler", "reply_to": id}}})).await;
    let queued = data(&sent)["message_id"].clone();
    let folders = call(&runtime, json!({"cmd": "list_folders", "args": {"account_id": account}})).await;
    let outbox = data(&folders).as_array().unwrap().iter().find(|f| f["role"] == "outbox").unwrap()["id"].clone();
    let listed = call(&runtime, json!({"cmd": "list_messages", "args": {"folder_id": outbox}})).await;
    assert_eq!(data(&listed)["items"][0]["id"], queued);
    let opened = call(&runtime, json!({"cmd": "open_message", "args": {"message_id": queued}})).await;
    assert!(!opened.to_string().contains("gizli@ornek.com"), "Bcc başlığı yazılmamalı");

    // İmzalı HTML gönderim: logo satır içi parça olur, metin sürümü de gider.
    let logo = "iVBORw0KGgoAAAANSUhEUg==";
    let html_sent = call(&runtime, json!({"cmd": "send_message", "args": {"draft": {
        "account_id": account, "to": ["ayse@ornek.com"], "subject": "İmzalı", "body_text": "Merhaba\n\nDeniz Kaya",
        "body_html": format!("<p>Merhaba</p><div><b>Deniz Kaya</b><img src=\"data:image/png;base64,{logo}\"></div>")}}})).await;
    let html_id = data(&html_sent)["message_id"].clone();
    let opened = call(&runtime, json!({"cmd": "open_message", "args": {"message_id": html_id}})).await;
    let shown = data(&opened)["html"].as_str().unwrap_or_default().to_owned();
    assert!(shown.contains("Deniz Kaya"), "{shown}");
    let parts = data(&opened)["attachments"].as_array().unwrap();
    assert!(parts.iter().any(|a| a["content_id"].as_str().is_some_and(|c| c.starts_with("img1.")) && a["inline"] == true), "{parts:?}");

    // Takip bayrağı + anımsatıcı; bayrak kalkınca takip de kalkar.
    let due = T0 + 86_400_000;
    let follow = call(&runtime, json!({"cmd": "set_follow_up", "args": {"message_id": id, "due_at": due, "reminder_at": due - 3_600_000}})).await;
    assert_eq!(data(&follow)["due_at"], due);
    assert_eq!(data(&follow)["reminder_at"], due - 3_600_000);
    let listed = call(&runtime, json!({"cmd": "list_follow_ups"})).await;
    assert_eq!(data(&listed)[0]["message"]["id"], id);
    assert_eq!(data(&listed)[0]["message"]["flags"]["flagged"], true);
    let unflag = json!({"cmd": "set_flags", "args": {"message_ids": [id], "change": {"flagged": false}}});
    assert_eq!(call(&runtime, unflag).await["ok"], true);
    assert_eq!(*data(&call(&runtime, json!({"cmd": "get_follow_up", "args": {"message_id": id}})).await), Value::Null);

    // Klasörler: oluştur (alt klasörüyle), yeniden adlandır, sil → iletiler Silinmiş Öğeler'e.
    let trash = FolderId::new();
    storage
        .writer()
        .upsert_folder(NewFolder { id: trash, account_id: account, parent_id: None, remote_id: None, name: "Silinmiş Öğeler".into(), role: FolderRole::Trash })
        .await
        .unwrap();
    let made = call(&runtime, json!({"cmd": "create_folder", "args": {"account_id": account, "name": "Projeler"}})).await;
    let projects = data(&made)["folder_id"].clone();
    let child = call(&runtime, json!({"cmd": "create_folder", "args": {"account_id": account, "parent_id": projects, "name": "Bütçe"}})).await;
    let child = data(&child)["folder_id"].clone();
    assert_eq!(call(&runtime, json!({"cmd": "create_folder", "args": {"account_id": account, "name": "  "}})).await["error"]["code"], "invalid");
    assert_eq!(call(&runtime, json!({"cmd": "rename_folder", "args": {"folder_id": projects, "name": "Projeler 2027"}})).await["ok"], true);
    assert_eq!(call(&runtime, json!({"cmd": "rename_folder", "args": {"folder_id": inbox, "name": "x"}})).await["error"]["code"], "invalid");
    let moved = json!({"cmd": "move_messages", "args": {"message_ids": [id], "folder_id": child}});
    assert_eq!(call(&runtime, moved).await["ok"], true);
    let tree = call(&runtime, json!({"cmd": "list_folders", "args": {"account_id": account}})).await;
    assert!(data(&tree).as_array().unwrap().iter().any(|f| f["name"] == "Projeler 2027"));
    assert_eq!(call(&runtime, json!({"cmd": "delete_folder", "args": {"folder_id": projects}})).await["ok"], true);
    let tree = call(&runtime, json!({"cmd": "list_folders", "args": {"account_id": account}})).await;
    assert!(!data(&tree).as_array().unwrap().iter().any(|f| f["id"] == projects || f["id"] == child));
    let in_trash = call(&runtime, json!({"cmd": "list_messages", "args": {"folder_id": trash}})).await;
    assert_eq!(data(&in_trash)["items"][0]["id"], id, "silinen klasörün iletisi Silinmiş Öğeler'de");
    assert_eq!(call(&runtime, json!({"cmd": "delete_folder", "args": {"folder_id": inbox}})).await["error"]["code"], "invalid");

    // Kurallar: kaydet, listele, sil.
    let rule = json!({"name": "Faturalar", "enabled": true, "conditions": [{"field": "subject", "operator": "contains", "value": "fatura"}],
        "actions": [{"type": "move_to_folder", "folder_id": inbox}, {"type": "mark_read"}]});
    let saved = call(&runtime, json!({"cmd": "save_rule", "args": {"rule": rule}})).await;
    let rule_id = data(&saved)["rule_id"].clone();
    let rules = call(&runtime, json!({"cmd": "list_rules"})).await;
    assert_eq!(data(&rules)[0]["name"], "Faturalar");
    assert_eq!(data(&rules)[0]["actions"].as_array().unwrap().len(), 2);
    let invalid = call(&runtime, json!({"cmd": "save_rule", "args": {"rule": {"name": "", "enabled": true, "conditions": [], "actions": []}}})).await;
    assert_eq!(invalid["error"]["code"], "invalid");
    assert_eq!(call(&runtime, json!({"cmd": "delete_rule", "args": {"rule_id": rule_id}})).await["ok"], true);
    assert!(data(&call(&runtime, json!({"cmd": "list_rules"})).await).as_array().unwrap().is_empty());

    // Hesap: eksik ayar sınanmadan reddedilir; PST: olmayan dosya.
    let draft = json!({"kind": "imap_smtp", "display_name": "", "email_address": "ben@ornek.com", "username": "",
        "incoming": {"host": "", "port": 993, "security": "tls"}, "smtp": {"host": "smtp.ornek.com", "port": 587, "security": "start_tls"}});
    let tested = call(&runtime, json!({"cmd": "test_account", "args": {"draft": draft, "password": "p"}})).await;
    assert_eq!(tested["error"]["code"], "invalid");
    let pst = call(&runtime, json!({"cmd": "import_pst", "args": {"path": dir.path().join("yok.pst")}})).await;
    assert_eq!(pst["error"]["code"], "invalid");
    let statuses = call(&runtime, json!({"cmd": "account_statuses"})).await;
    assert_eq!(statuses["ok"], true);

    // Bilinmeyen komut açık hata verir.
    let unknown = call(&runtime, json!({"cmd": "format_disk"})).await;
    assert_eq!(unknown["error"]["code"], "invalid");

    runtime.shutdown().await.unwrap();
}
