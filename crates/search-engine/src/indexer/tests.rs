//! İndeksleyici + motor uçtan uca testleri (bellek içi kaynak).

use super::*;
use crate::document::MessageDocument;
use crate::engine::{SearchEngineConfig, SearchRequest, SortOrder};
use crate::ports::{BodySource, LoadedMessage, PendingDoc};
use crate::query::QueryContext;
use crate::state::{MessageState, MessageStateSource};
use rustlook_core::DomainError;
use rustlook_core::ids::FolderId;
use std::collections::HashMap;
use std::sync::Mutex;
use uuid::Uuid;

const NOW: i64 = 1_797_249_600_000; // 2026-12-14T12:00Z
const DAY: i64 = 86_400_000;
const CTX: QueryContext = QueryContext { now_ms: NOW, utc_offset_minutes: 180 };

#[derive(Clone)]
struct Mail {
    account: AccountId,
    fields: MessageDocument,
    body: String,
    html: bool,
    attachment_texts: Vec<String>,
    state: MessageState,
}

#[derive(Debug, Clone)]
struct Row {
    account: AccountId,
    rev: i64,
    indexed_rev: Option<i64>,
    deleted: bool,
    failed: bool,
}

#[derive(Default)]
struct Inner {
    mails: HashMap<MessageId, Mail>,
    attachments: HashMap<Uuid, MessageId>,
    rows: Vec<(DocRef, Row)>,
    broken: Vec<MessageId>,
    resets: u32,
}

#[derive(Default)]
struct Mem(Mutex<Inner>);

impl Mem {
    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    fn touch(inner: &mut Inner, doc: DocRef, account: AccountId, deleted: bool) {
        if let Some((_, row)) = inner.rows.iter_mut().find(|(d, _)| *d == doc) {
            row.rev += 1;
            row.deleted = deleted;
            row.failed = false;
        } else {
            inner.rows.push((doc, Row { account, rev: 1, indexed_rev: None, deleted, failed: false }));
        }
    }

    fn add(&self, mail: Mail) -> MessageId {
        let id = MessageId::new();
        self.with(|i| {
            let account = mail.account;
            i.mails.insert(id, mail);
            Self::touch(i, DocRef { kind: DocKind::Message, id: id.as_uuid() }, account, false);
        });
        id
    }

    fn delete(&self, id: MessageId) {
        self.with(|i| {
            let account = i.mails.remove(&id).map(|m| m.account).unwrap();
            Self::touch(i, DocRef { kind: DocKind::Message, id: id.as_uuid() }, account, true);
        });
    }

    fn add_attachment_text(&self, id: MessageId, text: &str) {
        self.with(|i| {
            let mail = i.mails.get_mut(&id).unwrap();
            mail.attachment_texts.push(text.into());
            let account = mail.account;
            let att = Uuid::now_v7();
            i.attachments.insert(att, id);
            Self::touch(i, DocRef { kind: DocKind::Attachment, id: att }, account, false);
        });
    }

    fn set_read(&self, id: MessageId, read: bool) {
        self.with(|i| i.mails.get_mut(&id).unwrap().state.read = read);
    }
}

fn reader(text: &str) -> BoxedAsyncRead {
    Box::pin(std::io::Cursor::new(text.as_bytes().to_vec()))
}

#[async_trait::async_trait]
impl SearchSource for Mem {
    async fn accounts_with_work(&self) -> DomainResult<Vec<AccountId>> {
        let mut out: Vec<AccountId> = self.with(|i| {
            i.rows
                .iter()
                .filter(|(_, r)| !r.failed && (r.deleted || r.indexed_rev != Some(r.rev)))
                .map(|(_, r)| r.account)
                .collect()
        });
        out.sort();
        out.dedup();
        Ok(out)
    }

    async fn pending(&self, account_id: AccountId, limit: u32) -> DomainResult<Vec<PendingDoc>> {
        Ok(self.with(|i| {
            i.rows
                .iter()
                .filter(|(_, r)| r.account == account_id && !r.failed && (r.deleted || r.indexed_rev != Some(r.rev)))
                .take(limit as usize)
                .map(|(doc, r)| PendingDoc { doc: *doc, source_rev: r.rev, deleted: r.deleted })
                .collect()
        }))
    }

    async fn load_message(&self, doc: DocRef) -> DomainResult<Option<LoadedMessage>> {
        self.with(|i| {
            let id = match doc.kind {
                DocKind::Message => MessageId::from_uuid(doc.id),
                DocKind::Attachment => match i.attachments.get(&doc.id) {
                    Some(id) => *id,
                    None => return Ok(None),
                },
                _ => return Ok(None),
            };
            if i.broken.contains(&id) {
                return Err(DomainError::Integrity("bozuk blob".into()));
            }
            Ok(i.mails.get(&id).map(|m| LoadedMessage {
                message_id: id,
                fields: m.fields.clone(),
                body: if m.html { BodySource::Html(reader(&m.body)) } else { BodySource::Text(reader(&m.body)) },
                attachment_texts: m.attachment_texts.iter().map(|t| reader(t)).collect(),
            }))
        })
    }

    async fn mark_indexed(&self, marks: Vec<IndexMark>) -> DomainResult<()> {
        self.with(|i| {
            for mark in marks {
                if mark.removed {
                    i.rows.retain(|(d, r)| !(*d == mark.doc && r.rev == mark.source_rev));
                } else if let Some((_, row)) = i.rows.iter_mut().find(|(d, r)| *d == mark.doc && r.rev == mark.source_rev) {
                    row.indexed_rev = Some(mark.source_rev);
                }
            }
        });
        Ok(())
    }

    async fn mark_failed(&self, doc: DocRef, _error: String) -> DomainResult<()> {
        self.with(|i| {
            if let Some((_, row)) = i.rows.iter_mut().find(|(d, _)| *d == doc) {
                row.failed = true;
            }
        });
        Ok(())
    }

    async fn reset_account(&self, account_id: AccountId) -> DomainResult<()> {
        self.with(|i| {
            i.resets += 1;
            for (_, row) in i.rows.iter_mut().filter(|(_, r)| r.account == account_id) {
                row.indexed_rev = None;
            }
        });
        Ok(())
    }
}

#[async_trait::async_trait]
impl MessageStateSource for Mem {
    async fn states(&self, ids: &[MessageId]) -> DomainResult<HashMap<MessageId, MessageState>> {
        Ok(self.with(|i| ids.iter().filter_map(|id| Some((*id, i.mails.get(id)?.state.clone()))).collect()))
    }
}

fn mail(account: AccountId, subject: &str, from: &str, body: &str, days_ago: i64) -> Mail {
    Mail {
        account,
        fields: MessageDocument {
            subject: subject.into(),
            from: from.into(),
            to: vec!["Ben <ben@ornek.com>".into()],
            date_ms: NOW - days_ago * DAY,
            size_bytes: 10_000,
            ..MessageDocument::default()
        },
        body: body.into(),
        html: false,
        attachment_texts: Vec::new(),
        state: MessageState {
            account_id: account,
            folder_id: FolderId::new(),
            folder_role: Some("inbox".into()),
            folder_name: "Gelen Kutusu".into(),
            read: true,
            flagged: false,
            answered: false,
            draft: false,
            categories: Vec::new(),
        },
    }
}

struct Fixture {
    mem: Arc<Mem>,
    engine: Arc<SearchEngine>,
    indexer: Indexer,
    a: AccountId,
    b: AccountId,
}

fn fixture(config: SearchEngineConfig) -> Fixture {
    let mem = Arc::new(Mem::default());
    let engine = Arc::new(SearchEngine::new(config, mem.clone()));
    let indexer = Indexer::new(Arc::clone(&engine), mem.clone(), IndexerConfig { batch_size: 3, ..IndexerConfig::default() });
    Fixture { mem, engine, indexer, a: AccountId::new(), b: AccountId::new() }
}

impl Fixture {
    async fn search(&self, query: &str) -> Vec<MessageId> {
        self.search_page(query, 0, 50).await.0
    }

    async fn search_page(&self, query: &str, offset: usize, limit: usize) -> (Vec<MessageId>, bool) {
        let page = self
            .engine
            .search(SearchRequest { folders: Vec::new(),
                query: query.into(),
                accounts: vec![self.a, self.b],
                sort: None,
                offset,
                limit,
                context: CTX,
            })
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"));
        (page.hits.iter().map(|h| h.message_id).collect(), page.has_more)
    }
}

#[tokio::test]
async fn query_language_end_to_end() {
    let f = fixture(SearchEngineConfig::default());
    let invoice = f.mem.add(mail(f.a, "Aralık faturası", "Ayşe Yılmaz <ayse@firma.com.tr>", "Ödeme son günü cuma.", 1));
    let offer = f.mem.add(mail(f.a, "Yıllık bakım teklifi", "Mehmet <mehmet@tedarik.com>", "Fiyat teklifimiz ektedir.", 10));
    let mut big = mail(f.b, "Kampanya", "Bülten <bulten@magaza.com>", "<p>Büyük &amp; indirim</p><script>x</script>", 40);
    big.html = true;
    big.fields.size_bytes = 8 * 1024 * 1024;
    big.fields.has_attachments = true;
    big.fields.attachment_names = vec!["katalog.pdf".into()];
    big.state.read = false;
    let big = f.mem.add(big);
    f.mem.set_read(offer, false);

    let report = f.indexer.drain().await.unwrap();
    assert_eq!(report.indexed, 3);
    assert_eq!(report.rebuilt, 2, "iki yeni hesap indeksi");

    assert_eq!(f.search("fatura").await, vec![invoice], "önek: faturası");
    assert_eq!(f.search("FATURASI").await, vec![invoice], "büyük harf");
    assert_eq!(f.search("faturasi").await, vec![invoice], "ASCII katlama");
    assert_eq!(f.search("tekilfi~").await, vec![offer], "bulanık");
    assert_eq!(f.search("from:ayşe").await, vec![invoice]);
    assert_eq!(f.search("kimden:ayse@firma.com.tr").await, vec![invoice]);
    assert_eq!(f.search("has:attachment").await, vec![big]);
    assert_eq!(f.search("ek:katalog").await, vec![big]);
    assert_eq!(f.search("indirim").await, vec![big], "HTML gövde");
    assert!(f.search("script").await.is_empty() || f.search("x").await.is_empty());
    assert_eq!(f.search("is:unread").await, vec![offer, big], "tarih sıralı (yeni→eski)");
    assert_eq!(f.search("is:unread teklif").await, vec![offer]);
    assert_eq!(f.search("newer_than:7d").await, vec![invoice]);
    assert_eq!(f.search("before:2026-12-01").await, vec![big]);
    assert_eq!(f.search("size:>5mb").await, vec![big]);
    assert_eq!(f.search("\"son günü\"").await, vec![invoice]);
    assert!(f.search("\"günü son\"").await.is_empty(), "ifade sırası");
    assert_eq!(f.search("(teklif OR fatura) -yıllık").await, vec![invoice]);
    assert_eq!(f.search("in:inbox -is:unread").await, vec![invoice]);

    // Durum değişikliği yeniden indeksleme gerektirmez.
    f.mem.set_read(offer, true);
    assert!(f.search("is:unread teklif").await.is_empty());
}

#[tokio::test]
async fn multi_account_isolation_merge_and_paging() {
    let f = fixture(SearchEngineConfig { candidate_batch: 2, ..SearchEngineConfig::default() });
    let mut ids = Vec::new();
    for day in 0..6 {
        let account = if day % 2 == 0 { f.a } else { f.b };
        ids.push(f.mem.add(mail(account, &format!("Rapor {day}"), "x <x@y.com>", "haftalık rapor", day)));
    }
    f.indexer.drain().await.unwrap();

    // Tarih sıralı birleştirme iki hesabı doğru sırayla harmanlar.
    let (first, more) = f.search_page("before:2027-01-01", 0, 4).await;
    assert_eq!(first, ids[0..4].to_vec());
    assert!(more);
    let (rest, more) = f.search_page("before:2027-01-01", 4, 4).await;
    assert_eq!(rest, ids[4..6].to_vec());
    assert!(!more);

    // Yalnız bir hesap istenirse diğeri görünmez.
    let only_a = f
        .engine
        .search(SearchRequest { folders: Vec::new(),
            query: "rapor".into(),
            accounts: vec![f.a],
            sort: Some(SortOrder::NewestFirst),
            offset: 0,
            limit: 10,
            context: CTX,
        })
        .await
        .unwrap();
    assert_eq!(only_a.hits.iter().map(|h| h.message_id).collect::<Vec<_>>(), vec![ids[0], ids[2], ids[4]]);
    assert!(only_a.hits.iter().all(|h| h.account_id == f.a));

    // Durum filtresi aday partileri arasında devam eder (parti = 2).
    for id in &ids[0..5] {
        f.mem.set_read(*id, true);
    }
    f.mem.set_read(ids[5], false);
    assert_eq!(f.search("is:unread rapor").await, vec![ids[5]]);

    // Derin sayfalama sınırı.
    let err = f
        .engine
        .search(SearchRequest { folders: Vec::new(), query: "x".into(), accounts: vec![], sort: None, offset: 20_000, limit: 10, context: CTX })
        .await;
    assert!(matches!(err, Err(DomainError::Validation(_))));
}

#[tokio::test]
async fn deletes_attachments_failures_and_idempotency() {
    let f = fixture(SearchEngineConfig::default());
    let keep = f.mem.add(mail(f.a, "Sözleşme", "a <a@b.com>", "imza", 1));
    let gone = f.mem.add(mail(f.a, "Sözleşme taslağı", "a <a@b.com>", "imza", 2));
    let broken = f.mem.add(mail(f.a, "Bozuk", "a <a@b.com>", "x", 3));
    f.mem.with(|i| i.broken.push(broken));
    let report = f.indexer.drain().await.unwrap();
    assert_eq!((report.indexed, report.failed), (2, 1));
    assert_eq!(f.search("sözleşme").await.len(), 2);

    // Silinen e-posta indeksten kalkar; durum kaynağı da artık göstermez.
    f.mem.delete(gone);
    let report = f.indexer.drain().await.unwrap();
    assert_eq!(report.removed, 1);
    assert_eq!(f.search("sözleşme").await, vec![keep]);
    assert_eq!(f.engine.account(f.a).await.unwrap().num_docs(), 1);

    // Ek metni sonradan çıkarılınca ait olduğu e-posta yeniden indekslenir.
    f.mem.add_attachment_text(keep, "Gizlilik maddesi 7.2");
    f.indexer.drain().await.unwrap();
    assert_eq!(f.search("gizlilik").await, vec![keep]);
    assert_eq!(f.search("attachment:maddesi").await, vec![keep]);
    assert_eq!(f.engine.account(f.a).await.unwrap().num_docs(), 1, "yinelenen belge yok");

    // Bekleyen iş yokken tekrar çalıştırmak hiçbir şey yapmaz.
    assert_eq!(f.indexer.drain().await.unwrap(), IndexReport::default());
}

#[tokio::test]
async fn on_disk_index_survives_reopen_and_rebuilds_on_schema_change() {
    let dir = tempfile::tempdir().unwrap();
    let config = SearchEngineConfig { root: Some(dir.path().to_path_buf()), ..SearchEngineConfig::default() };
    let f = fixture(config.clone());
    let id = f.mem.add(mail(f.a, "Kalıcı", "a <a@b.com>", "disk", 1));
    f.indexer.drain().await.unwrap();
    f.engine.release_writers().await;

    // Aynı dizinle yeni motor: indeks korunur, yeniden kurulmaz.
    let engine = Arc::new(SearchEngine::new(config.clone(), f.mem.clone()));
    let index = engine.account(f.a).await.unwrap();
    assert!(!index.take_rebuilt());
    assert_eq!(index.num_docs(), 1);
    drop(index);
    drop(engine);

    // Şema sürümü değişmiş gibi: indeks silinip yeniden kurulur ve kaynak sıfırlanır.
    std::fs::write(dir.path().join(f.a.to_string()).join(crate::index::VERSION_FILE), "0").unwrap();
    let engine = Arc::new(SearchEngine::new(config, f.mem.clone()));
    let indexer = Indexer::new(Arc::clone(&engine), f.mem.clone(), IndexerConfig::default());
    let report = indexer.index_batch(f.a).await.unwrap();
    assert_eq!((report.rebuilt, report.indexed), (1, 1));
    assert_eq!(f.mem.with(|i| i.resets), 2, "ilk açılış + yeniden kurulum");
    let page = engine
        .search(SearchRequest { folders: Vec::new(), query: "kalıcı".into(), accounts: vec![f.a], sort: None, offset: 0, limit: 5, context: CTX })
        .await
        .unwrap();
    assert_eq!(page.hits.first().map(|h| h.message_id), Some(id));

    engine.remove_account(f.a).await.unwrap();
    assert!(!dir.path().join(f.a.to_string()).exists());
}

#[tokio::test]
async fn run_loop_reacts_to_wake_and_cancel() {
    let f = fixture(SearchEngineConfig::default());
    let wake = Arc::new(Notify::new());
    let cancel = CancellationToken::new();
    let task = tokio::spawn(f.indexer.clone().run(Arc::clone(&wake), cancel.clone()));
    let id = f.mem.add(mail(f.a, "Canlı", "a <a@b.com>", "x", 0));
    wake.notify_one();
    let mut found = false;
    for _ in 0..100 {
        if f.search("canlı").await == vec![id] {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(found);
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn folder_scope_limits_results() {
    let f = fixture(SearchEngineConfig { candidate_batch: 2, ..SearchEngineConfig::default() });
    let projects = FolderId::new();
    let mut in_folder = mail(f.a, "Proje teklifi", "a@x.com", "teklif", 1);
    in_folder.state.folder_id = projects;
    let in_folder = f.mem.add(in_folder);
    for day in 2..8 {
        f.mem.add(mail(f.a, "Başka teklif", "b@x.com", "teklif", day));
    }
    f.indexer.drain().await.unwrap();
    let page = f
        .engine
        .search(SearchRequest {
            folders: vec![projects],
            query: "teklif".into(),
            accounts: vec![f.a],
            sort: Some(crate::SortOrder::NewestFirst),
            offset: 0,
            limit: 50,
            context: CTX,
        })
        .await
        .unwrap();
    assert_eq!(page.hits.iter().map(|h| h.message_id).collect::<Vec<_>>(), vec![in_folder]);
    assert_eq!(f.search("teklif").await.len(), 7, "kapsamsız: tüm klasörler");
}
