//! Sorgu metnini belirteçlere ayırır.

use rustlook_core::DomainError;

/// Belirteç.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    LParen,
    RParen,
    /// Önek `-` (olumsuzlama).
    Minus,
    Or,
    And,
    Not,
    /// `alan:` öneki (küçük harfe çevrilmiş ad).
    Field(String),
    Word(String),
    Quoted(String),
}

/// Belirteç sayısı üst sınırı (kötü niyetli/kazara dev sorgulara karşı).
pub(crate) const MAX_TOKENS: usize = 256;

pub(crate) fn lex(input: &str) -> Result<Vec<Tok>, DomainError> {
    let mut out = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&c) = chars.peek() {
        if out.len() > MAX_TOKENS {
            return Err(DomainError::Validation(format!("sorgu çok uzun (en fazla {MAX_TOKENS} öğe)")));
        }
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' => {
                chars.next();
                out.push(Tok::LParen);
            }
            ')' => {
                chars.next();
                out.push(Tok::RParen);
            }
            '"' | '“' | '”' => {
                chars.next();
                let mut text = String::new();
                for c in chars.by_ref() {
                    if matches!(c, '"' | '“' | '”') {
                        break;
                    }
                    text.push(c);
                }
                out.push(Tok::Quoted(text));
            }
            '-' => {
                chars.next();
                match chars.peek() {
                    Some(&n) if !n.is_whitespace() && n != ')' => out.push(Tok::Minus),
                    _ => {}
                }
            }
            _ => {
                let mut word = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() || matches!(c, '(' | ')' | '"' | '“' | '”') {
                        break;
                    }
                    word.push(c);
                    chars.next();
                    if c == ':' && is_field(word.trim_end_matches(':')) {
                        break;
                    }
                }
                out.push(classify(word));
            }
        }
    }
    Ok(out)
}

fn classify(word: String) -> Tok {
    match word.as_str() {
        "OR" | "VEYA" | "|" | "||" => Tok::Or,
        "AND" | "VE" | "&&" => Tok::And,
        "NOT" | "DEĞİL" => Tok::Not,
        _ => match word.strip_suffix(':') {
            Some(name) if is_field(name) => Tok::Field(name.to_lowercase()),
            _ => Tok::Word(word),
        },
    }
}

/// Tanınan alan önekleri (Türkçe eşanlamlılar dahil).
pub(crate) const FIELDS: &[&str] = &[
    "from", "kimden", "to", "kime", "cc", "bilgi", "subject", "konu", "body", "gövde", "govde", "attachment",
    "ek", "filename", "dosya", "has", "var", "is", "durum", "in", "klasör", "klasor", "folder", "category",
    "kategori", "after", "since", "sonra", "before", "until", "önce", "once", "on", "date", "tarih",
    "older_than", "newer_than", "size", "boyut", "larger", "büyük", "buyuk", "smaller", "küçük", "kucuk",
];

fn is_field(name: &str) -> bool {
    let lower = name.to_lowercase();
    FIELDS.contains(&lower.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_fields_phrases_and_operators() {
        let toks = lex(r#"from:"Deniz Veli" -is:read (fatura OR teklif) http://x.com"#).ok();
        assert_eq!(
            toks,
            Some(vec![
                Tok::Field("from".into()),
                Tok::Quoted("Deniz Veli".into()),
                Tok::Minus,
                Tok::Field("is".into()),
                Tok::Word("read".into()),
                Tok::LParen,
                Tok::Word("fatura".into()),
                Tok::Or,
                Tok::Word("teklif".into()),
                Tok::RParen,
                Tok::Word("http://x.com".into()),
            ])
        );
    }

    #[test]
    fn rejects_huge_queries() {
        let long = "a ".repeat(MAX_TOKENS + 10);
        assert!(lex(&long).is_err());
    }
}
