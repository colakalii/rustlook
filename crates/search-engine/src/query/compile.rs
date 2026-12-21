//! Sözdizimi ağacını tantivy sorgusuna çevirir.

use super::ast::{Expr, Fuzzy, TextField, TextValue};
use crate::analyzer::terms;
use crate::schema::SearchSchema;
use std::ops::Bound;
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, FuzzyTermQuery, Occur, PhraseQuery, Query, RangeQuery, TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DateTime, Term};

/// Derleme seçenekleri.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompileOptions {
    /// Her sözcüğü uzunluğuna göre bulanık da ara.
    pub auto_fuzzy: bool,
    /// 4+ harfli sözcükleri önek olarak da ara (Türkçe çekim ekleri).
    pub auto_prefix: bool,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self { auto_fuzzy: true, auto_prefix: true }
    }
}

/// İndeks ifadesini tantivy sorgusuna çevirir (`None` = tüm belgeler).
#[must_use]
pub fn to_tantivy(expr: Option<&Expr>, schema: &SearchSchema, options: CompileOptions) -> Box<dyn Query> {
    match expr {
        None => Box::new(AllQuery),
        Some(expr) => compile(expr, schema, options),
    }
}

fn compile(expr: &Expr, schema: &SearchSchema, options: CompileOptions) -> Box<dyn Query> {
    match expr {
        Expr::Text { field, value } => text(fields(*field, schema), value, options),
        Expr::HasAttachment(value) => Box::new(TermQuery::new(
            Term::from_field_bool(schema.has_attachment, *value),
            IndexRecordOption::Basic,
        )),
        Expr::Date { from, to } => {
            let bound = |ms: Option<i64>, included: bool| match ms {
                None => Bound::Unbounded,
                Some(ms) => {
                    let term = Term::from_field_date_for_search(schema.date, DateTime::from_timestamp_millis(ms));
                    if included { Bound::Included(term) } else { Bound::Excluded(term) }
                }
            };
            if from.is_none() && to.is_none() {
                return Box::new(AllQuery);
            }
            Box::new(RangeQuery::new(bound(*from, true), bound(*to, false)))
        }
        Expr::Size { min, max } => {
            if min.is_none() && max.is_none() {
                return Box::new(AllQuery);
            }
            let lower = min.map_or(Bound::Unbounded, |v| Bound::Included(Term::from_field_u64(schema.size, v)));
            let upper = max.map_or(Bound::Unbounded, |v| Bound::Excluded(Term::from_field_u64(schema.size, v)));
            Box::new(RangeQuery::new(lower, upper))
        }
        // Durum ifadeleri `parse_query` tarafından ayrılır; buraya ulaşırsa
        // indeks tarafında kısıt getirmez (durum filtresi yine uygulanır).
        Expr::State(_) => Box::new(AllQuery),
        Expr::Not(inner) => Box::new(BooleanQuery::new(vec![
            (Occur::Must, Box::new(AllQuery) as Box<dyn Query>),
            (Occur::MustNot, compile(inner, schema, options)),
        ])),
        Expr::And(items) => {
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = items
                .iter()
                .map(|item| match item {
                    Expr::Not(inner) => (Occur::MustNot, compile(inner, schema, options)),
                    other => (Occur::Must, compile(other, schema, options)),
                })
                .collect();
            if clauses.iter().all(|(occur, _)| *occur == Occur::MustNot) {
                clauses.push((Occur::Must, Box::new(AllQuery)));
            }
            Box::new(BooleanQuery::new(clauses))
        }
        Expr::Or(items) => Box::new(BooleanQuery::new(
            items.iter().map(|item| (Occur::Should, compile(item, schema, options))).collect(),
        )),
    }
}

/// Alan ve puan ağırlığı.
fn fields(field: TextField, s: &SearchSchema) -> Vec<(Field, f32)> {
    match field {
        TextField::All => vec![
            (s.subject, 3.0),
            (s.from, 2.0),
            (s.attachment_name, 1.5),
            (s.to, 1.0),
            (s.cc, 1.0),
            (s.body, 1.0),
            (s.attachment_text, 0.8),
        ],
        TextField::Subject => vec![(s.subject, 1.0)],
        TextField::Body => vec![(s.body, 1.0)],
        TextField::From => vec![(s.from, 1.0)],
        TextField::To => vec![(s.to, 1.0)],
        TextField::Cc => vec![(s.cc, 1.0)],
        TextField::Attachment => vec![(s.attachment_name, 1.5), (s.attachment_text, 1.0)],
    }
}

fn boosted(query: Box<dyn Query>, boost: f32) -> Box<dyn Query> {
    if (boost - 1.0).abs() < f32::EPSILON { query } else { Box::new(BoostQuery::new(query, boost)) }
}

fn text(fields: Vec<(Field, f32)>, value: &TextValue, options: CompileOptions) -> Box<dyn Query> {
    let (raw, fuzzy, prefix, phrase) = match value {
        TextValue::Word { text, fuzzy, prefix } => (text.as_str(), *fuzzy, *prefix, false),
        TextValue::Phrase(text) => (text.as_str(), Some(Fuzzy::Distance(0)), false, true),
    };
    let tokens = terms(raw);
    let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    match tokens.as_slice() {
        [] => return Box::new(AllQuery),
        [single] => {
            let length = single.chars().count();
            let distance = match fuzzy {
                Some(Fuzzy::Distance(d)) => d,
                Some(Fuzzy::Auto) => auto_distance(length),
                None if options.auto_fuzzy => auto_distance(length),
                None => 0,
            };
            for (field, boost) in fields {
                let term = Term::from_field_text(field, single);
                clauses.push((
                    Occur::Should,
                    boosted(Box::new(TermQuery::new(term.clone(), IndexRecordOption::WithFreqs)), boost * 2.0),
                ));
                if distance > 0 {
                    clauses.push((
                        Occur::Should,
                        boosted(Box::new(FuzzyTermQuery::new(term.clone(), distance, true)), boost * 0.5),
                    ));
                }
                if prefix || (!phrase && options.auto_prefix && length >= 4) {
                    let weight = if prefix { 1.0 } else { 0.3 };
                    clauses.push((Occur::Should, boosted(Box::new(FuzzyTermQuery::new_prefix(term, 0, true)), boost * weight)));
                }
            }
        }
        many => {
            for (field, boost) in fields {
                let terms = many.iter().map(|t| Term::from_field_text(field, t)).collect();
                clauses.push((Occur::Should, boosted(Box::new(PhraseQuery::new(terms)), boost)));
            }
        }
    }
    Box::new(BooleanQuery::new(clauses))
}

/// Sözcük uzunluğuna göre düzenleme uzaklığı.
const fn auto_distance(chars: usize) -> u8 {
    match chars {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}
