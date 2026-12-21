//! PST içe aktarma ve dışa aktarma: gerçek PST (java-libpst test verisi) ve
//! sentetik okuyucu olaylarıyla, gerçek `storage-sync` üzerinde.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, FolderId, ImportRunId};
use rustlook_core::model::{AccountKind, AuthKind, ImportRunState, NewAccount};
use rustlook_core::ports::{BlobKey, ManualClock, StaticKeyProvider};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use parser_engine::pst::props::{PSETID_ADDRESS, PSETID_NOTE, PS_PUBLIC_STRINGS, NamedId, PropBag, PropValue};
use parser_engine::pst::{PstAttachment, PstAttachmentData, PstEvent, PstFolderInfo, PstItem, PstStoreInfo, PstSummary};
use pim_core::calendar::{CalendarConfig, CalendarService};
use pim_core::migration::export::{export_folder_mbox, export_message_eml};
use pim_core::migration::pst::{PstImportOptions, PstImportReport, PstImporter};
use pim_core::store;
use std::path::PathBuf;
use std::sync::Arc;
use storage_sync::Storage;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

/// 2016-08-01 00:00Z (gerçek PST'deki seri Ağustos 2016'da).
const AUG_2016: i64 = 1_470_009_600_000;

struct Env {
    _dir: tempfile::TempDir,
    storage: Arc<Storage>,
    account: AccountId,
    importer: PstImporter,
}

async fn env(now: i64) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("k", [1; 32], [2; 32]).unwrap()));
    let clock = Arc::new(ManualClock::new(now));
    let (events, _) = broadcast::channel::<SystemEvent>(1024);
    let (storage, _) = Storage::open(StorageConfig::new(dir.path().join("data")), clock.clone(), keys, events).await.unwrap();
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
            config: serde_json::json!({}),
        })
        .await
        .unwrap();
    let calendar = CalendarService::new(storage.clone(), clock.clone(), CalendarConfig::default());
    let importer = PstImporter::new(storage.clone(), calendar, clock);
    Env { _dir: dir, storage, account, importer }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../parser-engine/tests/fixtures/pst").join(name)
}

impl Env {
    async fn import_file(&self, name: &str) -> DomainResult<PstImportReport> {
        self.importer.import(fixture(name), self.account, &PstImportOptions::default(), |_| {}, &CancellationToken::new()).await
    }

    async fn import_events(&self, events: Vec<PstEvent>, cancel: &CancellationToken) -> DomainResult<PstImportReport> {
        let (tx, rx) = mpsc::channel(events.len().max(1));
        for event in events {
            tx.send(event).await.unwrap();
        }
        drop(tx);
        let summary = PstSummary { unicode: true, folders: 2, items: 3, warnings: 0 };
        self.importer.import_events(rx, async move { Ok(summary) }, self.account, &PstImportOptions::default(), |_| {}, cancel).await
    }

    async fn run_state(&self, run: Option<ImportRunId>) -> ImportRunState {
        self.storage.read().import_run(run.unwrap()).await.unwrap().unwrap().state
    }

    async fn folder_named(&self, name: &str) -> (FolderId, Option<FolderId>) {
        let (id, parent): (uuid::Uuid, Option<uuid::Uuid>) =
            sqlx::query_as("SELECT id, parent_id FROM folders WHERE name = ?").bind(name).fetch_one(self.storage.read().pool()).await.unwrap();
        (FolderId::from_uuid(id), parent.map(FolderId::from_uuid))
    }
}

#[tokio::test]
async fn real_pst_imports_recurring_meeting_and_contact_then_resumes() {
    let env = env(AUG_2016).await;
    let report = env.import_file("dist-list.pst").await.unwrap();
    assert_eq!((report.events, report.contacts, report.groups, report.skipped, report.messages), (1, 1, 1, 0, 0), "{report:#?}");
    assert_eq!(env.run_state(report.run_id).await, ImportRunState::Completed);

    // Haftalık Salı 08:00 (Pasifik): 9 Ağu silinmiş, 23 ve 30 Ağu taşınmış.
    let calendar: uuid::Uuid = sqlx::query_scalar("SELECT id FROM calendars WHERE name = 'PST: Personal Folders'")
        .fetch_one(env.storage.read().pool())
        .await
        .unwrap();
    let occurrences = store::occurrences(
        &env.storage,
        &[rustlook_core::ids::CalendarId::from_uuid(calendar)],
        AUG_2016,
        AUG_2016 + 61 * 86_400_000,
    )
    .await
    .unwrap();
    let starts: Vec<i64> = occurrences.iter().map(|o| o.start_utc).collect();
    assert_eq!(starts.len(), 8, "{starts:?}");
    assert_eq!(starts[0], 1_470_150_000_000); // 2 Ağu 15:00Z = 08:00 PDT
    assert!(!starts.contains(&1_470_754_800_000)); // 9 Ağu silindi
    assert!(starts.contains(&1_471_968_000_000)); // 23 Ağu 09:00 PDT'ye taşındı
    assert!(occurrences.iter().all(|o| o.summary == "Test appointment"));

    let contacts = store::contacts_by_email(&env.storage, "contact1@rjohnson.id.au").await.unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].display_name, "contact name 1");

    // Aynı dosya tekrar: hiçbir şey çoğalmaz.
    let again = env.import_file("dist-list.pst").await.unwrap();
    assert_eq!(again.run_id, report.run_id);
    assert_eq!((again.already_imported, again.events, again.contacts, again.groups), (3, 0, 0, 0));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM calendar_events").fetch_one(env.storage.read().pool()).await.unwrap();
    assert_eq!(count, 3); // ana kayıt + 2 istisna
}

#[tokio::test]
async fn unreadable_file_reports_error_without_run() {
    let env = env(AUG_2016).await;
    let error = env.import_file("ost-2013-header.ost").await.unwrap_err();
    assert!(error.to_string().contains("OST"), "{error}");
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_runs").fetch_one(env.storage.read().pool()).await.unwrap();
    assert_eq!(runs, 0);
}

fn text(s: &str) -> PropValue {
    PropValue::Text(s.into())
}

fn synthetic_events() -> Vec<PstEvent> {
    let mut first = PropBag::new();
    first
        .set(0x001A, text("IPM.Note"))
        .set(0x0037, text("Bütçe 2027"))
        .set(0x1000, text("Ekte bütçe var.\nFrom here on, mboxrd kaçışı gerekir."))
        .set(0x0042, text("Deniz Veli"))
        .set(0x0064, text("SMTP"))
        .set(0x0065, text("deniz@ornek.com"))
        .set(0x0E06, PropValue::Time(1_799_042_400_000))
        .set(0x0E07, PropValue::Int(0))
        .set(0x1090, PropValue::Int(2));
    let mut to = PropBag::new();
    to.set(0x0C15, PropValue::Int(1)).set(0x39FE, text("ben@ornek.com"));
    let mut attachment = PropBag::new();
    attachment.set(0x3707, text("bütçe.csv"));
    let mut embedded = PropBag::new();
    embedded.set(0x0037, text("Önceki ileti")).set(0x1000, text("iç"));
    let mail = PstItem {
        folder: 2,
        key: 0x10,
        props: first,
        recipients: vec![to],
        attachments: vec![
            PstAttachment { props: attachment, data: PstAttachmentData::Bytes(b"kalem;tutar\nkira;100\n".to_vec()) },
            PstAttachment {
                props: PropBag::new(),
                data: PstAttachmentData::Embedded(Box::new(PstItem { folder: 2, key: 0x10, props: embedded, recipients: Vec::new(), attachments: Vec::new() })),
            },
        ],
    };
    let mut second = PropBag::new();
    second.set(0x0037, text("Merhaba")).set(0x1000, text("Selam")).set(0x0E07, PropValue::Int(1));
    let mut note = PropBag::new();
    note.set(0x001A, text("IPM.StickyNote")).set(0x1000, text("Alışveriş\nsüt")).set_named(PSETID_NOTE, NamedId::Lid(0x8B00), PropValue::Int(3));
    vec![
        PstEvent::Store(PstStoreInfo { display_name: "Arşiv 2019".into(), fingerprint: "f00d".into(), unicode: true }),
        PstEvent::Folder(PstFolderInfo { key: 1, parent: None, name: "Gelen Kutusu".into(), container_class: Some("IPF.Note".into()), item_count: 2 }),
        PstEvent::Folder(PstFolderInfo { key: 2, parent: Some(1), name: "Projeler".into(), container_class: Some("IPF.Note".into()), item_count: 1 }),
        PstEvent::Item(Box::new(mail)),
        PstEvent::Warning("öğe 0x99 okunamadı".into()),
        PstEvent::Item(Box::new(PstItem { folder: 1, key: 0x11, props: second, recipients: Vec::new(), attachments: Vec::new() })),
        PstEvent::Item(Box::new(PstItem { folder: 1, key: 0x12, props: note, recipients: Vec::new(), attachments: Vec::new() })),
    ]
}

#[tokio::test]
async fn mail_import_builds_local_tree_resumes_and_exports() {
    let env = env(1_799_042_400_000).await;
    let report = env.import_events(synthetic_events(), &CancellationToken::new()).await.unwrap();
    assert_eq!((report.messages, report.notes, report.folders, report.warning_count), (2, 1, 3, 1), "{report:#?}");

    let (root, root_parent) = env.folder_named("PST: Arşiv 2019").await;
    let (inbox, inbox_parent) = env.folder_named("Gelen Kutusu").await;
    let (projects, projects_parent) = env.folder_named("Projeler").await;
    assert_eq!((root_parent, inbox_parent, projects_parent), (None, Some(root), Some(inbox)));
    let remote: Option<String> = sqlx::query_scalar("SELECT remote_id FROM folders WHERE id = ?").bind(projects.as_uuid()).fetch_one(env.storage.read().pool()).await.unwrap();
    assert!(remote.is_none(), "PST klasörleri yerel kalmalı");

    let rows: Vec<(String, i64, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT subject, is_read, is_flagged, has_attachments, remote_uid FROM messages WHERE folder_id = ?",
    )
    .bind(projects.as_uuid())
    .fetch_all(env.storage.read().pool())
    .await
    .unwrap();
    assert_eq!(rows, vec![("Bütçe 2027".to_owned(), 0, 1, 1, None)]);
    let attachments: Vec<(Option<String>, String)> = sqlx::query_as(
        "SELECT a.filename, a.content_type FROM attachments a JOIN messages m ON m.id = a.message_id WHERE m.folder_id = ? ORDER BY a.mime_part_path",
    )
    .bind(projects.as_uuid())
    .fetch_all(env.storage.read().pool())
    .await
    .unwrap();
    assert_eq!(attachments.len(), 2, "{attachments:?}");
    assert!(attachments.iter().any(|(name, _)| name.as_deref() == Some("bütçe.csv")));
    assert!(attachments.iter().any(|(_, kind)| kind == "message/rfc822"));
    let notes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notes WHERE title = 'Alışveriş'").fetch_one(env.storage.read().pool()).await.unwrap();
    assert_eq!(notes, 1);

    // Yeniden çalıştırma: defterdeki öğeler atlanır.
    let again = env.import_events(synthetic_events(), &CancellationToken::new()).await.unwrap();
    assert_eq!((again.already_imported, again.messages, again.notes), (3, 0, 0));
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages").fetch_one(env.storage.read().pool()).await.unwrap();
    assert_eq!(total, 2);

    // Dışa aktarma: mbox (mboxrd kaçışı) ve eml.
    let mut mbox = Vec::new();
    let exported = export_folder_mbox(&env.storage, projects, &mut mbox).await.unwrap();
    assert_eq!(exported.messages, 1);
    let mbox = String::from_utf8_lossy(&mbox);
    assert!(mbox.starts_with("From deniz@ornek.com Mon Jan  4 06:00:00 2027\n"), "{}", &mbox[..80.min(mbox.len())]);
    assert!(mbox.contains("bütçe.csv") || mbox.contains("=?utf-8?"), "ek adı mbox'ta olmalı");
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM messages WHERE folder_id = ?").bind(inbox.as_uuid()).fetch_one(env.storage.read().pool()).await.unwrap();
    let mut eml = Vec::new();
    export_message_eml(&env.storage, rustlook_core::ids::MessageId::from_uuid(id), &mut eml).await.unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&eml).unwrap();
    assert_eq!(parsed.subject(), Some("Merhaba"));
}

#[tokio::test]
async fn cancelled_import_keeps_progress_and_can_resume() {
    let env = env(1_799_042_400_000).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = env.import_events(synthetic_events(), &cancel).await.unwrap_err();
    assert_eq!(error, DomainError::Cancelled);
    let state: String = sqlx::query_scalar("SELECT state FROM import_runs").fetch_one(env.storage.read().pool()).await.unwrap();
    assert_eq!(state, "cancelled");
    let resumed = env.import_events(synthetic_events(), &CancellationToken::new()).await.unwrap();
    assert_eq!((resumed.messages, resumed.notes), (2, 1));
    assert_eq!(env.run_state(resumed.run_id).await, ImportRunState::Completed);
}

fn one_off(name: &str, address: &str) -> Vec<u8> {
    let mut out = vec![0; 4];
    out.extend_from_slice(&[0x81, 0x2B, 0x1F, 0xA4, 0xBE, 0xA3, 0x10, 0x19, 0x9D, 0x6E, 0x00, 0xDD, 0x01, 0x0F, 0x54, 0x02]);
    out.extend_from_slice(&[0, 0, 0x00, 0x80]);
    for text in [name, "SMTP", address] {
        for unit in text.encode_utf16().chain([0]) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    out
}

fn wrapped_contact(nid: u32) -> Vec<u8> {
    let mut out = vec![0; 4];
    out.extend_from_slice(&[0xC0, 0x91, 0xAD, 0xD3, 0x51, 0x9D, 0xCF, 0x11, 0xA4, 0xA9, 0x00, 0xAA, 0x00, 0x47, 0xFA, 0xA4]);
    out.push(0xB3);
    out.extend_from_slice(&[0; 20]);
    out.extend_from_slice(&nid.to_le_bytes());
    out
}

fn keywords(names: &[&str]) -> PropValue {
    PropValue::TextList(names.iter().map(|s| (*s).to_owned()).collect())
}

/// Dağıtım listesi kişiden **önce** okunur; grup yine kişiye bağlanır.
/// Kategoriler e-posta, görev ve etkinliğe aynı kategori kaydıyla bağlanır.
#[tokio::test]
async fn distribution_lists_and_categories_are_imported() {
    let env = env(1_799_042_400_000).await;
    let mut list = PropBag::new();
    list.set(0x001A, text("IPM.DistList"))
        .set(0x3001, text("Proje Ekibi"))
        .set_named(PSETID_ADDRESS, NamedId::Lid(0x8054), PropValue::BinaryList(vec![one_off("Ayşe", "ayse@ornek.com"), one_off("Dış", "dis@baska.com")]))
        .set_named(PSETID_ADDRESS, NamedId::Lid(0x8055), PropValue::BinaryList(vec![wrapped_contact(0x40)]));
    let mut contact = PropBag::new();
    contact
        .set(0x001A, text("IPM.Contact"))
        .set(0x3001, text("Ayşe Yılmaz"))
        .set_named(PSETID_ADDRESS, NamedId::Lid(0x8083), text("ayse.yilmaz@ornek.com"));
    let mut mail = PropBag::new();
    mail.set(0x0037, text("Teklif"))
        .set(0x1000, text("..."))
        .set_named(PS_PUBLIC_STRINGS, NamedId::Name("Keywords".into()), keywords(&["Müşteri", "Acil"]));
    let mut task = PropBag::new();
    task.set(0x001A, text("IPM.Task"))
        .set(0x0037, text("Teklifi gönder"))
        .set_named(PS_PUBLIC_STRINGS, NamedId::Name("Keywords".into()), keywords(&["Müşteri"]));
    let item = |key, props| PstEvent::Item(Box::new(PstItem { folder: 1, key, props, recipients: Vec::new(), attachments: Vec::new() }));
    let events = vec![
        PstEvent::Store(PstStoreInfo { display_name: "Arşiv".into(), fingerprint: "dl01".into(), unicode: true }),
        PstEvent::Folder(PstFolderInfo { key: 1, parent: None, name: "Kişiler".into(), container_class: None, item_count: 4 }),
        item(0x30, list),
        item(0x40, contact),
        item(0x50, mail),
        item(0x60, task),
    ];
    let report = env.import_events(events, &CancellationToken::new()).await.unwrap();
    assert_eq!((report.groups, report.contacts, report.messages, report.tasks), (1, 1, 1, 1), "{report:#?}");

    let book: uuid::Uuid = sqlx::query_scalar("SELECT id FROM address_books WHERE name = 'PST: Arşiv'").fetch_one(env.storage.read().pool()).await.unwrap();
    let groups = pim_core::groups::groups_in_book(&env.storage, rustlook_core::ids::AddressBookId::from_uuid(book)).await.unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!((groups[0].name.as_str(), groups[0].member_count), ("Proje Ekibi", 2));
    let group = pim_core::groups::load_group(&env.storage, groups[0].id).await.unwrap().unwrap();
    assert!(group.members[0].contact_id.is_some(), "ilk üye kişiye bağlı olmalı");
    assert!(group.members[1].contact_id.is_none());
    // Açılımda kişinin güncel adresi kullanılır.
    let service = pim_core::groups::ContactGroupService::new(env.storage.clone());
    let recipients: Vec<String> = service.expand(groups[0].id).await.unwrap().into_iter().map(|r| r.address).collect();
    assert_eq!(recipients, vec!["ayse.yilmaz@ornek.com".to_owned(), "dis@baska.com".to_owned()]);

    let categories: Vec<String> = sqlx::query_scalar("SELECT name FROM categories ORDER BY name").fetch_all(env.storage.read().pool()).await.unwrap();
    assert_eq!(categories, vec!["Acil".to_owned(), "Müşteri".to_owned()]);
    let message_links: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_categories").fetch_one(env.storage.read().pool()).await.unwrap();
    let task_links: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_categories").fetch_one(env.storage.read().pool()).await.unwrap();
    assert_eq!((message_links, task_links), (2, 1));
}
