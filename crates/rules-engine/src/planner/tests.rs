use super::*;
use crate::facts::BodyText;
use crate::model::{Condition, ConditionField as F, MatchMode, Operator as O, Rule};
use rustlook_core::ids::{AccountId, CategoryId, FolderId};
use rustlook_core::model::Importance;

fn facts() -> MailFacts {
    let mut facts = MailFacts::new(MessageId::new(), AccountId::new());
    facts.from = Some(EmailAddress::new(Some("Ayşe Yılmaz"), "ayse@firma.com.tr"));
    facts.to = vec![EmailAddress::new(None, "ben@ornek.com")];
    facts.subject = "FATURA: Aralık 2026".into();
    facts.size_bytes = 3 * 1024 * 1024;
    facts.has_attachments = true;
    facts.headers = vec![("X-Mailer".into(), "Outlook 16".into())];
    facts
}

fn ctx<'a>(own: &'a [String], prior: &'a [PriorApplication]) -> PlanContext<'a> {
    PlanContext { direction: Direction::Incoming, own_addresses: own, prior, reply_guard: &NoReplyHistory }
}

fn plan_of(rules: &[Rule], facts: &MailFacts) -> ActionPlan {
    let (set, issues) = RuleSet::compile(rules);
    assert!(issues.is_empty(), "{issues:?}");
    match set.plan(facts, &ctx(&[], &[])) {
        Evaluation::Plan(plan) => plan,
        Evaluation::NeedsBody { .. } => panic!("gövde beklenmiyordu"),
    }
}

#[test]
fn first_location_wins_and_later_moves_are_skipped() {
    let invoices = FolderId::new();
    let archive = FolderId::new();
    let rules = vec![
        Rule::incoming("arşiv", 20).then(RuleAction::MoveToFolder(Some(archive))),
        Rule::incoming("fatura", 10)
            .when(Condition::new(F::Subject, O::Contains, "fatura"))
            .then(RuleAction::MoveToFolder(Some(invoices)))
            .then(RuleAction::MarkRead),
    ];
    let plan = plan_of(&rules, &facts());
    assert_eq!(plan.actions.len(), 2);
    assert_eq!(plan.actions[0].action, RuleAction::MoveToFolder(Some(invoices)));
    assert_eq!(plan.skipped, vec![SkippedAction {
        rule_id: rules[0].id,
        action: RuleActionKind::MoveToFolder,
        reason: SkipReason::LocationDecided
    }]);
}

#[test]
fn turkish_case_folding_in_conditions() {
    let mut f = facts();
    f.subject = "İSTANBUL toplantısı".into();
    let rule = Rule::incoming("ist", 1)
        .when(Condition::new(F::Subject, O::StartsWith, "istanbul"))
        .then(RuleAction::Flag);
    assert_eq!(plan_of(&[rule], &f).actions.len(), 1);
}

#[test]
fn address_name_size_and_attachment_conditions() {
    let rule = Rule::incoming("büyük ekli", 1)
        .when(Condition::new(F::From, O::EndsWith, "@FIRMA.com.tr"))
        .when(Condition::new(F::From, O::Contains, "yılmaz"))
        .when(Condition::new(F::Size, O::GreaterThan, "2mb"))
        .when(Condition::new(F::HasAttachment, O::Equals, "true"))
        .when(Condition::header("x-mailer", O::MatchesRegex, Some("^outlook \\d+$".into())))
        .when(Condition::new(F::Size, O::LessThan, "1mb").negated())
        .then(RuleAction::SetImportance(Importance::High));
    assert_eq!(plan_of(&[rule], &facts()).actions.len(), 1);
}

#[test]
fn any_mode_and_body_needs_three_valued_logic() {
    let flagged = Rule::incoming("gövde", 1)
        .when(Condition::new(F::Body, O::Contains, "acil"))
        .then(RuleAction::Flag);
    let (set, _) = RuleSet::compile(std::slice::from_ref(&flagged));
    assert!(set.needs_body(Direction::Incoming));
    let f = facts();
    assert_eq!(set.plan(&f, &ctx(&[], &[])), Evaluation::NeedsBody { rule_id: flagged.id });

    // VEYA kipinde bilinen bir doğru koşul gövdeye gerek bırakmaz.
    let mut any = flagged.clone().when(Condition::new(F::Subject, O::Contains, "fatura"));
    any.match_mode = MatchMode::Any;
    assert_eq!(plan_of(&[any], &f).actions.len(), 1);

    // VE kipinde bilinen bir yanlış koşul da gövdeye gerek bırakmaz.
    let all = flagged.clone().when(Condition::new(F::Subject, O::Contains, "yok"));
    assert!(plan_of(&[all], &f).actions.is_empty());

    let mut with_body = f;
    with_body.body = BodyText::Available("Bu ACİL bir konu".into());
    assert_eq!(plan_of(&[flagged], &with_body).actions.len(), 1);
}

#[test]
fn stop_processing_halts_later_rules() {
    let mut first = Rule::incoming("dur", 1).then(RuleAction::MarkRead);
    first.stop_processing = true;
    let second = Rule::incoming("sonra", 2).then(RuleAction::Flag);
    let plan = plan_of(&[second, first.clone()], &facts());
    assert_eq!(plan.stopped_by, Some(first.id));
    assert_eq!(plan.actions.len(), 1);
    assert_eq!(plan.evaluated.len(), 1);
}

#[test]
fn account_and_direction_scoping() {
    let f = facts();
    let mut other = Rule::incoming("başka hesap", 1).then(RuleAction::Flag);
    other.account_id = Some(AccountId::new());
    let mut outgoing = Rule::incoming("giden", 1).then(RuleAction::Flag);
    outgoing.direction = Direction::Outgoing;
    let mut mine = Rule::incoming("bu hesap", 1).then(RuleAction::MarkRead);
    mine.account_id = Some(f.account_id);
    let plan = plan_of(&[other, outgoing, mine.clone()], &f);
    assert_eq!(plan.evaluated.len(), 1);
    assert_eq!(plan.actions[0].rule_id, mine.id);
}

#[test]
fn replay_is_idempotent_and_keeps_location_decisions() {
    let a = FolderId::new();
    let b = FolderId::new();
    let first = Rule::incoming("ilk", 1).then(RuleAction::MoveToFolder(Some(a)));
    let second = Rule::incoming("ikinci", 2).then(RuleAction::MoveToFolder(Some(b))).then(RuleAction::Flag);
    let rules = [first.clone(), second];
    let (set, _) = RuleSet::compile(&rules);
    let f = facts();
    let prior = [PriorApplication { rule_id: first.id, version: 1, matched: true }];
    let Evaluation::Plan(plan) = set.plan(&f, &ctx(&[], &prior)) else { panic!("plan") };
    assert_eq!(plan.actions.len(), 1, "yalnız bayrak yeni");
    assert_eq!(plan.actions[0].action, RuleAction::Flag);
    assert!(plan.skipped.iter().any(|s| s.reason == SkipReason::AlreadyApplied));
    assert!(plan.skipped.iter().any(|s| s.reason == SkipReason::LocationDecided));
    assert!(plan.evaluated[0].replayed);

    // Kural düzenlenirse (yeni sürüm) yeniden uygulanır.
    let mut edited = first;
    edited.version = 2;
    let (set, _) = RuleSet::compile(&[edited]);
    let Evaluation::Plan(plan) = set.plan(&f, &ctx(&[], &prior)) else { panic!("plan") };
    assert_eq!(plan.actions.len(), 1);
    assert!(!plan.evaluated[0].replayed);
}

#[test]
fn auto_reply_loop_guards() {
    let rule = Rule::incoming("tatil", 1).then(RuleAction::AutoReply { body: "İzindeyim.".into() });
    let (set, _) = RuleSet::compile(std::slice::from_ref(&rule));
    let own = vec!["ben@ornek.com".to_owned()];

    let Evaluation::Plan(plan) = set.plan(&facts(), &ctx(&own, &[])) else { panic!("plan") };
    assert_eq!(plan.actions[0].recipient.as_ref().map(|r| r.address.as_str()), Some("ayse@firma.com.tr"));

    for (name, value) in [
        ("Auto-Submitted", "auto-replied"),
        ("Precedence", "bulk"),
        ("List-Id", "<liste.ornek.com>"),
        ("X-Auto-Response-Suppress", "OOF, AutoReply"),
        (RULE_MARKER_HEADER, "1"),
    ] {
        let mut f = facts();
        f.headers.push((name.into(), value.into()));
        let Evaluation::Plan(plan) = set.plan(&f, &ctx(&own, &[])) else { panic!("plan") };
        assert!(plan.actions.is_empty(), "{name}");
        assert_eq!(plan.skipped[0].reason, SkipReason::LoopGuard);
    }

    let mut daemon = facts();
    daemon.from = Some(EmailAddress::new(None, "MAILER-DAEMON@firma.com.tr"));
    let Evaluation::Plan(plan) = set.plan(&daemon, &ctx(&own, &[])) else { panic!("plan") };
    assert_eq!(plan.skipped[0].reason, SkipReason::LoopGuard);

    let mut me = facts();
    me.from = Some(EmailAddress::new(None, "Ben@Ornek.com"));
    let Evaluation::Plan(plan) = set.plan(&me, &ctx(&own, &[])) else { panic!("plan") };
    assert_eq!(plan.skipped[0].reason, SkipReason::SelfAddressed);

    struct Replied;
    impl ReplyGuard for Replied {
        fn already_replied(&self, _: RuleId, sender: &str) -> bool {
            sender == "ayse@firma.com.tr"
        }
    }
    let guarded = PlanContext { reply_guard: &Replied, ..ctx(&own, &[]) };
    let Evaluation::Plan(plan) = set.plan(&facts(), &guarded) else { panic!("plan") };
    assert_eq!(plan.skipped[0].reason, SkipReason::AlreadyReplied);
}

#[test]
fn forward_dedupes_and_never_forwards_to_self() {
    let one = Rule::incoming("ilet 1", 1).then(RuleAction::ForwardTo(vec![
        EmailAddress::new(None, "muhasebe@firma.com"),
        EmailAddress::new(None, "BEN@ornek.com"),
    ]));
    let two = Rule::incoming("ilet 2", 2).then(RuleAction::ForwardTo(vec![EmailAddress::new(
        None,
        "Muhasebe@Firma.com",
    )]));
    let (set, _) = RuleSet::compile(&[one, two]);
    let own = vec!["ben@ornek.com".to_owned()];
    let Evaluation::Plan(plan) = set.plan(&facts(), &ctx(&own, &[])) else { panic!("plan") };
    assert_eq!(plan.actions, vec![PlannedAction {
        rule_id: plan.actions[0].rule_id,
        action: RuleAction::ForwardTo(vec![EmailAddress::new(None, "muhasebe@firma.com")]),
        recipient: None,
    }]);
    assert_eq!(plan.skipped[0].reason, SkipReason::Duplicate);
}

#[test]
fn invalid_rules_are_reported_not_broadened() {
    let bad_regex = Rule::incoming("bozuk", 1)
        .when(Condition::new(F::Subject, O::MatchesRegex, "(açık"))
        .then(RuleAction::Delete);
    let bad_op = Rule::incoming("işleç", 1).when(Condition::new(F::Subject, O::GreaterThan, "5")).then(RuleAction::Delete);
    let empty = Rule::incoming("boş değer", 1).when(Condition::new(F::Subject, O::Contains, " ")).then(RuleAction::Delete);
    let dangling = Rule::incoming("silinmiş klasör", 1)
        .then(RuleAction::MoveToFolder(None))
        .then(RuleAction::SetCategory(Some(CategoryId::new())));
    let no_action = Rule::incoming("eylemsiz", 1).then(RuleAction::CopyToFolder(None));
    let mut outgoing_reply = Rule::incoming("giden yanıt", 1).then(RuleAction::AutoReply { body: "x".into() });
    outgoing_reply.direction = Direction::Outgoing;
    let mut disabled = Rule::incoming("kapalı", 1).when(Condition::new(F::Size, O::Contains, "x"));
    disabled.enabled = false;

    let (set, issues) =
        RuleSet::compile(&[bad_regex, bad_op, empty, dangling.clone(), no_action, outgoing_reply, disabled]);
    assert_eq!(set.rules().len(), 1, "yalnız 'silinmiş klasör' kuralı (kategori eylemiyle) kalır");
    assert_eq!(set.rules()[0].id(), dangling.id);
    assert_eq!(issues.iter().filter(|i| i.rule_disabled).count(), 5);
    assert_eq!(issues.iter().filter(|i| !i.rule_disabled).count(), 3);
    assert!(issues.iter().all(|i| !i.to_string().is_empty()));
}

#[test]
fn stop_only_rule_without_actions_is_valid() {
    let mut stop = Rule::incoming("dur", 1).when(Condition::new(F::From, O::Contains, "ayse"));
    stop.stop_processing = true;
    let later = Rule::incoming("sonra", 2).then(RuleAction::Delete);
    let plan = plan_of(&[stop, later], &facts());
    assert!(plan.is_noop());
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn arb_action(folders: Vec<FolderId>) -> impl Strategy<Value = RuleAction> {
        let pick = proptest::sample::select(folders);
        prop_oneof![
            pick.clone().prop_map(|f| RuleAction::MoveToFolder(Some(f))),
            pick.prop_map(|f| RuleAction::CopyToFolder(Some(f))),
            Just(RuleAction::Delete),
            Just(RuleAction::MarkRead),
            Just(RuleAction::Flag),
            Just(RuleAction::SetImportance(Importance::Low)),
            Just(RuleAction::Notify(None)),
        ]
    }

    fn arb_rules() -> impl Strategy<Value = Vec<Rule>> {
        let folders: Vec<FolderId> = (0..3).map(|_| FolderId::new()).collect();
        proptest::collection::vec(
            (
                -5i64..5,
                any::<bool>(),
                proptest::collection::vec(arb_action(folders.clone()), 1..4),
                proptest::sample::select(vec!["fatura", "aralık", "yok", "ayşe"]),
            ),
            0..8,
        )
        .prop_map(|items| {
            items
                .into_iter()
                .map(|(priority, stop, actions, word)| {
                    let mut rule = Rule::incoming("p", priority).when(Condition::new(F::Subject, O::Contains, word));
                    rule.stop_processing = stop;
                    rule.actions = actions;
                    rule
                })
                .collect()
        })
    }

    proptest! {
        /// Kuralların veriliş sırası planı değiştirmez; en fazla bir konum eylemi vardır;
        /// tek değerli eylemler tekrarlanmaz.
        #[test]
        fn plan_is_order_independent_and_consistent(rules in arb_rules(), seed in any::<u64>()) {
            let f = facts();
            let mut shuffled = rules.clone();
            // Basit deterministik karıştırma.
            let len = shuffled.len();
            if len > 1 {
                for i in 0..len {
                    let j = usize::try_from(seed.rotate_left(u32::try_from(i).unwrap_or(0)) % len as u64).unwrap_or(0);
                    shuffled.swap(i, j);
                }
            }
            let (a, _) = RuleSet::compile(&rules);
            let (b, _) = RuleSet::compile(&shuffled);
            let pa = a.plan(&f, &ctx(&[], &[]));
            let pb = b.plan(&f, &ctx(&[], &[]));
            prop_assert_eq!(&pa, &pb);
            let Evaluation::Plan(plan) = pa else { return Err(TestCaseError::fail("plan")) };
            let locations = plan.actions.iter()
                .filter(|a| matches!(a.action, RuleAction::MoveToFolder(_) | RuleAction::Delete)).count();
            prop_assert!(locations <= 1);
            for kind in [RuleActionKind::MarkRead, RuleActionKind::Flag, RuleActionKind::SetImportance] {
                prop_assert!(plan.actions.iter().filter(|a| a.action.kind() == kind).count() <= 1);
            }
        }
    }
}
