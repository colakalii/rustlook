//! Arama sorgu dili.
//!
//! | Sözdizimi | Anlamı |
//! |---|---|
//! | `fatura teklif` | iki sözcük de geçsin (VE) |
//! | `fatura OR teklif`, `fatura VEYA teklif` | herhangi biri |
//! | `-reklam`, `NOT reklam` | geçmesin |
//! | `"yıllık rapor"` | tam ifade |
//! | `fatura~`, `fatura~1` | bulanık (yazım hatası toleransı) |
//! | `fatu*` | önek |
//! | `from:deniz`, `kimden:"Deniz Veli"`, `to:`, `cc:`, `subject:`/`konu:`, `body:`/`gövde:` | alan araması |
//! | `attachment:sözleşme`, `ek:pdf` | ek adı ve ek metni |
//! | `has:attachment`, `var:ek` | eki olanlar |
//! | `is:unread`, `is:read`, `is:flagged`, `is:answered`, `is:draft` (Türkçe: `is:okunmamış` ...) | durum |
//! | `in:inbox`, `in:sent`, `klasör:"Projeler"` | klasör (rol veya ad) |
//! | `category:kırmızı` | kategori |
//! | `after:2026-01-01`, `before:14.12.2026`, `on:2026-12`, `date:2026-01..2026-03` | tarih (yerel saat) |
//! | `newer_than:7d`, `older_than:1y` (`g`, `h`, `a`, `y` Türkçe birimler) | göreli tarih |
//! | `size:>5mb`, `larger:1mb`, `smaller:100k` | boyut |
//!
//! Varsayılan olarak her sözcük bulanık (4-7 harf: 1, 8+ harf: 2 düzenleme) ve
//! önek (4+ harf; Türkçe ekler için: `fatura` → `faturası`) eşleşmeleriyle de
//! aranır; tam eşleşmeler daha yüksek puan alır.
//!
//! **Kısıt:** durum koşulları (`is:`, `in:`, `category:`) en üst düzeyde VE ile
//! bağlanmalıdır; kendi aralarında VEYA olabilir (`(is:unread OR is:flagged) fatura`),
//! ama metin koşuluyla aynı VEYA grubunda olamaz (`is:unread OR fatura` reddedilir).
//! Bunun nedeni durumun indekste değil SQLite'ta tutulmasıdır.

mod ast;
mod compile;
mod lexer;
mod parser;
mod values;

pub use ast::{Expr, Fuzzy, TextField, TextValue};
pub use compile::{CompileOptions, to_tantivy};

use crate::state::StateExpr;
use rustlook_core::{DomainError, DomainResult};

/// Ayrıştırma bağlamı: göreli tarihler ve yerel gün sınırları için.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryContext {
    /// Şu an (epoch ms).
    pub now_ms: i64,
    /// Kullanıcının UTC farkı (dakika; İstanbul = 180).
    pub utc_offset_minutes: i32,
}

/// Ayrıştırılmış sorgu: indeks kısmı ve durum kısmı ayrılmış halde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    /// tantivy'de çalışacak kısım (`None` = tüm belgeler).
    pub index: Option<Expr>,
    /// SQLite durumuna uygulanacak filtre.
    pub state: Option<StateExpr>,
}

impl ParsedQuery {
    /// Sorgu metin araması içeriyor mu (içermiyorsa varsayılan sıralama tarihtir).
    #[must_use]
    pub fn has_text(&self) -> bool {
        self.index.as_ref().is_some_and(Expr::has_text)
    }
}

/// Sorgu metnini ayrıştırır.
///
/// # Errors
/// Sözdizimi hatası veya geçersiz değer: [`DomainError::Validation`] (mesaj Türkçe,
/// kullanıcıya gösterilebilir).
pub fn parse_query(input: &str, ctx: &QueryContext) -> DomainResult<ParsedQuery> {
    let tokens = lexer::lex(input)?;
    let Some(expr) = parser::Parser::new(&tokens, ctx).parse()? else {
        return Ok(ParsedQuery { index: None, state: None });
    };
    let conjuncts = match expr {
        Expr::And(items) => items,
        other => vec![other],
    };
    let mut index = Vec::new();
    let mut state = Vec::new();
    for item in conjuncts {
        if item.is_pure_state() {
            state.extend(item.into_state());
        } else if item.has_state() {
            return Err(DomainError::Validation(
                "is:/in:/category: koşulları metin koşullarıyla aynı VEYA grubunda kullanılamaz; ayrı yazın".into(),
            ));
        } else {
            index.push(item);
        }
    }
    let wrap = |mut items: Vec<Expr>| match items.len() {
        0 => None,
        1 => items.pop(),
        _ => Some(Expr::And(items)),
    };
    let state = match state.len() {
        0 => None,
        1 => state.pop(),
        _ => Some(StateExpr::And(state)),
    };
    Ok(ParsedQuery { index: wrap(index), state })
}

#[cfg(test)]
mod tests;
