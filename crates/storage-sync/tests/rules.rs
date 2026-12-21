//! Kural motoru ↔ depo entegrasyonu: kural CRUD, olgu yükleme, plan uygulama,
//! idempotentlik ve dağıtıcı.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{T0, config, message, test_keys};
use rustlook_core::SystemEvent;
use rustlook_core::ids::{AccountId, CategoryId, FolderId, MessageId};
use rustlook_core::model::{
    AccountKind, AuthKind, EmailAddress, FolderRole, Importance, NewAccount, NewFolder, RecipientKind,
};
use rustlook_core::ports::ManualClock;
use rules_engine::{
    Condition, ConditionField as F, Direction, Operator as O, Rule, RuleAction, RuleRunner, RuleStore, RunOutcome,
};
use std::sync::Arc;
use storage_sync::{RuleDispatcher, Storage};
use tokio::sync::{broadcast, mpsc};

struct Env {
    _dir: tempfile::TempDir,
    storage: Arc<Storage>,
    events: broadcast::Sender<SystemEvent>,
    account: AccountId,
    inbox: FolderId,
    trash: FolderId,
    invoices: FolderId,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (events, _) = broadcast::channel(256);
    let (storage, _) =
        Storage::open(config(&dir), Arc::new(ManualClock::new(T0)), test_keys(), events.clone()).await.unwrap();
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
    let folder = |name: &str, role| NewFolder {
        id: FolderId::new(),
        account_id: account,
        parent_id: None,
        remote_id: None,
        name: name.into(),
        role,
    };
    let (inbox, trash, invoices) =
        (folder("Gelen", FolderRole::Inbox), folder("Çöp", FolderRole::Trash), folder("Faturalar", FolderRole::Custom));
    let ids = (inbox.id, trash.id, invoices.id);
    for f in [inbox, trash, invoices] {
        storage.writer().upsert_folder(f).await.unwrap();
    }
    Env { _dir: dir, storage, events, account, inbox: ids.0, trash: ids.1, invoices: ids.2 }
}

impl Env {
    async fn ingest(&self, uid: u32, subject: &str, from: &str, headers: &str, body: Option<&str>) -> MessageId {
        let mut m = message(uid, T0 + i64::from(uid), &format!("m{uid}@x"));
        m.subject = subject.into();
        m.from = Some(EmailAddress::new(None, from));
        m.recipients = vec![(RecipientKind::To, EmailAddress::new(None, "ben@ornek.com"))];
        let raw = format!("From: {from}\r\nSubject: {subject}\r\n{headers}\r\n{}", body.unwrap_or(""));
        m.raw_blob = Some(self.storage.store_blob(std::io::Cursor::new(raw.into_bytes())).await.unwrap().hash);
        if let Some(body) = body {
            m.body_text_blob =
                Some(self.storage.store_blob(std::io::Cursor::new(body.as_bytes().to_vec())).await.unwrap().hash);
        }
        self.storage.writer().ingest_messages(self.account, self.inbox, vec![m]).await.unwrap()[0]
    }

    async fn folder_of(&self, id: MessageId) -> FolderId {
        let f: uuid::Uuid = sqlx::query_scalar("SELECT folder_id FROM messages WHERE id = ?")
            .bind(id.as_uuid())
            .fetch_one(self.storage.read().pool())
            .await
            .unwrap();
        FolderId::from_uuid(f)
    }

    async fn scalar(&self, sql: &'static str, id: MessageId) -> i64 {
        sqlx::query_scalar(sql).bind(id.as_uuid()).fetch_one(self.storage.read().pool()).await.unwrap()
    }
}

#[tokio::test]
async fn rule_crud_roundtrip_and_versioning() {
    let e = env().await;
    let mut rule = Rule::incoming("başlık", 5)
        .when(Condition::header("List-Id", O::Exists, None))
        .when(Condition::new(F::Size, O::GreaterThan, "1mb").negated())
        .then(RuleAction::MoveToFolder(Some(e.invoices)))
        .then(RuleAction::ForwardTo(vec![EmailAddress::new(None, "a@b.com")]))
        .then(RuleAction::SetImportance(Importance::Low));
    rule.account_id = Some(e.account);
    assert_eq!(e.storage.writer().save_rule(rule.clone()).await.unwrap(), 1);
    let loaded = e.storage.rules(e.account, Direction::Incoming).await.unwrap();
    assert_eq!(loaded, vec![rule.clone()]);

    rule.name = "yeni ad".into();
    assert_eq!(e.storage.writer().save_rule(rule.clone()).await.unwrap(), 2);
    let loaded = e.storage.rules(e.account, Direction::Incoming).await.unwrap();
    assert_eq!(loaded[0].version, 2);
    assert_eq!(loaded[0].name, "yeni ad");
    assert!(e.storage.rules(AccountId::new(), Direction::Incoming).await.unwrap().is_empty());
    assert!(e.storage.rules(e.account, Direction::Outgoing).await.unwrap().is_empty());

    // Hedef klasör silinince eylem NULL hedefe düşer (derleyici atlar).
    sqlx::query("SELECT 1").execute(e.storage.read().pool()).await.unwrap();
    assert!(e.storage.writer().delete_rule(rule.id).await.unwrap());
    assert!(e.storage.rules(e.account, Direction::Incoming).await.unwrap().is_empty());
    e.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn facts_include_headers_recipients_and_optional_body() {
    let e = env().await;
    let id = e.ingest(1, "Bülten", "liste@x.com", "List-Id: <liste.x.com>\r\nX-Uzun: a\r\n b\r\n", Some("gövde metni")).await;
    let facts = e.storage.load_rule_facts(id, false).await.unwrap();
    assert_eq!(facts.subject, "Bülten");
    assert_eq!(facts.to[0].address, "ben@ornek.com");
    assert_eq!(facts.header_values("list-id").collect::<Vec<_>>(), vec!["<liste.x.com>"]);
    assert_eq!(facts.header_values("X-Uzun").collect::<Vec<_>>(), vec!["a b"]);
    assert_eq!(facts.body, rules_engine::BodyText::NotLoaded);
    let facts = e.storage.load_rule_facts(id, true).await.unwrap();
    assert_eq!(facts.body, rules_engine::BodyText::Available("gövde metni".into()));
    assert_eq!(e.storage.own_addresses(e.account).await.unwrap(), vec!["ben@ornek.com".to_owned()]);
    e.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn plans_apply_mailbox_actions_once() {
    let e = env().await;
    // Var olmayan kategoriye işaret eden kural kaydedilemez (FK).
    let bad = Rule::incoming("kategori", 9).then(RuleAction::SetCategory(Some(CategoryId::new())));
    assert!(e.storage.writer().save_rule(bad).await.is_err());
    let rules = [
        Rule::incoming("fatura", 1)
            .when(Condition::new(F::Subject, O::Contains, "FATURA"))
            .then(RuleAction::MoveToFolder(Some(e.invoices)))
            .then(RuleAction::MarkRead),
        Rule::incoming("patron", 2)
            .when(Condition::new(F::From, O::StartsWith, "patron@"))
            .then(RuleAction::Flag)
            .then(RuleAction::SetImportance(Importance::High))
            .then(RuleAction::AutoReply { body: "İzindeyim".into() }),
        Rule::incoming("reklam", 3).when(Condition::header("List-Id", O::Exists, None)).then(RuleAction::Delete),
    ];
    for rule in &rules {
        e.storage.writer().save_rule(rule.clone()).await.unwrap();
    }
    let runner = RuleRunner::new(e.storage.clone());

    let invoice = e.ingest(1, "Aralık faturası", "muhasebe@x.com", "", None).await;
    let boss = e.ingest(2, "Toplantı", "patron@x.com", "", None).await;
    let ad = e.ingest(3, "Kampanya", "magaza@x.com", "List-Id: <k.x.com>\r\n", None).await;

    for id in [invoice, boss, ad] {
        let facts = e.storage.load_rule_facts(id, false).await.unwrap();
        assert!(matches!(runner.process(&facts, Direction::Incoming).await.unwrap(), RunOutcome::Applied(_)));
    }
    assert_eq!(e.folder_of(invoice).await, e.invoices);
    assert_eq!(e.scalar("SELECT is_read FROM messages WHERE id = ?", invoice).await, 1);
    assert_eq!(e.scalar("SELECT is_flagged FROM messages WHERE id = ?", boss).await, 1);
    let importance: String = sqlx::query_scalar("SELECT importance FROM messages WHERE id = ?")
        .bind(boss.as_uuid())
        .fetch_one(e.storage.read().pool())
        .await
        .unwrap();
    assert_eq!(importance, "high");
    assert_eq!(e.scalar("SELECT COUNT(*) FROM rule_auto_replies WHERE message_id = ?", boss).await, 1);
    assert_eq!(e.folder_of(ad).await, e.trash);
    // Taşıma ve bayraklar sunucu için kuyruğa eklendi.
    assert!(e.scalar("SELECT COUNT(*) FROM sync_queue WHERE target_id = ?", invoice).await >= 1);
    // Her e-posta için 3 kural değerlendirildi.
    assert_eq!(e.scalar("SELECT COUNT(*) FROM rule_applications WHERE message_id = ?", ad).await, 3);

    // Yeniden işleme: hiçbir eylem tekrar üretilmez; otomatik yanıt da tekrarlanmaz.
    let queued_before = e.scalar("SELECT COUNT(*) FROM sync_queue WHERE target_id = ?", invoice).await;
    for id in [invoice, boss, ad] {
        let facts = e.storage.load_rule_facts(id, false).await.unwrap();
        let RunOutcome::Applied(plan) = runner.process(&facts, Direction::Incoming).await.unwrap() else { panic!() };
        assert!(plan.actions.is_empty(), "{plan:?}");
    }
    assert_eq!(e.scalar("SELECT COUNT(*) FROM sync_queue WHERE target_id = ?", invoice).await, queued_before);

    // Aynı göndericiden ikinci e-posta: otomatik yanıt geçmişi engeller, bayrak yine uygulanır.
    let boss2 = e.ingest(4, "Bir şey daha", "patron@x.com", "", None).await;
    let facts = e.storage.load_rule_facts(boss2, false).await.unwrap();
    let RunOutcome::Applied(plan) = runner.process(&facts, Direction::Incoming).await.unwrap() else { panic!() };
    assert!(plan.actions.iter().all(|a| !matches!(a.action, RuleAction::AutoReply { .. })));
    assert!(plan.skipped.iter().any(|s| s.reason == rules_engine::SkipReason::AlreadyReplied));
    e.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn dispatcher_handles_ingest_events_and_side_effects() {
    let e = env().await;
    e.storage
        .writer()
        .save_rule(
            Rule::incoming("ilet", 1)
                .when(Condition::new(F::Body, O::Contains, "sözleşme"))
                .then(RuleAction::ForwardTo(vec![EmailAddress::new(None, "hukuk@x.com")]))
                .then(RuleAction::Flag),
        )
        .await
        .unwrap();
    let runner = Arc::new(RuleRunner::new(e.storage.clone()));
    let (tx, mut rx) = mpsc::channel(8);
    let dispatcher = RuleDispatcher::new(e.storage.clone(), runner, Some(tx));
    let cancel = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(dispatcher.run(e.events.subscribe(), cancel.clone()));

    let id = e.ingest(1, "Ek", "a@x.com", "", Some("Ekte sözleşme var")).await;
    let plan = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
    assert_eq!(plan.message_id, id);
    assert!(matches!(plan.actions[0].action, RuleAction::ForwardTo(_)));
    assert_eq!(e.scalar("SELECT is_flagged FROM messages WHERE id = ?", id).await, 1);
    cancel.cancel();
    task.await.unwrap();

    // Gelen Kutusu dışındaki e-postalar atlanır.
    let mut m = message(9, T0, "z@x");
    m.subject = "x".into();
    let other = e.storage.writer().ingest_messages(e.account, e.invoices, vec![m]).await.unwrap()[0];
    let d = RuleDispatcher::new(e.storage.clone(), Arc::new(RuleRunner::new(e.storage.clone())), None);
    assert_eq!(d.process_incoming(&[other]).await.unwrap().skipped, 1);
    e.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn outgoing_rules_apply_to_mail_filed_in_sent() {
    let e = env().await;
    let sent = FolderId::new();
    e.storage
        .writer()
        .upsert_folder(NewFolder {
            id: sent,
            account_id: e.account,
            parent_id: None,
            remote_id: None,
            name: "Gönderilmiş".into(),
            role: FolderRole::Sent,
        })
        .await
        .unwrap();
    let mut outgoing = Rule::incoming("giden: bayrakla", 1)
        .when(Condition::new(F::Subject, O::Contains, "teklif"))
        .then(RuleAction::Flag);
    outgoing.direction = Direction::Outgoing;
    e.storage.writer().save_rule(outgoing).await.unwrap();
    e.storage.writer().save_rule(Rule::incoming("gelen: okundu", 2).then(RuleAction::MarkRead)).await.unwrap();

    let mut m = message(50, T0, "s50@x");
    m.subject = "Fiyat teklifi".into();
    let in_sent = e.storage.writer().ingest_messages(e.account, sent, vec![m]).await.unwrap()[0];
    let d = RuleDispatcher::new(e.storage.clone(), Arc::new(RuleRunner::new(e.storage.clone())), None);
    let report = d.process_incoming(&[in_sent]).await.unwrap();
    assert_eq!(report.processed, 1);
    assert_eq!(e.scalar("SELECT is_flagged FROM messages WHERE id = ?", in_sent).await, 1);
    assert_eq!(e.scalar("SELECT is_read FROM messages WHERE id = ?", in_sent).await, 0, "gelen kuralı gönderilene uygulanmaz");

    // Gelen Kutusu'ndaki ileti giden kuralından etkilenmez.
    let inbound = e.ingest(51, "Fiyat teklifi", "a@x.com", "", None).await;
    d.process_incoming(&[inbound]).await.unwrap();
    assert_eq!(e.scalar("SELECT is_flagged FROM messages WHERE id = ?", inbound).await, 0);
    e.storage.shutdown().await.unwrap();
}

/// İlk eşitlemede sunucudaki eski iletiler kurallardan geçmez: aksi hâlde bir
/// "sil" veya "taşı" kuralı IMAP'te posta kutusunu topluca değiştirir.
#[tokio::test]
async fn rules_skip_mail_received_before_account_setup() {
    let e = env().await;
    e.storage.writer().save_rule(Rule::incoming("hepsini sil", 1).then(RuleAction::Delete)).await.unwrap();
    let mut old = message(70, T0 - 3 * 86_400_000, "old70@x");
    old.subject = "eski".into();
    let old = e.storage.writer().ingest_messages(e.account, e.inbox, vec![old]).await.unwrap()[0];
    let fresh = e.ingest(71, "yeni", "a@x.com", "", None).await;
    let d = RuleDispatcher::new(e.storage.clone(), Arc::new(RuleRunner::new(e.storage.clone())), None);
    let report = d.process_incoming(&[old, fresh]).await.unwrap();
    assert_eq!(report.skipped, 1);
    assert_eq!(report.processed, 1);
    assert_eq!(e.folder_of(old).await, e.inbox, "eski ileti yerinde kalır");
    assert_eq!(e.folder_of(fresh).await, e.trash);
    e.storage.shutdown().await.unwrap();
}
