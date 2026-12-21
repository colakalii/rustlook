//! Özyinelemeli iniş ayrıştırıcı.
//!
//! ```text
//! sorgu   := veya
//! veya    := ve ( ("OR" | "VEYA" | "|") ve )*
//! ve      := tekli ( ["AND" | "VE"] tekli )*        -- yan yana yazmak VE demektir
//! tekli   := ("-" | "NOT" | "DEĞİL") tekli | birincil
//! birincil:= "(" veya ")" | alan ":" değer | değer
//! değer   := "tırnaklı ifade" | sözcük[~N][*]
//! ```

use super::ast::{Expr, Fuzzy, TextField, TextValue};
use super::lexer::Tok;
use super::values::{parse_duration, parse_size, parse_span};
use super::QueryContext;
use crate::state::{StateExpr, fold};
use rustlook_core::DomainError;

/// İç içe parantez derinliği üst sınırı.
const MAX_DEPTH: usize = 16;

pub(crate) struct Parser<'a> {
    tokens: &'a [Tok],
    pos: usize,
    depth: usize,
    ctx: &'a QueryContext,
}

fn invalid(message: impl Into<String>) -> DomainError {
    DomainError::Validation(message.into())
}

impl<'a> Parser<'a> {
    pub(crate) const fn new(tokens: &'a [Tok], ctx: &'a QueryContext) -> Self {
        Self { tokens, pos: 0, depth: 0, ctx }
    }

    fn peek(&self) -> Option<&'a Tok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Tok> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    /// Tüm girdiyi ayrıştırır; boş sorgu `None`.
    pub(crate) fn parse(mut self) -> Result<Option<Expr>, DomainError> {
        let expr = self.or()?;
        match self.peek() {
            None => Ok(expr),
            Some(Tok::RParen) => Err(invalid("eşleşmeyen ')'")),
            Some(other) => Err(invalid(format!("beklenmeyen öğe: {other:?}"))),
        }
    }

    fn or(&mut self) -> Result<Option<Expr>, DomainError> {
        let mut items = Vec::new();
        items.extend(self.and()?);
        while matches!(self.peek(), Some(Tok::Or)) {
            self.next();
            items.extend(self.and()?);
        }
        Ok(collapse(items, Expr::Or))
    }

    fn and(&mut self) -> Result<Option<Expr>, DomainError> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None | Some(Tok::Or | Tok::RParen) => break,
                Some(Tok::And) => {
                    self.next();
                }
                Some(_) => items.extend(self.unary()?),
            }
        }
        Ok(collapse(items, Expr::And))
    }

    fn unary(&mut self) -> Result<Option<Expr>, DomainError> {
        if matches!(self.peek(), Some(Tok::Minus | Tok::Not)) {
            self.next();
            self.enter()?;
            let inner = self.unary()?;
            self.depth -= 1;
            return Ok(inner.map(|e| match e {
                Expr::Not(inner) => *inner,
                other => Expr::Not(Box::new(other)),
            }));
        }
        self.primary()
    }

    fn enter(&mut self) -> Result<(), DomainError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(invalid("sorgu çok derin iç içe"));
        }
        Ok(())
    }

    fn primary(&mut self) -> Result<Option<Expr>, DomainError> {
        match self.next() {
            Some(Tok::LParen) => {
                self.enter()?;
                let inner = self.or()?;
                self.depth -= 1;
                match self.next() {
                    Some(Tok::RParen) => Ok(inner),
                    _ => Err(invalid("kapanmamış '('")),
                }
            }
            Some(Tok::Field(name)) => {
                let value = match self.next() {
                    Some(Tok::Word(w)) => FieldValue::Word(w),
                    Some(Tok::Quoted(q)) => FieldValue::Quoted(q),
                    _ => return Err(invalid(format!("{name}: değer bekleniyor"))),
                };
                self.field(name, value).map(Some)
            }
            Some(Tok::Word(word)) => Ok(word_expr(TextField::All, word)),
            Some(Tok::Quoted(text)) => Ok(phrase_expr(TextField::All, text)),
            Some(Tok::RParen) => Err(invalid("eşleşmeyen ')'")),
            Some(other) => Err(invalid(format!("beklenmeyen öğe: {other:?}"))),
            None => Ok(None),
        }
    }

    fn field(&self, name: &str, value: FieldValue<'_>) -> Result<Expr, DomainError> {
        let text_field = match name {
            "from" | "kimden" => Some(TextField::From),
            "to" | "kime" => Some(TextField::To),
            "cc" | "bilgi" => Some(TextField::Cc),
            "subject" | "konu" => Some(TextField::Subject),
            "body" | "gövde" | "govde" => Some(TextField::Body),
            "attachment" | "ek" | "filename" | "dosya" => Some(TextField::Attachment),
            _ => None,
        };
        if let Some(field) = text_field {
            let expr = match value {
                FieldValue::Word(w) => word_expr(field, w),
                FieldValue::Quoted(q) => phrase_expr(field, q),
            };
            return expr.ok_or_else(|| invalid(format!("{name}: boş değer")));
        }

        let raw = value.text();
        let lower = raw.trim().to_lowercase();
        let bad = || invalid(format!("{name}: geçersiz değer '{raw}'"));
        match name {
            "has" | "var" => match lower.as_str() {
                "attachment" | "attachments" | "ek" | "ekler" => Ok(Expr::HasAttachment(true)),
                _ => Err(bad()),
            },
            "is" | "durum" => Ok(Expr::State(match lower.as_str() {
                "unread" | "okunmamış" | "okunmamis" => StateExpr::Read(false),
                "read" | "okunmuş" | "okunmus" => StateExpr::Read(true),
                "flagged" | "starred" | "bayraklı" | "bayrakli" => StateExpr::Flagged(true),
                "unflagged" | "bayraksız" | "bayraksiz" => StateExpr::Flagged(false),
                "answered" | "replied" | "yanıtlanmış" | "yanitlanmis" => StateExpr::Answered(true),
                "draft" | "taslak" => StateExpr::Draft(true),
                _ => return Err(bad()),
            })),
            "in" | "klasör" | "klasor" | "folder" => Ok(Expr::State(StateExpr::InFolder(folder_key(&lower)))),
            "category" | "kategori" => {
                let key = fold(raw);
                if key.is_empty() {
                    return Err(bad());
                }
                Ok(Expr::State(StateExpr::Category(key)))
            }
            "after" | "since" | "sonra" => {
                let span = parse_span(raw, self.ctx).ok_or_else(bad)?;
                Ok(Expr::Date { from: Some(span.start), to: None })
            }
            "before" | "until" | "önce" | "once" => {
                let span = parse_span(raw, self.ctx).ok_or_else(bad)?;
                Ok(Expr::Date { from: None, to: Some(span.start) })
            }
            "on" | "date" | "tarih" => {
                let (first, last) = raw.split_once("..").unwrap_or((raw, raw));
                let start = if first.is_empty() { None } else { Some(parse_span(first, self.ctx).ok_or_else(bad)?.start) };
                let end = if last.is_empty() { None } else { Some(parse_span(last, self.ctx).ok_or_else(bad)?.end) };
                if start.is_none() && end.is_none() {
                    return Err(bad());
                }
                Ok(Expr::Date { from: start, to: end })
            }
            "older_than" | "newer_than" => {
                let duration = parse_duration(raw).ok_or_else(bad)?;
                let edge = self.ctx.now_ms.saturating_sub(duration.num_milliseconds());
                Ok(if name == "older_than" {
                    Expr::Date { from: None, to: Some(edge) }
                } else {
                    Expr::Date { from: Some(edge), to: None }
                })
            }
            "size" | "boyut" => {
                if let Some(rest) = lower.strip_prefix('<') {
                    Ok(Expr::Size { min: None, max: Some(parse_size(rest).ok_or_else(bad)?) })
                } else {
                    let rest = lower.strip_prefix('>').unwrap_or(&lower);
                    Ok(Expr::Size { min: Some(parse_size(rest).ok_or_else(bad)?.saturating_add(1)), max: None })
                }
            }
            "larger" | "büyük" | "buyuk" => {
                Ok(Expr::Size { min: Some(parse_size(&lower).ok_or_else(bad)?.saturating_add(1)), max: None })
            }
            "smaller" | "küçük" | "kucuk" => Ok(Expr::Size { min: None, max: Some(parse_size(&lower).ok_or_else(bad)?) }),
            _ => Err(invalid(format!("bilinmeyen alan: {name}"))),
        }
    }
}

enum FieldValue<'a> {
    Word(&'a str),
    Quoted(&'a str),
}

impl FieldValue<'_> {
    const fn text(&self) -> &str {
        match self {
            Self::Word(w) | Self::Quoted(w) => w,
        }
    }
}

/// Bilinen klasör adlarını rol koduna çevirir; diğerleri katlanmış ad olarak kalır.
fn folder_key(lower: &str) -> String {
    match lower {
        "inbox" | "gelen" | "gelen_kutusu" => "inbox".into(),
        "sent" | "gönderilen" | "gonderilen" | "giden" => "sent".into(),
        "drafts" | "draft" | "taslaklar" => "drafts".into(),
        "outbox" | "giden_kutusu" => "outbox".into(),
        "trash" | "deleted" | "çöp" | "cop" | "silinmiş" | "silinmis" => "trash".into(),
        "junk" | "spam" | "gereksiz" | "istenmeyen" => "junk".into(),
        "archive" | "arşiv" | "arsiv" => "archive".into(),
        other => fold(other),
    }
}

fn word_expr(field: TextField, raw: &str) -> Option<Expr> {
    let (body, fuzzy) = match raw.rsplit_once('~') {
        Some((body, "")) => (body, Some(Fuzzy::Auto)),
        Some((body, n)) => match n.parse::<u8>() {
            Ok(d) => (body, Some(Fuzzy::Distance(d.min(2)))),
            Err(_) => (raw, None),
        },
        None => (raw, None),
    };
    let (body, prefix) = match body.strip_suffix('*') {
        Some(stem) => (stem, true),
        None => (body, false),
    };
    if crate::analyzer::terms(body).is_empty() {
        return None;
    }
    Some(Expr::Text { field, value: TextValue::Word { text: body.to_owned(), fuzzy, prefix } })
}

fn phrase_expr(field: TextField, text: &str) -> Option<Expr> {
    if crate::analyzer::terms(text).is_empty() {
        return None;
    }
    Some(Expr::Text { field, value: TextValue::Phrase(text.to_owned()) })
}

fn collapse(mut items: Vec<Expr>, wrap: fn(Vec<Expr>) -> Expr) -> Option<Expr> {
    match items.len() {
        0 => None,
        1 => items.pop(),
        _ => Some(wrap(items)),
    }
}
