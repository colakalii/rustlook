//! Gerçek `storage-sync` (SQLCipher + blob deposu) üzerinde uçtan uca arama:
//! ingest → indeksleme → arama → durum değişikliği → ek metni → silme.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, FolderId, MessageId};
use rustlook_core::model::{
    AccountKind, AuthKind, BodyState, EmailAddress, FlagChange, FolderRole, Importance, MessageFlags, NewAccount,
    NewAttachment, NewFolder, NewMessage, RecipientKind,
};
use rustlook_core::ports::{BlobKey, ManualClock, StaticKeyProvider};
use search_engine::extract::{ExtractLimits, ExtractionWorker};
use search_engine::indexer::{Indexer, IndexerConfig};
use rustlook_core::secret::Secret;
use search_engine::extract::prepare_temp_dir;
use search_engine::{IndexKey, QueryContext, SearchEngine, SearchEngineConfig, SearchRequest};
use std::sync::Arc;
use storage_sync::Storage;
use tokio::sync::broadcast;

const T0: i64 = 1_797_249_600_000;

struct Env {
    _dir: tempfile::TempDir,
    storage: Arc<Storage>,
    engine: Arc<SearchEngine>,
    indexer: Indexer,
    account: AccountId,
    inbox: FolderId,
    archive: FolderId,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("k", [1; 32], [2; 32]).unwrap()));
    let (events, _) = broadcast::channel(256);
    let (storage, _) = Storage::open(StorageConfig::new(dir.path().join("data")), Arc::new(ManualClock::new(T0)), keys, events)
        .await
        .unwrap();
    let storage = Arc::new(storage);
    let account = AccountId::new();
    storage
        .writer()
        .upsert_account(NewAccount {
            id: account,
            kind: AccountKind::ImapSmtp,
            display_name: "Ben".into(),
            email_address: "ben@ornek.com".into(),
            auth_kind: AuthKind::Password,
            credential_ref: "keyring:x".into(),
            config: serde_json::json!({}),
        })
        .await
        .unwrap();
    let (inbox, archive) = (FolderId::new(), FolderId::new());
    for (id, name, role) in [(inbox, "Gelen Kutusu", FolderRole::Inbox), (archive, "Arşiv", FolderRole::Archive)] {
        storage
            .writer()
            .upsert_folder(NewFolder { id, account_id: account, parent_id: None, remote_id: None, name: name.into(), role })
            .await
            .unwrap();
    }
    let engine = Arc::new(SearchEngine::new(
        SearchEngineConfig {
            root: Some(dir.path().join("index")),
            encryption_key: Some(Arc::new(IndexKey::from_database_key(&Secret::new(vec![2; 32])).unwrap())),
            ..SearchEngineConfig::default()
        },
        storage.clone(),
    ));
    let indexer = Indexer::new(Arc::clone(&engine), storage.clone(), IndexerConfig::default());
    Env { _dir: dir, storage, engine, indexer, account, inbox, archive }
}

impl Env {
    async fn blob(&self, text: &str) -> rustlook_core::model::BlobHash {
        self.storage.store_blob(std::io::Cursor::new(text.as_bytes().to_vec())).await.unwrap().hash
    }

    async fn ingest(&self, uid: u32, subject: &str, from: &str, body: Option<&str>, html: Option<&str>) -> NewMessage {
        NewMessage {
            id: MessageId::new(),
            remote_uid: Some(uid),
            remote_id: None,
            modseq: None,
            remote_conversation_id: None,
            message_id_header: Some(format!("<{uid}@x>")),
            in_reply_to: None,
        list_unsubscribe: None,
            references: Vec::new(),
            subject: subject.into(),
            snippet: String::new(),
            from: Some(EmailAddress::new(Some("Ayşe Yılmaz"), from)),
            recipients: vec![(RecipientKind::Cc, EmailAddress::new(Some("Muhasebe"), "muhasebe@firma.com"))],
            sent_at: Some(T0),
            received_at: T0 - i64::from(uid) * 86_400_000,
            size_bytes: 2048,
            flags: MessageFlags::default(),
            importance: Importance::Normal,
            body_state: BodyState::Full,
            raw_blob: None,
            body_text_blob: match body {
                Some(b) => Some(self.blob(b).await),
                None => None,
            },
            body_html_blob: match html {
                Some(h) => Some(self.blob(h).await),
                None => None,
            },
            attachments: Vec::new(),
        }
    }

    async fn search(&self, query: &str) -> Vec<MessageId> {
        self.engine
            .search(SearchRequest { folders: Vec::new(),
                query: query.into(),
                accounts: vec![self.account],
                sort: None,
                offset: 0,
                limit: 20,
                context: QueryContext { now_ms: T0, utc_offset_minutes: 180 },
            })
            .await
            .unwrap()
            .hits
            .into_iter()
            .map(|h| h.message_id)
            .collect()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(self.storage.read().pool()).await.unwrap()
    }
}

/// İndeks dizinindeki hiçbir dosyada verilen düz metin parçaları geçmemeli.
fn assert_no_plaintext(root: &std::path::Path, needles: &[&[u8]]) {
    let mut files = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            files += 1;
            let bytes = std::fs::read(&path).unwrap();
            for needle in needles {
                assert!(!bytes.windows(needle.len()).any(|w| w == *needle), "{path:?} düz metin içeriyor");
            }
        }
    }
    assert!(files > 3, "indeks dosyaları bulunamadı");
}

#[tokio::test]
async fn ingest_index_search_extract_and_delete() {
    let e = env().await;
    let invoice = e.ingest(1, "Aralık faturası", "ayse@firma.com.tr", Some("Ödeme son günü cuma."), None).await;
    let news = e.ingest(2, "Bülten", "bulten@magaza.com", None, Some("<p>Büyük <b>indirim</b></p>")).await;
    let mut contract = e.ingest(3, "Belgeler", "hukuk@firma.com", Some("Ekte."), None).await;
    contract.attachments = vec![NewAttachment {
        mime_part_path: "2".into(),
        filename: Some("sozlesme.txt".into()),
        content_type: "text/plain".into(),
        content_id: None,
        inline: false,
        size_bytes: 40,
        blob: Some(e.blob("Gizlilik maddesi 7.2 ve cezai şart").await),
    }];
    let ids = e.storage.writer().ingest_messages(e.account, e.inbox, vec![invoice, news, contract]).await.unwrap();
    let (invoice, news, contract) = (ids[0], ids[1], ids[2]);

    let report = e.indexer.drain().await.unwrap();
    assert_eq!(report.indexed, 3, "{report:?}");
    assert_eq!(e.count("SELECT COUNT(*) FROM search_documents WHERE state <> 'indexed'").await, 0);

    assert_eq!(e.search("fatura").await, vec![invoice]);
    assert_eq!(e.search("kimden:yılmaz konu:aralık").await, vec![invoice]);
    assert_eq!(e.search("cc:muhasebe").await.len(), 3);
    assert_eq!(e.search("indirim").await, vec![news], "HTML gövde");
    assert_eq!(e.search("has:attachment").await, vec![contract]);
    assert_eq!(e.search("ek:sozlesme").await, vec![contract], "dosya adı");
    assert!(e.search("gizlilik").await.is_empty(), "ek metni henüz çıkarılmadı");

    // Ek metni çıkarılır → tetikleyici satırı pending yapar → yeniden indekslenir.
    let limits = ExtractLimits::in_data_dir(&e._dir.path().join("data"));
    let temp = limits.temp_dir.clone().unwrap();
    std::fs::create_dir_all(&temp).unwrap();
    std::fs::write(temp.join("orsx-crash-leftover"), b"Gizlilik").unwrap();
    assert_eq!(prepare_temp_dir(temp.clone()).await.unwrap(), 1, "çökme artığı silinir");
    let worker = ExtractionWorker::new(e.storage.clone(), limits, 2);
    let extracted = worker.run_once(10).await.unwrap();
    assert_eq!(extracted.done, 1);
    assert_eq!(worker.run_once(10).await.unwrap().done, 0, "tekrar işlenmez");
    assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0, "geçici dosya kalmaz");
    e.indexer.drain().await.unwrap();
    assert_eq!(e.search("gizlilik cezai").await, vec![contract]);
    e.engine.release_writers().await;
    assert_no_plaintext(&e._dir.path().join("index"), &[b"Gizlilik", b"gizlilik", b"fatura", b"sozlesme", b"indirim"]);

    // Durum filtreleri SQLite'tan: okundu, klasör; yeniden indeksleme gerekmez.
    assert_eq!(e.search("is:unread").await, vec![invoice, news, contract]);
    e.storage.writer().set_flags(vec![invoice], FlagChange { read: Some(true), ..FlagChange::default() }).await.unwrap();
    e.storage.writer().move_messages(vec![news], e.archive).await.unwrap();
    assert_eq!(e.search("is:unread").await, vec![news, contract], "taşımak okundu yapmaz");
    assert_eq!(e.search("is:unread in:inbox").await, vec![contract]);
    assert_eq!(e.search("in:archive").await, vec![news]);
    assert_eq!(e.search("klasör:\"arşiv\"").await, vec![news]);
    assert_eq!(e.search("in:inbox -is:unread").await, vec![invoice]);

    // Sunucuda silinen e-posta indeksten ve kayıtlardan kalkar.
    e.storage.writer().remove_remote_messages(e.inbox, vec![1]).await.unwrap();
    assert!(e.search("fatura").await.is_empty(), "durum kaynağı silineni hemen gizler");
    let report = e.indexer.drain().await.unwrap();
    assert_eq!(report.removed, 1, "{report:?}");
    assert_eq!(e.engine.account(e.account).await.unwrap().num_docs(), 2);
    assert_eq!(e.count("SELECT COUNT(*) FROM search_documents WHERE doc_kind = 'message'").await, 2);

    // İndeks silinip yeniden açılırsa SQLite'tan yeniden kurulur.
    e.indexer.rebuild_account(e.account).await.unwrap();
    assert_eq!(e.engine.account(e.account).await.unwrap().num_docs(), 0);
    let report = e.indexer.drain().await.unwrap();
    assert_eq!(report.indexed, 2, "{report:?}");
    assert_eq!(e.indexer.verify(&[e.account]).await.unwrap(), 0, "sağlam indeks yeniden kurulmaz");
    assert_eq!(e.search("gizlilik").await, vec![contract]);
    e.storage.shutdown().await.unwrap();
}
