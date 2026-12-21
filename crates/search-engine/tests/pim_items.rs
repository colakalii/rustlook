//! PIM öğelerinin (etkinlik, kişi, görev, not) şifreli indekste aranması.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, AddressBookId, CalendarId, ContactId, EventId, NoteId, TaskId, TaskListId};
use rustlook_core::model::{
    AccountKind, AttendeeRole, AttendeeStatus, AuthKind, ContactEmail, ContactRecord, EventAttendee, EventRecord,
    EventStatus, EventVisibility, MyResponse, NewAccount, NewAddressBook, NewCalendar, NewTaskList, NoteFormat,
    NoteRecord, ShowAs, TaskPriority, TaskRecord, TaskStatus,
};
use rustlook_core::ports::{BlobKey, ManualClock, StaticKeyProvider};
use rustlook_core::secret::Secret;
use search_engine::indexer::{Indexer, IndexerConfig};
use search_engine::{DocKind, IndexKey, ItemSearchRequest, LOCAL_NOTES_ACCOUNT, QueryContext, SearchEngine, SearchEngineConfig};
use std::sync::Arc;
use storage_sync::Storage;
use tokio::sync::broadcast;

const T0: i64 = 1_798_761_600_000;

#[tokio::test]
async fn pim_items_are_searchable() {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("k", [1; 32], [2; 32]).unwrap()));
    let (events, _) = broadcast::channel(256);
    let (storage, _) = Storage::open(StorageConfig::new(dir.path().join("data")), Arc::new(ManualClock::new(T0)), keys, events)
        .await
        .unwrap();
    let storage = Arc::new(storage);
    let w = storage.writer();
    let account = AccountId::new();
    w.upsert_account(NewAccount {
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

    let calendar = CalendarId::new();
    w.upsert_calendar(NewCalendar {
        id: calendar,
        account_id: account,
        remote_id: None,
        name: "Takvim".into(),
        color: None,
        timezone: "Europe/Istanbul".into(),
        is_default: true,
        can_edit: true,
    })
    .await
    .unwrap();
    let event = EventRecord {
        id: EventId::new(),
        calendar_id: calendar,
        series_master_id: None,
        remote_id: None,
        ical_uid: "e1".into(),
        recurrence_id: None,
        summary: "Bütçe toplantısı".into(),
        description: Some("Çeyrek sonu rakamları".into()),
        location: Some("Ankara ofisi".into()),
        start_utc: T0 + 86_400_000,
        end_utc: T0 + 90_000_000,
        start_tz: "Europe/Istanbul".into(),
        end_tz: "Europe/Istanbul".into(),
        is_all_day: false,
        rrule: None,
        rdates: Vec::new(),
        exdates: Vec::new(),
        status: EventStatus::Confirmed,
        show_as: ShowAs::Busy,
        visibility: EventVisibility::Public,
        organizer: Some("patron@firma.com".into()),
        my_response: MyResponse::Accepted,
        sequence: 0,
        online_meeting_url: None,
        source_message_id: None,
        ics_blob: None,
        etag: None,
        attendees: vec![EventAttendee {
            address: "ayse@firma.com".into(),
            display_name: Some("Ayşe Yılmaz".into()),
            role: AttendeeRole::Required,
            status: AttendeeStatus::Accepted,
            rsvp: false,
            is_organizer: false,
        }],
        categories: Vec::new(),
    };
    w.save_event(event.clone()).await.unwrap();

    let book = AddressBookId::new();
    w.upsert_address_book(NewAddressBook { id: book, account_id: account, remote_id: None, name: "Kişiler".into(), is_default: true })
        .await
        .unwrap();
    let contact = ContactRecord {
        id: ContactId::new(),
        address_book_id: book,
        display_name: "Şükrü Öztürk".into(),
        company: Some("Deniz Lojistik".into()),
        emails: vec![ContactEmail { address: "sukru@deniz.com".into(), label: None, is_primary: true }],
        ..ContactRecord::default()
    };
    w.save_contact(contact.clone()).await.unwrap();

    let list = TaskListId::new();
    w.upsert_task_list(NewTaskList { id: list, account_id: account, remote_id: None, name: "Görevler".into(), is_default: true })
        .await
        .unwrap();
    let task = TaskRecord {
        id: TaskId::new(),
        task_list_id: list,
        parent_task_id: None,
        remote_id: None,
        title: "Bütçe tablosunu hazırla".into(),
        body: Some("Lojistik giderleri dahil".into()),
        status: TaskStatus::NotStarted,
        priority: TaskPriority::High,
        start_at: None,
        due_at: Some(T0),
        due_tz: Some("UTC".into()),
        completed_at: None,
        rrule: None,
        source_message_id: None,
        sort_order: 0,
        categories: Vec::new(),
    };
    w.save_task(task.clone()).await.unwrap();

    let html_note = NoteRecord {
        id: NoteId::new(),
        account_id: Some(account),
        remote_id: None,
        title: "Toplantı notları".into(),
        format: NoteFormat::Html,
        body: "<p>Karar: <b>tedarikçi</b> değişecek</p><script>gizli()</script>".into(),
        color: None,
        is_pinned: false,
    };
    w.save_note(html_note.clone()).await.unwrap();
    let local_note = NoteRecord {
        id: NoteId::new(),
        account_id: None,
        title: "Kişisel".into(),
        format: NoteFormat::Plain,
        body: "Doktor randevusu perşembe".into(),
        ..html_note.clone()
    };
    w.save_note(local_note.clone()).await.unwrap();

    let engine = Arc::new(SearchEngine::new(
        SearchEngineConfig {
            root: Some(dir.path().join("index")),
            encryption_key: Some(Arc::new(IndexKey::from_database_key(&Secret::new(vec![2; 32])).unwrap())),
            ..SearchEngineConfig::default()
        },
        storage.clone(),
    ));
    let indexer = Indexer::new(Arc::clone(&engine), storage.clone(), IndexerConfig::default());
    let report = indexer.drain().await.unwrap();
    assert_eq!(report.indexed, 5, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");

    let search = |query: &str, kinds: Vec<DocKind>, local: bool| {
        let engine = Arc::clone(&engine);
        let request = ItemSearchRequest {
            query: query.into(),
            kinds,
            accounts: vec![account],
            include_local_notes: local,
            limit: 20,
            context: QueryContext { now_ms: T0, utc_offset_minutes: 180 },
        };
        async move {
            let mut ids: Vec<(DocKind, uuid::Uuid)> =
                engine.search_items(&request).await.unwrap().into_iter().map(|h| (h.kind, h.id)).collect();
            ids.sort_by_key(|(k, id)| (k.code(), *id));
            ids
        }
    };
    let mut expected = vec![(DocKind::Event, event.id.as_uuid()), (DocKind::Task, task.id.as_uuid())];
    expected.sort_by_key(|(k, id)| (k.code(), *id));
    assert_eq!(search("butce", vec![], false).await, expected, "Türkçe katlama: bütçe = butce");
    assert_eq!(search("bütçe", vec![DocKind::Task], false).await, vec![(DocKind::Task, task.id.as_uuid())]);
    assert_eq!(search("ankara", vec![], false).await, vec![(DocKind::Event, event.id.as_uuid())]);
    assert_eq!(search("ayşe", vec![], false).await, vec![(DocKind::Event, event.id.as_uuid())]);
    assert_eq!(search("sukru", vec![], false).await, vec![(DocKind::Contact, contact.id.as_uuid())]);
    assert_eq!(search("lojistik", vec![DocKind::Contact], false).await, vec![(DocKind::Contact, contact.id.as_uuid())]);
    assert_eq!(search("tedarikçi", vec![], false).await, vec![(DocKind::Note, html_note.id.as_uuid())]);
    assert!(search("gizli", vec![], false).await.is_empty(), "script içeriği dizinlenmez");
    assert!(search("doktor", vec![], false).await.is_empty(), "yerel notlar istenmedikçe aranmaz");
    let local = engine
        .search_items(&ItemSearchRequest {
            query: "doktor".into(),
            kinds: vec![],
            accounts: vec![account],
            include_local_notes: true,
            limit: 5,
            context: QueryContext { now_ms: T0, utc_offset_minutes: 180 },
        })
        .await
        .unwrap();
    assert_eq!(local.len(), 1);
    assert_eq!((local[0].account_id, local[0].id), (LOCAL_NOTES_ACCOUNT, local_note.id.as_uuid()));
    assert!(
        engine
            .search_items(&ItemSearchRequest {
                query: "is:unread".into(),
                kinds: vec![],
                accounts: vec![account],
                include_local_notes: false,
                limit: 5,
                context: QueryContext { now_ms: T0, utc_offset_minutes: 180 },
            })
            .await
            .is_err()
    );

    // Güncelleme ve silme indekse yansır.
    w.save_task(TaskRecord { title: "Sunum hazırla".into(), body: None, ..task.clone() }).await.unwrap();
    w.delete_contact(contact.id).await.unwrap();
    let report = indexer.drain().await.unwrap();
    assert_eq!((report.indexed, report.removed), (1, 1), "{report:?}");
    assert_eq!(search("butce", vec![], false).await, vec![(DocKind::Event, event.id.as_uuid())]);
    assert_eq!(search("sunum", vec![], false).await, vec![(DocKind::Task, task.id.as_uuid())]);
    assert!(search("sukru", vec![], false).await.is_empty());
}
