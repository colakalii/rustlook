//! Uygulama katmanı: kural yan etkileri, iTIP yanıt gönderimi ve uzak
//! uygunluk, gerçek depolama üzerinde (ağ yok; uzak servisler sahte).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use mail_protocols::availability::{AttendeeAvailability, AvailabilityService, AvailabilityWindow, BusyStatus};
use rustlook_core::config::StorageConfig;
use rustlook_core::ids::{AccountId, CalendarId, FolderId, MessageId, RuleId};
use rustlook_core::model::{
    AccountKind, AuthKind, EmailAddress, FolderRole, MessageFlags, NewAccount, NewCalendar, NewFolder, OpKind, SendPayload, ShowAs,
};
use rustlook_core::ports::{BlobKey, ManualClock, MailSyncStore, StaticKeyProvider};
use rustlook_core::{DomainResult, SystemEvent};
use pim_core::calendar::{CalendarConfig, CalendarService};
use pim_core::ical::{self, ParseOptions};
use pim_core::itip::{ItipAction, ItipService, Response};
use rules_engine::{ActionPlan, PlannedAction, RuleAction};
use std::sync::{Arc, Mutex};
use storage_sync::Storage;
use tokio::sync::broadcast;
use ui_bridge::app::freebusy::AvailabilityLookup;
use ui_bridge::app::itip::ItipSender;
use ui_bridge::app::outbox::Outbox;
use ui_bridge::app::rule_effects::{Notification, Notifier, RuleEffects};

const T0: i64 = 1_798_000_000_000;

struct Env {
    _dir: tempfile::TempDir,
    storage: Arc<Storage>,
    clock: Arc<ManualClock>,
    account: AccountId,
    inbox: FolderId,
    archive: FolderId,
    outbox: Arc<Outbox>,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("k", [1; 32], [2; 32]).unwrap()));
    let clock = Arc::new(ManualClock::new(T0));
    let (events, _) = broadcast::channel::<SystemEvent>(256);
    let (storage, _) = Storage::open(StorageConfig::new(dir.path().join("data")), clock.clone(), keys, events).await.unwrap();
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
    let folder = |name: &str, role, remote: Option<&str>| NewFolder {
        id: FolderId::new(),
        account_id: account,
        parent_id: None,
        remote_id: remote.map(str::to_owned),
        name: name.into(),
        role,
    };
    let inbox = folder("INBOX", FolderRole::Inbox, Some("INBOX"));
    let archive = folder("Arşiv", FolderRole::Archive, Some("Archive"));
    let (inbox_id, archive_id) = (inbox.id, archive.id);
    for f in [inbox, archive, folder("Sent", FolderRole::Sent, Some("Sent"))] {
        storage.writer().upsert_folder(f).await.unwrap();
    }
    let outbox = Arc::new(Outbox::new(storage.clone(), clock.clone()));
    Env { _dir: dir, storage, clock, account, inbox: inbox_id, archive: archive_id, outbox }
}

impl Env {
    async fn incoming(&self) -> MessageId {
        let raw = b"From: Musteri <musteri@x.com>\r\nTo: ben@ornek.com\r\nSubject: Fiyat teklifi\r\nMessage-ID: <abc@x.com>\r\n\
Date: Mon, 4 Jan 2027 09:00:00 +0000\r\n\r\nMerhaba, fiyat listesi?\r\n"
            .to_vec();
        let store: Arc<dyn MailSyncStore> = self.storage.clone();
        let meta = mail_protocols::ingest::RemoteMeta { uid: 7, flags: MessageFlags::default(), modseq: None, received_at: Some(T0), size: raw.len() as u64 };
        let message = mail_protocols::ingest::ingest_full(&store, Box::pin(std::io::Cursor::new(raw)), meta, &parser_engine::ParseLimits::default(), T0)
            .await
            .unwrap();
        self.storage.writer().ingest_messages(self.account, self.inbox, vec![message]).await.unwrap()[0]
    }

    async fn sends(&self) -> Vec<(SendPayload, Vec<u8>)> {
        let rows: Vec<(String,)> = sqlx::query_as("SELECT payload_json FROM sync_queue WHERE op_kind = ? ORDER BY created_at, id")
            .bind(OpKind::Send.as_str())
            .fetch_all(self.storage.read().pool())
            .await
            .unwrap();
        let mut out = Vec::new();
        for (json,) in rows {
            let payload: SendPayload = serde_json::from_str(&json).unwrap();
            let mut raw = Vec::new();
            let mut reader = self.storage.open_blob(payload.raw_blob).await.unwrap();
            tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut raw).await.unwrap();
            out.push((payload, raw));
        }
        out
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(self.storage.read().pool()).await.unwrap()
    }
}

#[derive(Default)]
struct Bell(Mutex<Vec<Notification>>);

impl Notifier for Bell {
    fn notify(&self, notification: Notification) {
        self.0.lock().unwrap().push(notification);
    }
}

#[tokio::test]
async fn rule_side_effects_forward_reply_notify_and_copy() {
    let e = env().await;
    let message = e.incoming().await;
    let bell = Arc::new(Bell::default());
    let effects = RuleEffects::new(e.storage.clone(), e.outbox.clone(), bell.clone(), e.clock.clone());
    let rule = RuleId::new();
    let action = |action, recipient| PlannedAction { rule_id: rule, action, recipient };
    let plan = ActionPlan {
        message_id: message,
        actions: vec![
            action(RuleAction::ForwardTo(vec![EmailAddress::new(None, "satis@ornek.com")]), None),
            action(RuleAction::AutoReply { body: "Teşekkürler, döneceğiz.".into() }, Some(EmailAddress::new(None, "musteri@x.com"))),
            action(RuleAction::Notify(None), None),
            action(RuleAction::CopyToFolder(Some(e.archive)), None),
            action(RuleAction::MarkRead, None),
        ],
        skipped: Vec::new(),
        evaluated: Vec::new(),
        stopped_by: None,
    };
    let report = effects.execute(&plan).await;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!((report.forwarded, report.auto_replied, report.notified, report.copied), (1, 1, 1, 1));

    let sends = e.sends().await;
    assert_eq!(sends.len(), 2);
    let (forward, forward_raw) = &sends[0];
    assert_eq!(forward.recipients, vec!["satis@ornek.com".to_owned()]);
    assert!(forward.append_to_server, "IMAP: Gönderilmiş'e APPEND");
    let parsed = mail_parser::MessageParser::default().parse(forward_raw).unwrap();
    assert_eq!(parsed.subject(), Some("İLT: Fiyat teklifi"));
    assert_eq!(parsed.messages().nth(1).unwrap().subject(), Some("Fiyat teklifi"));
    let (reply, reply_raw) = &sends[1];
    assert_eq!(reply.recipients, vec!["musteri@x.com".to_owned()]);
    let text = String::from_utf8_lossy(reply_raw);
    assert!(text.contains("Auto-Submitted: auto-replied") && text.contains("In-Reply-To: <abc@x.com>"), "{text}");

    // Giden iletiler Giden Kutusu'nda (yerel oluşturuldu), kopya Arşiv'de + APPEND kuyrukta.
    assert_eq!(e.count("SELECT COUNT(*) FROM messages m JOIN folders f ON f.id = m.folder_id WHERE f.role = 'outbox'").await, 2);
    assert_eq!(e.count("SELECT COUNT(*) FROM messages m JOIN folders f ON f.id = m.folder_id WHERE f.role = 'archive'").await, 1);
    assert_eq!(e.count("SELECT COUNT(*) FROM sync_queue WHERE op_kind = 'append'").await, 1);
    let notes = bell.0.lock().unwrap().clone();
    assert_eq!((notes[0].title.as_str(), notes[0].body.as_str()), ("Musteri", "Fiyat teklifi"));
}

#[tokio::test]
async fn declined_invitation_reply_is_queued_to_organizer() {
    let e = env().await;
    let calendar = CalendarId::new();
    e.storage
        .writer()
        .upsert_calendar(NewCalendar {
            id: calendar,
            account_id: e.account,
            remote_id: None,
            name: "Takvim".into(),
            color: None,
            timezone: "Europe/Istanbul".into(),
            is_default: true,
            can_edit: true,
        })
        .await
        .unwrap();
    let calendar_svc = CalendarService::new(e.storage.clone(), e.clock.clone(), CalendarConfig::default());
    let itip = ItipService::new(calendar_svc);
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:davet-1\r\nSEQUENCE:0\r\n\
DTSTART:20270105T070000Z\r\nDTEND:20270105T080000Z\r\nSUMMARY:Bütçe\r\nORGANIZER;CN=Patron:mailto:patron@firma.com\r\n\
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:ben@ornek.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let parsed = ical::parse_calendar(ics, ParseOptions::default()).unwrap();
    let report = itip.process_calendar(calendar, "ben@ornek.com", &parsed, None, None).await.unwrap();
    let ItipAction::Saved(event) = report.actions[0].clone() else { panic!("{report:?}") };

    let sender = ItipSender::new(e.storage.clone(), itip, e.outbox.clone(), e.clock.clone());
    let sent = sender.respond_and_send(event, Response::Decline, Some("O gün izindeyim.")).await.unwrap();
    assert!(sent.response.removed_from_calendar);
    let sends = e.sends().await;
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].0.recipients, vec!["patron@firma.com".to_owned()]);
    let parsed = mail_parser::MessageParser::default().parse(&sends[0].1).unwrap();
    let text = String::from_utf8_lossy(&sends[0].1);
    assert!(text.contains("method=REPLY") || text.contains("method=\"REPLY\""), "{text}");
    let calendar_part = parsed.parts().find(|p| p.is_content_type("text", "calendar")).expect("text/calendar parçası");
    assert!(calendar_part.text().unwrap().contains("PARTSTAT=DECLINED"));
    assert!(parsed.body_text(0).unwrap().contains("izindeyim"));
}

struct FakeGraph;

#[async_trait::async_trait]
impl AvailabilityService for FakeGraph {
    async fn availability(&self, addresses: &[String], _: i64, _: i64) -> DomainResult<Vec<AttendeeAvailability>> {
        Ok(addresses
            .iter()
            .map(|a| AttendeeAvailability {
                address: a.clone(),
                busy: vec![
                    AvailabilityWindow { start_ms: T0 + 3_600_000, end_ms: T0 + 7_200_000, status: BusyStatus::Busy },
                    AvailabilityWindow { start_ms: T0 + 7_000_000, end_ms: T0 + 9_000_000, status: BusyStatus::Tentative },
                ],
                error: a.starts_with("dis").then(|| "izin yok".to_owned()),
            })
            .collect())
    }
}

#[tokio::test]
async fn availability_combines_local_and_remote() {
    let e = env().await;
    let lookup = AvailabilityLookup::new(e.storage.clone());
    // Uzak servis kayıtlı değil: dış kişiler bilinmiyor, kendi hesabım yerelden.
    let result = lookup.lookup(e.account, &["ben@ornek.com".into(), "ayse@firma.com".into()], T0, T0 + 86_400_000).await.unwrap();
    assert!(result[0].unknown.is_none() && result[0].busy.is_empty());
    assert!(result[1].unknown.is_some());

    lookup.register(e.account, Arc::new(FakeGraph));
    let result = lookup.lookup(e.account, &["ayse@firma.com".into(), "dis@baska.com".into()], T0, T0 + 86_400_000).await.unwrap();
    // Çakışmada "meşgul" baskın; belirsiz kalan kısım ayrı dönem.
    let spans: Vec<(i64, i64, ShowAs)> = result[0].busy.iter().map(|p| (p.start, p.end, p.show_as)).collect();
    assert_eq!(spans, vec![(T0 + 3_600_000, T0 + 7_200_000, ShowAs::Busy), (T0 + 7_200_000, T0 + 9_000_000, ShowAs::Tentative)]);
    assert_eq!(result[1].unknown.as_deref(), Some("izin yok"));
}

impl Env {
    async fn ingest_raw(&self, folder: FolderId, uid: u32, raw: &str, read: bool, received_at: i64) {
        let raw = raw.replace('\n', "\r\n").into_bytes();
        let store: Arc<dyn MailSyncStore> = self.storage.clone();
        let flags = MessageFlags { read, ..MessageFlags::default() };
        let meta = mail_protocols::ingest::RemoteMeta { uid, flags, modseq: None, received_at: Some(received_at), size: raw.len() as u64 };
        let message = mail_protocols::ingest::ingest_full(&store, Box::pin(std::io::Cursor::new(raw)), meta, &parser_engine::ParseLimits::default(), T0)
            .await
            .unwrap();
        self.storage.writer().ingest_messages(self.account, folder, vec![message]).await.unwrap();
    }
}

#[tokio::test]
async fn daily_stats_dedupes_copies_and_detects_replies() {
    let env = env().await;
    let sent: uuid::Uuid = sqlx::query_scalar("SELECT id FROM folders WHERE role = 'sent'").fetch_one(env.storage.read().pool()).await.unwrap();
    let sent = FolderId::from_uuid(sent);
    let mail = |id: &str, from: &str, extra: &str| {
        format!("From: {from}\nTo: ben@ornek.com\nSubject: Konu {id}\nMessage-ID: <{id}@x.com>\nDate: Mon, 4 Jan 2027 09:00:00 +0000\n{extra}\nMetin\n")
    };
    // a: okunmamış, Gelen Kutusu + Arşiv kopyası (bir kez sayılmalı).
    env.ingest_raw(env.inbox, 1, &mail("a", "A <a@x.com>", ""), false, T0 + 1_000).await;
    env.ingest_raw(env.archive, 1, &mail("a", "A <a@x.com>", ""), false, T0 + 1_000).await;
    // b: okunmuş ve Gönderilmiş'ten yanıtlanmış.
    env.ingest_raw(env.inbox, 2, &mail("b", "B <b@x.com>", ""), true, T0 + 2_000).await;
    env.ingest_raw(sent, 1, "From: ben@ornek.com\nTo: b@x.com\nSubject: Re: Konu b\nMessage-ID: <r@ornek.com>\nIn-Reply-To: <B@x.com>\nDate: Mon, 4 Jan 2027 10:00:00 +0000\n\nYanıt\n", true, T0 + 3_000).await;
    // c: bülten (yanıt beklemez), okunmuş.
    env.ingest_raw(env.inbox, 3, &mail("c", "Bülten <n@x.com>", "List-Unsubscribe: <mailto:u@x.com>\n"), true, T0 + 4_000).await;
    // f: noreply adresinden bildirim (yanıt beklemez), okunmamış.
    env.ingest_raw(env.inbox, 6, &mail("f", "Sistem <noreply@x.com>", ""), false, T0 + 6_000).await;
    // d: kendi gönderdiğim; e: aralık dışında.
    env.ingest_raw(env.inbox, 4, &mail("d", "Ben <ben@ornek.com>", ""), false, T0 + 5_000).await;
    env.ingest_raw(env.inbox, 5, &mail("e", "E <e@x.com>", ""), false, T0 - 10_000).await;

    let stats = ui_bridge::app::daily_stats::daily_stats(&env.storage, T0, T0 + 86_400_000).await.unwrap();
    let t = &stats.total;
    assert_eq!((t.total, t.read, t.unread), (4, 2, 2), "{t:?}");
    assert_eq!((t.answered, t.unanswered, t.bulk, t.deleted), (1, 1, 2, 0), "{t:?}");
    assert_eq!(stats.accounts.len(), 1);
    assert_eq!(stats.unread_items.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), vec!["Konu f", "Konu a"]);
    assert_eq!(stats.unanswered_items.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), vec!["Konu a"]);
    assert!(ui_bridge::app::daily_stats::daily_stats(&env.storage, T0, T0).await.is_err());
}
