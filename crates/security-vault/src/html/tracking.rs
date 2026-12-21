//! Takip pikseli tespiti.
//!
//! İki kaynak birleştirilir:
//!
//! - **Biçim**: genişlik ve yüksekliği ≤ 2 piksel olan veya CSS ile gizlenmiş görseller
//!   (`display:none`, `visibility:hidden`, `opacity:0`). Bu bilgi aynı etiketin farklı
//!   özniteliklerinde olduğu için `html5ever` tokenizer'ı ile ön tarama yapılır.
//! - **Adres**: bilinen izleme alan adları ve açılma-izleme yolu kalıpları.
//!
//! Sezgiseldir: yanlış negatif mümkündür; harici görseller varsayılan olarak zaten
//! engellenir, bu katman "görsellere izin ver" seçildiğinde devreye girer.

use html5ever::buffer_queue::BufferQueue;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts};
use std::cell::RefCell;
use std::collections::HashSet;

/// Bilinen izleme/analitik alan adları (alt alan adları dahil eşleşir).
const TRACKER_DOMAINS: &[&str] = &[
    "bananatag.com", "cirrusinsight.com", "getnotify.com", "mailfoogae.appspot.com", "mailstat.us",
    "mailtrack.io", "mixmax.com", "pixel.watch", "sendibtd.com", "superhuman.com", "yesware.com",
    "trk.klclick.com", "pixel.app.returnpath.net",
];

/// Açılma takibine özgü yol parçaları (küçük harf).
const TRACKER_PATHS: &[&str] = &[
    "/track/open", "/wf/open", "/open.php", "/open.aspx", "/trk/open", "/e/o/", "/o.gif", "/pixel.gif",
    "/tracking/open", "/email/open", "/beacon", "/imp?", "/openmail", "/mailopen",
];

/// Adres, bilinen bir izleme adresine benziyor mu.
#[must_use]
pub fn is_tracker_url(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value.trim()) else {
        return false;
    };
    if let Some(host) = url.host_str() {
        let host = host.to_ascii_lowercase();
        if TRACKER_DOMAINS
            .iter()
            .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        {
            return true;
        }
    }
    let mut path = url.path().to_ascii_lowercase();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(&query.to_ascii_lowercase());
    }
    TRACKER_PATHS.iter().any(|pattern| path.contains(pattern))
}

/// Ön taramanın sonucu.
#[derive(Debug, Default)]
pub(crate) struct PreScan {
    /// Takip pikseli sayılan görsellerin `src` değerleri.
    pub(crate) trackers: HashSet<String>,
    /// Tüm `<style>` bloklarının birleştirilmiş (henüz temizlenmemiş) içeriği.
    pub(crate) styles: String,
}

/// Belgede takip pikseli olduğu anlaşılan görsellerin `src` değerleri.
#[must_use]
pub fn find_tracking_images(html: &str) -> HashSet<String> {
    prescan(html).trackers
}

/// Tek geçişte takip görsellerini ve stil bloklarını toplar.
pub(crate) fn prescan(html: &str) -> PreScan {
    let sink = ScanSink::default();
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let input = BufferQueue::default();
    input.push_back(StrTendril::from_slice(html));
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    PreScan {
        trackers: tokenizer.sink.found.take(),
        styles: tokenizer.sink.styles.take(),
    }
}

#[derive(Default)]
struct ScanSink {
    found: RefCell<HashSet<String>>,
    styles: RefCell<String>,
    in_style: std::cell::Cell<bool>,
}

impl TokenSink for ScanSink {
    type Handle = ();

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) if tag.kind == TagKind::StartTag => {
                // Tree builder olmadan tokenizer ham metin öğelerini bilmez; tarayıcı
                // gibi davranması için durumu biz değiştiririz.
                let raw = match &*tag.name {
                    "style" => {
                        self.in_style.set(true);
                        Some(RawKind::Rawtext)
                    }
                    "xmp" | "iframe" | "noembed" | "noframes" => Some(RawKind::Rawtext),
                    "script" => Some(RawKind::ScriptData),
                    "textarea" | "title" => Some(RawKind::Rcdata),
                    "img" => {
                        if let Some(src) = attr(&tag, "src")
                            && (is_invisible(&tag) || is_tracker_url(src))
                        {
                            self.found.borrow_mut().insert(src.to_owned());
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(kind) = raw {
                    return TokenSinkResult::RawData(kind);
                }
            }
            Token::TagToken(tag) if tag.kind == TagKind::EndTag && &*tag.name == "style" => {
                self.in_style.set(false);
                self.styles.borrow_mut().push('\n');
            }
            Token::CharacterTokens(text) if self.in_style.get() => {
                let mut styles = self.styles.borrow_mut();
                if styles.len() < super::css::MAX_STYLESHEET {
                    styles.push_str(&text);
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn attr<'t>(tag: &'t Tag, name: &str) -> Option<&'t str> {
    tag.attrs.iter().find(|a| &*a.name.local == name).map(|a| &*a.value)
}

/// `"1"`, `"1px"`, `" 0 "` → piksel değeri.
fn pixels(value: &str) -> Option<f64> {
    let value = value.trim().trim_end_matches("px").trim();
    value.parse::<f64>().ok()
}

fn is_invisible(tag: &Tag) -> bool {
    let mut width = attr(tag, "width").and_then(pixels);
    let mut height = attr(tag, "height").and_then(pixels);
    if let Some(style) = attr(tag, "style") {
        let style = style.to_ascii_lowercase();
        for declaration in style.split(';') {
            let Some((property, value)) = declaration.split_once(':') else {
                continue;
            };
            let value = value.trim().trim_end_matches("!important").trim();
            match property.trim() {
                "display" if value == "none" => return true,
                "visibility" if value == "hidden" => return true,
                "opacity" if pixels(value).is_some_and(|v| v <= 0.01) => return true,
                "width" | "max-width" => width = pixels(value).or(width),
                "height" | "max-height" => height = pixels(value).or(height),
                _ => {}
            }
        }
    }
    matches!((width, height), (Some(w), Some(h)) if w <= 2.0 && h <= 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_tiny_and_hidden_images() {
        let html = r#"<p>Merhaba</p>
            <img src="https://a.example/p.gif" width="1" height="1">
            <img src="https://b.example/x.png" style="display:none">
            <img src="https://c.example/logo.png" width="120" height="40">
            <img src="https://d.example/y.png" style="width:0px;height:0px">"#;
        let found = find_tracking_images(html);
        assert!(found.contains("https://a.example/p.gif"));
        assert!(found.contains("https://b.example/x.png"));
        assert!(found.contains("https://d.example/y.png"));
        assert!(!found.contains("https://c.example/logo.png"));
    }

    #[test]
    fn detects_known_tracker_urls() {
        assert!(is_tracker_url("https://u123.ct.sendgrid.net/wf/open?upn=abc"));
        assert!(is_tracker_url("https://x.mailtrack.io/trace/mail/abc.png"));
        assert!(is_tracker_url("https://example.us1.list-manage.com/track/open.php?u=1"));
        assert!(!is_tracker_url("https://cdn.example.com/images/logo.png"));
        assert!(!is_tracker_url("bozuk adres"));
    }
}
