//! Metin çözümleyici.
//!
//! `SimpleTokenizer` → uzun belirteçleri at → Türkçe katlama → ASCII katlama.
//! Böylece `"İSTANBUL"`, `"istanbul"`, `"Istanbul"` ve `"ıstanbul"` aynı terime,
//! `"şirket"` ile `"sirket"` de aynı terime iner (klavye düzeni farkı aranabilir).

use std::mem;
use tantivy::Index;
use tantivy::tokenizer::{
    AsciiFoldingFilter, RemoveLongFilter, SimpleTokenizer, TextAnalyzer, Token, TokenFilter, TokenStream,
    Tokenizer,
};

/// Çözümleyicinin tantivy'deki kayıt adı.
pub const ANALYZER_NAME: &str = "outlookrs_text";

/// Bu uzunluktan (bayt) uzun belirteçler indekslenmez (base64 artıkları vb.).
pub const MAX_TOKEN_BYTES: usize = 64;

/// Çözümleyiciyi kurar.
#[must_use]
pub fn build_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(MAX_TOKEN_BYTES))
        .filter(TurkishFold)
        .filter(AsciiFoldingFilter)
        .build()
}

/// Çözümleyiciyi indekse kaydeder.
pub fn register(index: &Index) {
    index.tokenizers().register(ANALYZER_NAME, build_analyzer());
}

/// Metni sorguda kullanılacak terimlere böler (indeksle aynı çözümleme).
#[must_use]
pub fn terms(text: &str) -> Vec<String> {
    let mut analyzer = build_analyzer();
    let mut stream = analyzer.token_stream(text);
    let mut out = Vec::new();
    while stream.advance() {
        out.push(stream.token().text.clone());
    }
    out
}

/// Türkçe büyük/küçük harf katlaması: `İ`, `I`, `ı` → `i`; birleşik nokta (U+0307) atılır;
/// geri kalanı Unicode küçük harfe çevrilir.
#[derive(Clone, Copy, Debug, Default)]
pub struct TurkishFold;

impl TokenFilter for TurkishFold {
    type Tokenizer<T: Tokenizer> = TurkishFoldFilter<T>;

    fn transform<T: Tokenizer>(self, tokenizer: T) -> Self::Tokenizer<T> {
        TurkishFoldFilter { inner: tokenizer, buffer: String::new() }
    }
}

/// [`TurkishFold`] uygulanmış belirteçleyici.
#[derive(Clone, Debug)]
pub struct TurkishFoldFilter<T> {
    inner: T,
    buffer: String,
}

impl<T: Tokenizer> Tokenizer for TurkishFoldFilter<T> {
    type TokenStream<'a> = TurkishFoldStream<'a, T::TokenStream<'a>>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        self.buffer.clear();
        TurkishFoldStream { tail: self.inner.token_stream(text), buffer: &mut self.buffer }
    }
}

/// [`TurkishFoldFilter`] akışı.
#[derive(Debug)]
pub struct TurkishFoldStream<'a, T> {
    tail: T,
    buffer: &'a mut String,
}

impl<T: TokenStream> TokenStream for TurkishFoldStream<'_, T> {
    fn advance(&mut self) -> bool {
        if !self.tail.advance() {
            return false;
        }
        let token = self.tail.token_mut();
        if token.text.is_ascii() {
            token.text.make_ascii_lowercase();
            return true;
        }
        self.buffer.clear();
        for c in token.text.chars() {
            match c {
                'İ' | 'I' | 'ı' => self.buffer.push('i'),
                '\u{307}' => {}
                other => self.buffer.extend(other.to_lowercase()),
            }
        }
        mem::swap(&mut token.text, self.buffer);
        true
    }

    fn token(&self) -> &Token {
        self.tail.token()
    }

    fn token_mut(&mut self) -> &mut Token {
        self.tail.token_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turkish_and_ascii_folding() {
        assert_eq!(terms("İSTANBUL Işık ŞİRKET çağrı"), vec!["istanbul", "isik", "sirket", "cagri"]);
        assert_eq!(terms("deniz.veli@örnek.com.tr"), vec!["deniz", "veli", "ornek", "com", "tr"]);
        assert_eq!(terms("Ğ ü Ö"), vec!["g", "u", "o"]);
    }

    #[test]
    fn long_tokens_are_dropped() {
        let long = "a".repeat(MAX_TOKEN_BYTES + 1);
        assert_eq!(terms(&format!("kısa {long}")), vec!["kisa"]);
    }
}
