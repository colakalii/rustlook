//! Gerçek `storage-sync` üzerinde uçtan uca PIM akışları: davet (iMIP) →
//! yanıt → hatırlatıcı → iptal, uygunluk, görevler, kişiler, notlar.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, AddressBookId, CalendarId, FolderId, MessageId, TaskId, TaskListId};
use rustlook_core::model::{
    AccountKind, AttendeeStatus, AuthKind, BodyState, EmailAddress, EventStatus, FolderRole, Importance, MessageFlags,
    MyResponse, NewAccount, NewAddressBook, NewAttachment, NewCalendar, NewFolder, NewMessage, NewTaskList,
    ReminderTarget, TaskPriority, TaskRecord, TaskStatus,
};
use rustlook_core::ports::{BlobKey, Clock, ManualClock, StaticKeyProvider};
use rustlook_core::SystemEvent;
use pim_core::calendar::{CalendarConfig, CalendarService};
use pim_core::contacts::ContactService;
use pim_core::freebusy::{self, FreeBusyProvider, LocalFreeBusy, SlotQuery, WorkingHours};
use pim_core::ical::{self, ParseOptions};
use pim_core::itip::{ItipAction, ItipService, Response};
use pim_core::notes::NoteService;
use pim_core::reminders::{ReminderDaemon, ReminderDaemonConfig};
use pim_core::store;
use pim_core::tasks::TaskService;
use std::sync::Arc;
use storage_sync::Storage;
use tokio::sync::broadcast;

/// 2027-01-01 00:00Z.
const T0: i64 = 1_798_761_600_000;
/// 2027-01-04 (Pazartesi) 09:00 İstanbul = 06:00Z.
const MON_0900: i64 = 1_799_042_400_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const WEEK: i64 = 7 * 24 * HOUR;

struct Env {
    _dir: tempfile::TempDir,
    storage: Arc<Storage>,
    clock: Arc<ManualClock>,
    events: broadcast::Sender<SystemEvent>,
    account: AccountId,
    inbox: FolderId,
    calendar: CalendarId,
    calendar_svc: CalendarService,
    itip: ItipService,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("k", [1; 32], [2; 32]).unwrap()));
    let clock = Arc::new(ManualClock::new(T0));
    let (events, _) = broadcast::channel(256);
    let (storage, _) =
        Storage::open(StorageConfig::new(dir.path().join("data")), clock.clone(), keys, events.clone()).await.unwrap();
    let storage = Arc::new(storage);
    let account = AccountId::new();
    storage
        .writer()
        .upsert_account(NewAccount {
            id: account,
            kind: AccountKind::ImapSmtp,
            display_name: "Ben".into(),
            email_address: "Ben@Ornek.com".into(),
            auth_kind: AuthKind::Password,
            credential_ref: "keyring:x".into(),
            config: serde_json::json!({}),
        })
        .await
        .unwrap();
    let inbox = FolderId::new();
    storage
        .writer()
        .upsert_folder(NewFolder { id: inbox, account_id: account, parent_id: None, remote_id: None, name: "Gelen".into(), role: FolderRole::Inbox })
        .await
        .unwrap();
    let calendar = CalendarId::new();
    storage
        .writer()
        .upsert_calendar(NewCalendar {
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
    let calendar_svc = CalendarService::new(storage.clone(), clock.clone(), CalendarConfig::default());
    let itip = ItipService::new(calendar_svc.clone());
    Env { _dir: dir, storage, clock, events, account, inbox, calendar, calendar_svc, itip }
}

impl Env {
    async fn blob(&self, text: &str) -> rustlook_core::model::BlobHash {
        self.storage.store_blob(std::io::Cursor::new(text.as_bytes().to_vec())).await.unwrap().hash
    }

    async fn message(&self, uid: u32, subject: &str, body: &str, ics: Option<&str>) -> MessageId {
        let attachments = match ics {
            Some(ics) => vec![NewAttachment {
                mime_part_path: "2".into(),
                filename: Some("invite.ics".into()),
                content_type: "text/calendar; method=REQUEST".into(),
                content_id: None,
                inline: false,
                size_bytes: ics.len() as u64,
                blob: Some(self.blob(ics).await),
            }],
            None => Vec::new(),
        };
        let message = NewMessage {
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
            from: Some(EmailAddress::new(Some("Patron"), "patron@firma.com")),
            recipients: Vec::new(),
            sent_at: Some(T0),
            received_at: T0,
            size_bytes: 1024,
            flags: MessageFlags::default(),
            importance: Importance::Normal,
            body_state: BodyState::Full,
            raw_blob: None,
            body_text_blob: Some(self.blob(body).await),
            body_html_blob: None,
            attachments,
        };
        self.storage.writer().ingest_messages(self.account, self.inbox, vec![message]).await.unwrap()[0]
    }

    async fn occurrence_starts(&self) -> Vec<i64> {
        self.calendar_svc
            .occurrences(&[self.calendar], T0, T0 + 60 * 24 * HOUR)
            .await
            .unwrap()
            .into_iter()
            .map(|o| o.start_utc)
            .collect()
    }

    async fn process(&self, ics: &str) -> pim_core::itip::ItipReport {
        let parsed = ical::parse_calendar(ics, ParseOptions::default()).unwrap();
        self.itip.process_calendar(self.calendar, "ben@ornek.com", &parsed, None, None).await.unwrap()
    }
}

fn invite(method: &str, sequence: u32, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:haftalik-1\r\n\
SEQUENCE:{sequence}\r\nDTSTAMP:20261220T100000Z\r\n{extra}DTSTART;TZID=Europe/Istanbul:20270104T090000\r\n\
DTEND;TZID=Europe/Istanbul:20270104T100000\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:Haftalık toplantı\r\n\
ORGANIZER;CN=Patron:mailto:patron@firma.com\r\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:ben@ornek.com\r\n\
BEGIN:VALARM\r\nTRIGGER:-PT15M\r\nACTION:DISPLAY\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[tokio::test]
async fn invitation_lifecycle() {
    let e = env().await;
    let request = invite("REQUEST", 0, "");
    let message = e.message(1, "Davet: Haftalık toplantı", "Gündem ekte", Some(&request)).await;

    // 1. Davet takvime işlenir; yanıtım "bekliyor".
    let reports = e.itip.process_message(message).await.unwrap();
    assert_eq!(reports.len(), 1);
    let ItipAction::Saved(event_id) = reports[0].actions[0].clone() else { panic!("{reports:?}") };
    let event = store::load_event(&e.storage, event_id).await.unwrap().unwrap();
    assert_eq!(event.my_response, MyResponse::NeedsAction);
    assert_eq!(event.source_message_id, Some(message));
    assert_eq!(e.occurrence_starts().await, (0..4).map(|i| MON_0900 + i * WEEK).collect::<Vec<_>>());

    // 2. Kabul → REPLY üretilir, yanıtım kaydedilir.
    let reply = e.itip.respond(event_id, Response::Accept, Some("Geliyorum")).await.unwrap();
    assert_eq!(reply.to, "patron@firma.com");
    assert_eq!(reply.subject, "Kabul edildi: Haftalık toplantı");
    assert!(reply.ics.contains("METHOD:REPLY"), "{}", reply.ics);
    assert!(reply.ics.contains("PARTSTAT=ACCEPTED"), "{}", reply.ics);
    assert!(reply.ics.contains("mailto:ben@ornek.com"), "{}", reply.ics);
    let parsed_reply = ical::parse_calendar(&reply.ics, ParseOptions::default()).unwrap();
    assert_eq!(parsed_reply.events[0].attendees.len(), 1);
    assert_eq!(parsed_reply.events[0].attendees[0].status, AttendeeStatus::Accepted);

    // 3. Aynı davet (SEQUENCE değişmeden) tekrar gelirse yanıtım korunur.
    e.process(&request).await;
    let event = store::load_event(&e.storage, event_id).await.unwrap().unwrap();
    assert_eq!(event.my_response, MyResponse::Accepted);

    // 4. Hatırlatıcı daemon'u: 08:45'te çalar, bir sonraki haftaya kurulur.
    let mut rx = e.events.subscribe();
    let daemon = ReminderDaemon::new(e.storage.clone(), e.clock.clone(), e.events.clone(), ReminderDaemonConfig::default());
    assert_eq!(daemon.run_due().await.unwrap().fired, 0);
    e.clock.set(MON_0900 - 15 * MIN + 30_000);
    let run = daemon.run_due().await.unwrap();
    assert_eq!(run.fired, 1, "{run:?}");
    let fired = loop {
        match rx.recv().await.unwrap() {
            SystemEvent::ReminderFired { occurrence_start, target, .. } => break (occurrence_start, target),
            _ => continue,
        }
    };
    assert_eq!(fired, (Some(MON_0900), ReminderTarget::Event(event_id)));
    let reminders = store::reminders_for(&e.storage, ReminderTarget::Event(event_id)).await.unwrap();
    assert_eq!(reminders[0].next_fire_at, Some(MON_0900 + WEEK - 15 * MIN));

    // 5. Tek oluşumun iptali.
    let cancel_one = invite("CANCEL", 1, "RECURRENCE-ID;TZID=Europe/Istanbul:20270111T090000\r\n");
    let report = e.process(&cancel_one).await;
    assert!(matches!(report.actions[0], ItipAction::Cancelled(_)), "{report:?}");
    assert_eq!(e.occurrence_starts().await, vec![MON_0900, MON_0900 + 2 * WEEK, MON_0900 + 3 * WEEK]);
    // İptal edilen oluşumun hatırlatıcısı bir sonrakine kayar.
    let reminders = store::reminders_for(&e.storage, ReminderTarget::Event(event_id)).await.unwrap();
    assert_eq!(reminders[0].next_fire_at, Some(MON_0900 + 2 * WEEK - 15 * MIN));

    // 6. Uygunluk: kabul edilen oluşumlar meşgul.
    let range = (T0, T0 + 31 * 24 * HOUR);
    let busy = freebusy::local_busy(&e.storage, e.account, range.0, range.1).await.unwrap();
    assert_eq!(busy.iter().map(|b| b.start).collect::<Vec<_>>(), vec![MON_0900, MON_0900 + 2 * WEEK, MON_0900 + 3 * WEEK]);
    let provider = LocalFreeBusy::new(&e.storage);
    let map = provider.busy(&["BEN@ornek.com".into(), "yabanci@baska.com".into()], range.0, range.1).await.unwrap();
    assert_eq!(map.len(), 1, "bilinmeyen adres boş sayılmaz");
    let slots = freebusy::find_free_slots(
        &[map["ben@ornek.com"].clone()],
        &WorkingHours::weekdays(chrono_tz::Europe::Istanbul),
        SlotQuery { from: MON_0900 - 9 * HOUR, to: range.1, duration_ms: HOUR, step_ms: 30 * MIN, tentative_is_busy: true, limit: 2 },
    )
    .unwrap();
    assert_eq!(slots, vec![(MON_0900 + HOUR, MON_0900 + 2 * HOUR), (MON_0900 + 90 * MIN, MON_0900 + 150 * MIN)]);
    let published = freebusy::publish_ics(&e.storage, e.account, range.0, range.1, T0, None).await.unwrap();
    let fb = ical::parse_calendar(&published, ParseOptions::default()).unwrap();
    assert_eq!(fb.freebusy[0].busy.len(), 3);

    // 7. Tüm serinin iptali; ardından gelen eski SEQUENCE'li ileti atlanır.
    e.process(&invite("CANCEL", 2, "")).await;
    let event = store::load_event(&e.storage, event_id).await.unwrap().unwrap();
    assert_eq!(event.status, EventStatus::Cancelled);
    let stale = e.process(&invite("CANCEL", 1, "")).await;
    assert!(matches!(stale.actions[0], ItipAction::Stale(_)), "{stale:?}");
    let stale = e.process(&invite("REQUEST", 1, "")).await;
    assert!(matches!(stale.actions[0], ItipAction::Stale(_)), "eski davet iptali geri almaz: {stale:?}");
    assert!(e.occurrence_starts().await.is_empty());
}

#[tokio::test]
async fn organizer_receives_reply_and_calendar_round_trips() {
    let e = env().await;
    let publish = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:benim-1\r\nSEQUENCE:0\r\n\
DTSTART:20270105T070000Z\r\nDTEND:20270105T080000Z\r\nSUMMARY:Bütçe\r\nORGANIZER:mailto:ben@ornek.com\r\n\
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Ayşe:mailto:ayse@firma.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let report = e.process(publish).await;
    let ItipAction::Saved(id) = report.actions[0].clone() else { panic!("{report:?}") };
    assert_eq!(store::load_event(&e.storage, id).await.unwrap().unwrap().my_response, MyResponse::Organizer);
    assert!(e.itip.respond(id, Response::Decline, None).await.is_err(), "kendi toplantıma yanıt veremem");

    let reply = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:benim-1\r\nSEQUENCE:0\r\n\
DTSTART:20270105T070000Z\r\nORGANIZER:mailto:ben@ornek.com\r\nATTENDEE;PARTSTAT=TENTATIVE:mailto:AYSE@firma.com\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";
    let report = e.process(reply).await;
    assert_eq!(
        report.actions,
        vec![ItipAction::ReplyRecorded { event: id, attendee: "ayse@firma.com".into(), status: AttendeeStatus::Tentative }]
    );
    let event = store::load_event(&e.storage, id).await.unwrap().unwrap();
    let ayse = event.attendees.iter().find(|a| a.address.eq_ignore_ascii_case("ayse@firma.com")).unwrap();
    assert_eq!(ayse.status, AttendeeStatus::Tentative);

    // Outlook gibi: reddedilen davet takvimden kalkar.
    let other_invite = invite("REQUEST", 0, "").replace("haftalik-1", "red-1");
    let report = e.process(&other_invite).await;
    let ItipAction::Saved(declined) = report.actions[0].clone() else { panic!("{report:?}") };
    let reply = e.itip.respond(declined, Response::Decline, None).await.unwrap();
    assert!(reply.removed_from_calendar);
    assert_eq!(reply.subject, "Reddedildi: Haftalık toplantı");
    assert!(reply.ics.contains("PARTSTAT=DECLINED"), "{}", reply.ics);
    assert!(store::load_event(&e.storage, declined).await.unwrap().is_none());
    let grid = e.calendar_svc.occurrences(&[e.calendar], T0, T0 + 60 * 24 * HOUR).await.unwrap();
    assert!(grid.iter().all(|o| o.master_id != declined), "reddedilen seri ızgarada yok");
    assert!(store::reminders_for(&e.storage, ReminderTarget::Event(declined)).await.unwrap().is_empty());

    // Dışa aktar → başka takvime içe aktar.
    e.process(&invite("PUBLISH", 0, "")).await;
    let exported = e.calendar_svc.export_ics(e.calendar).await.unwrap();
    assert!(exported.contains("RRULE:FREQ=WEEKLY;COUNT=4"), "{exported}");
    assert!(exported.contains("BEGIN:VTIMEZONE"), "{exported}");
    let other = CalendarId::new();
    e.storage
        .writer()
        .upsert_calendar(NewCalendar {
            id: other,
            account_id: e.account,
            remote_id: None,
            name: "Yedek".into(),
            color: None,
            timezone: "UTC".into(),
            is_default: false,
            can_edit: true,
        })
        .await
        .unwrap();
    let imported = e.calendar_svc.import_ics(other, &exported, None, None).await.unwrap();
    assert_eq!(imported.created, 2, "{imported:?}");
    let a = e.calendar_svc.occurrences(&[e.calendar], T0, T0 + 60 * 24 * HOUR).await.unwrap();
    let b = e.calendar_svc.occurrences(&[other], T0, T0 + 60 * 24 * HOUR).await.unwrap();
    let starts = |v: &[store::Occurrence]| v.iter().map(|o| (o.start_utc, o.end_utc)).collect::<Vec<_>>();
    assert_eq!(starts(&a), starts(&b));
}

#[tokio::test]
async fn tasks_contacts_notes() {
    let e = env().await;
    let list = TaskListId::new();
    e.storage
        .writer()
        .upsert_task_list(NewTaskList { id: list, account_id: e.account, remote_id: None, name: "Görevler".into(), is_default: true })
        .await
        .unwrap();
    let tasks = TaskService::new(e.storage.clone(), e.clock.clone());

    // E-postadan tek tıkla görev.
    let message = e.message(7, "Raporu gönder", "Cuma'ya kadar lütfen.", None).await;
    let task = tasks.create_from_message(message, Some(MON_0900), None).await.unwrap();
    assert_eq!(task.title, "Raporu gönder");
    assert_eq!(task.task_list_id, list);
    let body = task.body.clone().unwrap();
    assert!(body.contains("Gönderen: patron@firma.com") && body.contains("Cuma'ya kadar"), "{body}");
    assert_eq!(store::load_task(&e.storage, task.id).await.unwrap().unwrap().source_message_id, Some(message));

    // Tekrarlayan görev: tamamla → arşiv kopyası + sıradaki hafta; COUNT biter.
    let weekly = TaskRecord {
        id: TaskId::new(),
        task_list_id: list,
        parent_task_id: None,
        remote_id: None,
        title: "Haftalık rapor".into(),
        body: None,
        status: TaskStatus::NotStarted,
        priority: TaskPriority::High,
        start_at: None,
        due_at: Some(MON_0900),
        due_tz: Some("Europe/Istanbul".into()),
        completed_at: None,
        rrule: Some("FREQ=WEEKLY;COUNT=2".into()),
        source_message_id: None,
        sort_order: 1,
        categories: Vec::new(),
    };
    tasks.save(weekly.clone(), Some(&[60])).await.unwrap();
    let reminders = store::reminders_for(&e.storage, ReminderTarget::Task(weekly.id)).await.unwrap();
    assert_eq!(reminders[0].next_fire_at, Some(MON_0900 - HOUR));
    let done = tasks.complete(weekly.id).await.unwrap();
    assert_eq!(done.next, Some(weekly.id));
    let moved = store::load_task(&e.storage, weekly.id).await.unwrap().unwrap();
    assert_eq!(moved.due_at, Some(MON_0900 + WEEK));
    assert_eq!(moved.rrule.as_deref(), Some("FREQ=WEEKLY;COUNT=1"));
    assert_eq!(moved.status, TaskStatus::NotStarted);
    let archived = store::load_task(&e.storage, done.completed).await.unwrap().unwrap();
    assert_eq!((archived.status, archived.completed_at), (TaskStatus::Completed, Some(e.clock.now_ms())));
    let reminders = store::reminders_for(&e.storage, ReminderTarget::Task(weekly.id)).await.unwrap();
    assert_eq!(reminders[0].next_fire_at, Some(MON_0900 + WEEK - HOUR), "hatırlatıcı yeni son tarihe kayar");
    let last = tasks.complete(weekly.id).await.unwrap();
    assert_eq!(last, pim_core::tasks::Completion { completed: weekly.id, next: None });
    assert_eq!(store::load_task(&e.storage, weekly.id).await.unwrap().unwrap().status, TaskStatus::Completed);

    // VTODO dışa/içe aktarım, alt görev bağıyla.
    let child = TaskRecord { id: TaskId::new(), parent_task_id: Some(task.id), title: "Tabloları ekle".into(), rrule: None, ..weekly.clone() };
    tasks.save(child, None).await.unwrap();
    let exported = tasks.export_ics(list).await.unwrap();
    let list2 = TaskListId::new();
    e.storage
        .writer()
        .upsert_task_list(NewTaskList { id: list2, account_id: e.account, remote_id: None, name: "Kopya".into(), is_default: false })
        .await
        .unwrap();
    let imported = tasks.import_ics(list2, &exported, ParseOptions::default()).await.unwrap();
    assert_eq!(imported.task_ids.len(), 4, "{imported:?}");
    assert!(imported.warnings.is_empty(), "{imported:?}");
    let mut copied = Vec::new();
    for id in &imported.task_ids {
        copied.push(store::load_task(&e.storage, *id).await.unwrap().unwrap());
    }
    let parent = copied.iter().find(|t| t.title == "Raporu gönder").unwrap();
    let kid = copied.iter().find(|t| t.title == "Tabloları ekle").unwrap();
    assert_eq!(kid.parent_task_id, Some(parent.id));
    assert_eq!(kid.due_at, Some(MON_0900));

    // Kişiler: fotoğraflı vCard, UID ile güncelleme, adresten çözümleme.
    let book = AddressBookId::new();
    e.storage
        .writer()
        .upsert_address_book(NewAddressBook { id: book, account_id: e.account, remote_id: None, name: "Kişiler".into(), is_default: true })
        .await
        .unwrap();
    let contacts = ContactService::new(e.storage.clone());
    let card = |name: &str| {
        format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ayse-1\r\nFN:{name}\r\nN:Yılmaz;Ayşe;;;\r\nEMAIL;TYPE=work:ayse@firma.com\r\n\
TEL;TYPE=cell:+90 555 000 00 00\r\nPHOTO;ENCODING=b;TYPE=PNG:iVBORw0KGgo=\r\nEND:VCARD\r\n"
        )
    };
    let first = contacts.import_vcf(book, &card("Ayşe Yılmaz")).await.unwrap();
    assert_eq!((first.created, first.updated), (1, 0), "{first:?}");
    let second = contacts.import_vcf(book, &card("Ayşe Yılmaz-Demir")).await.unwrap();
    assert_eq!((second.created, second.updated), (0, 1));
    assert_eq!(first.contact_ids, second.contact_ids);
    let found = contacts.resolve("AYSE@firma.com").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].display_name, "Ayşe Yılmaz-Demir");
    let photo = found[0].photo_blob.unwrap();
    let (bytes, _) = store::read_blob_text(&e.storage, &photo, 64).await.unwrap();
    assert!(bytes.as_bytes().ends_with(b"PNG\r\n\x1a\n") || bytes.contains("PNG"), "fotoğraf blob'a yazıldı");
    let vcf = contacts.export_vcf(book).await.unwrap();
    assert!(vcf.contains("FN:Ayşe Yılmaz-Demir") && vcf.contains("VERSION:4.0"), "{vcf}");

    // Notlar: hesapsız (yerel) hızlı not.
    let notes = NoteService::new(e.storage.clone());
    let note = notes.quick_note(None, "\nAlışveriş\n- süt\n- ekmek").await.unwrap();
    assert_eq!(note.title, "Alışveriş");
    assert!(notes.delete(note.id).await.unwrap());
}

#[tokio::test]
async fn follow_up_flag_reminder_complete_and_clear() {
    use pim_core::follow_up::FollowUpService;
    let e = env().await;
    let follow = FollowUpService::new(e.storage.clone(), e.clock.clone());
    let message = e.message(9, "Teklifi takip et", "Yarın ara.", None).await;
    assert_eq!(follow.get(message).await.unwrap(), None);

    // Hesapta görev listesi yokken bile bayraklanabilir (liste kendiliğinden açılır).
    let due = T0 + 2 * 24 * HOUR;
    let reminder = T0 + 24 * HOUR;
    let set = follow.set(message, Some(due), Some(reminder)).await.unwrap();
    assert_eq!((set.due_at, set.reminder_at, set.completed), (Some(due), Some(reminder), false));

    // Anımsatıcı vaktinde çalar ve bilgi e-postaya götürür.
    let daemon = ReminderDaemon::new(e.storage.clone(), e.clock.clone(), e.events.clone(), ReminderDaemonConfig::default());
    let mut rx = e.events.subscribe();
    assert_eq!(daemon.run_due().await.unwrap().fired, 0);
    e.clock.set(reminder + MIN);
    assert_eq!(daemon.run_due().await.unwrap().fired, 1);
    let fired = loop {
        if let SystemEvent::ReminderFired { reminder_id, .. } = rx.recv().await.unwrap() {
            break reminder_id;
        }
    };
    let info = follow.reminder_info(fired).await.unwrap().unwrap();
    assert_eq!((info.title.as_str(), info.message_id, info.due_at), ("Teklifi takip et", Some(message), Some(due)));

    // Yeniden bayraklamak aynı görevi günceller; geçmiş anımsatıcı kurulmaz.
    let again = follow.set(message, Some(due + HOUR), Some(T0)).await.unwrap();
    assert_eq!((again.task_id, again.due_at, again.reminder_at), (set.task_id, Some(due + HOUR), None));
    assert_eq!(follow.open_items().await.unwrap(), vec![(message, Some(due + HOUR))]);

    assert!(follow.complete(message).await.unwrap());
    assert!(follow.get(message).await.unwrap().unwrap().completed);
    assert!(follow.open_items().await.unwrap().is_empty());

    assert!(follow.clear(message).await.unwrap());
    assert_eq!(follow.get(message).await.unwrap(), None);
}
