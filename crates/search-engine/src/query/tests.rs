use super::*;

const CTX: QueryContext = QueryContext { now_ms: 1_797_249_600_000, utc_offset_minutes: 180 };

fn parse(q: &str) -> ParsedQuery {
    match parse_query(q, &CTX) {
        Ok(p) => p,
        Err(e) => panic!("{q}: {e}"),
    }
}

fn word(field: TextField, text: &str) -> Expr {
    Expr::Text { field, value: TextValue::Word { text: text.into(), fuzzy: None, prefix: false } }
}

#[test]
fn splits_index_and_state_parts() {
    let p = parse("from:deniz has:attachment is:unread fatura");
    assert_eq!(
        p.index,
        Some(Expr::And(vec![word(TextField::From, "deniz"), Expr::HasAttachment(true), word(TextField::All, "fatura")]))
    );
    assert_eq!(p.state, Some(StateExpr::Read(false)));
    assert!(p.has_text());
}

#[test]
fn state_only_or_groups_are_allowed() {
    let p = parse("(is:unread OR is:flagged) -in:spam kategori:\"Kırmızı\"");
    assert_eq!(p.index, None);
    assert_eq!(
        p.state,
        Some(StateExpr::And(vec![
            StateExpr::Or(vec![StateExpr::Read(false), StateExpr::Flagged(true)]),
            StateExpr::Not(Box::new(StateExpr::InFolder("junk".into()))),
            StateExpr::Category("kirmizi".into()),
        ]))
    );
    assert!(!p.has_text());
}

#[test]
fn mixed_or_with_state_is_rejected() {
    assert!(parse_query("is:unread OR fatura", &CTX).is_err());
}

#[test]
fn boolean_precedence_and_negation() {
    let p = parse("a1 b2 OR c3 -d4");
    assert_eq!(
        p.index,
        Some(Expr::Or(vec![
            Expr::And(vec![word(TextField::All, "a1"), word(TextField::All, "b2")]),
            Expr::And(vec![word(TextField::All, "c3"), Expr::Not(Box::new(word(TextField::All, "d4")))]),
        ]))
    );
    // Çift olumsuzlama sadeleşir.
    assert_eq!(parse("NOT -x1").index, Some(word(TextField::All, "x1")));
}

#[test]
fn fuzzy_prefix_and_phrases() {
    let p = parse(r#"fatura~ teklf~1 rapo* konu:"yıllık rapor""#);
    assert_eq!(
        p.index,
        Some(Expr::And(vec![
            Expr::Text {
                field: TextField::All,
                value: TextValue::Word { text: "fatura".into(), fuzzy: Some(Fuzzy::Auto), prefix: false }
            },
            Expr::Text {
                field: TextField::All,
                value: TextValue::Word { text: "teklf".into(), fuzzy: Some(Fuzzy::Distance(1)), prefix: false }
            },
            Expr::Text {
                field: TextField::All,
                value: TextValue::Word { text: "rapo".into(), fuzzy: None, prefix: true }
            },
            Expr::Text { field: TextField::Subject, value: TextValue::Phrase("yıllık rapor".into()) },
        ]))
    );
}

#[test]
fn dates_sizes_and_turkish_aliases() {
    let day = 86_400_000;
    let dec14 = 1_797_195_600_000; // 2026-12-14T00:00+03:00
    assert_eq!(parse("after:2026-12-14").index, Some(Expr::Date { from: Some(dec14), to: None }));
    assert_eq!(parse("önce:14.12.2026").index, Some(Expr::Date { from: None, to: Some(dec14) }));
    assert_eq!(parse("tarih:bugün").index, Some(Expr::Date { from: Some(dec14), to: Some(dec14 + day) }));
    assert_eq!(
        parse("date:2026-12-13..2026-12-14").index,
        Some(Expr::Date { from: Some(dec14 - day), to: Some(dec14 + day) })
    );
    assert_eq!(parse("date:..2026-12-13").index, Some(Expr::Date { from: None, to: Some(dec14) }));
    assert_eq!(parse("newer_than:7g").index, Some(Expr::Date { from: Some(CTX.now_ms - 7 * day), to: None }));
    assert_eq!(parse("size:>1mb").index, Some(Expr::Size { min: Some(1_048_577), max: None }));
    assert_eq!(parse("küçük:10k").index, Some(Expr::Size { min: None, max: Some(10_240) }));
    assert_eq!(parse("kimden:ayşe var:ek").index, Some(Expr::And(vec![word(TextField::From, "ayşe"), Expr::HasAttachment(true)])));
    assert_eq!(parse("durum:okunmamış klasör:gelen").state, Some(StateExpr::And(vec![
        StateExpr::Read(false),
        StateExpr::InFolder("inbox".into())
    ])));
}

#[test]
fn errors_are_validation_messages() {
    for bad in ["(fatura", "fatura)", "is:uçan", "after:dün-gece", "size:çok", "has:kedi", "from:", "x".repeat(0).as_str()] {
        if bad.is_empty() {
            assert_eq!(parse(bad), ParsedQuery { index: None, state: None });
            continue;
        }
        match parse_query(bad, &CTX) {
            Err(rustlook_core::DomainError::Validation(msg)) => assert!(!msg.is_empty()),
            other => panic!("{bad}: {other:?}"),
        }
    }
    let deep = format!("{}a{}", "(".repeat(40), ")".repeat(40));
    assert!(parse_query(&deep, &CTX).is_err());
}

#[test]
fn punctuation_only_terms_are_ignored() {
    assert_eq!(parse("--- ... fatura").index, Some(word(TextField::All, "fatura")));
    assert_eq!(parse("http://x.com").index, Some(word(TextField::All, "http://x.com")));
}
