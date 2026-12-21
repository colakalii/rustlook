//! `ammonia` tabanlı izin listesi temizliği.

use super::policy::{
    CLEAN_CONTENT_TAGS, GENERIC_ATTRIBUTES, HtmlPolicy, RemoteContent, STYLE_PROPERTIES, TAG_ATTRIBUTES, TAGS,
};
use super::css::sanitize_stylesheet;
use super::tracking::{is_tracker_url, prescan};
use ammonia::{Builder, UrlRelative};
use rustlook_core::{DomainError, DomainResult};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// `cid:` adresindeki Content-ID'yi uygulamanın iç belirtecine çevirir (ör. ekin
/// blob özeti). Belirteç yalnızca `[A-Za-z0-9._-]` içerebilir; aksi halde görsel atılır.
pub trait CidResolver: Send + Sync {
    /// Content-ID (açılı parantezsiz, yüzde kodlaması çözülmüş) → belirteç.
    fn resolve(&self, content_id: &str) -> Option<String>;
}

impl<F> CidResolver for F
where
    F: Fn(&str) -> Option<String> + Send + Sync,
{
    fn resolve(&self, content_id: &str) -> Option<String> {
        self(content_id)
    }
}

/// Temizlik sırasında yapılanların özeti (UI: "Görselleri göster" çubuğu vb.).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SanitizeReport {
    /// Politika gereği kaldırılan harici görseller.
    pub blocked_remote_images: u32,
    /// Kaldırılan takip pikselleri.
    pub removed_trackers: u32,
    /// İç adrese çevrilen `cid:` görselleri.
    pub resolved_inline_images: u32,
    /// Karşılığı bulunamayan `cid:` görselleri.
    pub unresolved_inline_images: u32,
}

/// Temizlenmiş HTML ve rapor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedHtml {
    /// Güvenli HTML parçası: `<div class="<kapsam>">` içinde, varsa temizlenmiş
    /// `<style>` bloğu ve gövde içeriği.
    pub html: String,
    /// Yapılanlar.
    pub report: SanitizeReport,
}

#[derive(Default)]
struct Counters {
    blocked: AtomicU32,
    trackers: AtomicU32,
    resolved: AtomicU32,
    unresolved: AtomicU32,
}

impl Counters {
    fn bump(counter: &AtomicU32) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Politikaya bağlı, yeniden kullanılabilir temizleyici.
#[derive(Debug, Clone, Default)]
pub struct HtmlSanitizer {
    policy: HtmlPolicy,
}

impl HtmlSanitizer {
    /// Verilen politikayla.
    #[must_use]
    pub fn new(policy: HtmlPolicy) -> Self {
        Self { policy }
    }

    /// Politika.
    #[must_use]
    pub fn policy(&self) -> &HtmlPolicy {
        &self.policy
    }

    /// HTML'i temizler. CPU yoğundur; async bağlamda [`HtmlSanitizer::sanitize_async`] kullanın.
    ///
    /// # Errors
    /// Girdi [`HtmlPolicy::max_input_bytes`]'tan büyükse [`DomainError::Validation`].
    pub fn sanitize(&self, html: &str, cids: Arc<dyn CidResolver>) -> DomainResult<SanitizedHtml> {
        if html.len() > self.policy.max_input_bytes {
            return Err(DomainError::Validation(format!(
                "HTML gövdesi çok büyük ({} bayt); düz metin gösterilmeli",
                html.len()
            )));
        }
        let scan = prescan(html);
        let trackers = Arc::new(scan.trackers);
        let counters = Arc::new(Counters::default());
        let filter = UrlFilter {
            policy: self.policy.clone(),
            trackers,
            cids,
            counters: Arc::clone(&counters),
        };

        let tag_attributes: HashMap<&str, HashSet<&str>> = TAG_ATTRIBUTES
            .iter()
            .map(|(tag, attrs)| (*tag, attrs.iter().copied().collect()))
            .collect();
        let cleaned = Builder::empty()
            .tags(TAGS.iter().copied().collect())
            .clean_content_tags(CLEAN_CONTENT_TAGS.iter().copied().collect())
            .generic_attributes(GENERIC_ATTRIBUTES.iter().copied().collect())
            .tag_attributes(tag_attributes)
            .filter_style_properties(STYLE_PROPERTIES.iter().copied().collect())
            .url_schemes(["http", "https", "mailto", "cid", "data"].into_iter().collect())
            .url_relative(UrlRelative::Deny)
            .link_rel(Some("noopener noreferrer nofollow"))
            .id_prefix(Some(self.policy.id_prefix))
            .strip_comments(true)
            .attribute_filter(move |element, attribute, value| filter.apply(element, attribute, value))
            .clean(html)
            .to_string();

        let stylesheet = if self.policy.keep_style_blocks {
            sanitize_stylesheet(&scan.styles, self.policy.scope_class, self.policy.id_prefix)
        } else {
            String::new()
        };
        let mut wrapped = String::with_capacity(cleaned.len() + stylesheet.len() + 64);
        wrapped.push_str("<div class=\"");
        wrapped.push_str(self.policy.scope_class);
        wrapped.push_str("\">");
        if !stylesheet.is_empty() {
            wrapped.push_str("<style>");
            wrapped.push_str(&stylesheet);
            wrapped.push_str("</style>");
        }
        wrapped.push_str(&cleaned);
        wrapped.push_str("</div>");

        let load = |c: &AtomicU32| c.load(Ordering::Relaxed);
        Ok(SanitizedHtml {
            html: wrapped,
            report: SanitizeReport {
                blocked_remote_images: load(&counters.blocked),
                removed_trackers: load(&counters.trackers),
                resolved_inline_images: load(&counters.resolved),
                unresolved_inline_images: load(&counters.unresolved),
            },
        })
    }

    /// [`HtmlSanitizer::sanitize`]'ı `spawn_blocking` içinde çalıştırır.
    ///
    /// # Errors
    /// Temizleme hatası veya görev çökmesi.
    pub async fn sanitize_async(&self, html: String, cids: Arc<dyn CidResolver>) -> DomainResult<SanitizedHtml> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.sanitize(&html, cids))
            .await
            .map_err(|e| DomainError::TaskFailed {
                context: "HTML temizleme",
                message: e.to_string(),
            })?
    }
}

struct UrlFilter {
    policy: HtmlPolicy,
    trackers: Arc<HashSet<String>>,
    cids: Arc<dyn CidResolver>,
    counters: Arc<Counters>,
}

const DATA_IMAGE_PREFIXES: &[&str] = &[
    "data:image/png;",
    "data:image/png,",
    "data:image/gif;",
    "data:image/gif,",
    "data:image/jpeg;",
    "data:image/jpeg,",
    "data:image/jpg;",
    "data:image/webp;",
];

fn has_prefix_ci(value: &str, prefix: &str) -> bool {
    value.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// `%40` gibi yüzde kodlamalarını çözer (geçersiz dizileri olduğu gibi bırakır).
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = ((*h as char).to_digit(16), (*l as char).to_digit(16))
        {
            out.push(u8::try_from(h * 16 + l).unwrap_or(b'?'));
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl UrlFilter {
    fn apply<'u>(&self, element: &str, attribute: &str, value: &'u str) -> Option<Cow<'u, str>> {
        match (element, attribute) {
            ("img", "src") => self.image(value),
            ("a", "href") => {
                let lower_ok = ["http:", "https:", "mailto:"].iter().any(|p| has_prefix_ci(value.trim(), p));
                lower_ok.then_some(Cow::Borrowed(value))
            }
            (_, "style") => {
                let lower = value.to_ascii_lowercase();
                // Belt and braces: izinli özelliklerde bile url()/expression() kalmasın.
                (!(lower.contains("url(") || lower.contains("expression") || lower.contains("\\")))
                    .then_some(Cow::Borrowed(value))
            }
            _ => Some(Cow::Borrowed(value)),
        }
    }

    fn image<'u>(&self, value: &'u str) -> Option<Cow<'u, str>> {
        let trimmed = value.trim();
        if has_prefix_ci(trimmed, "cid:") {
            let content_id = percent_decode(trimmed.get(4..).unwrap_or_default());
            let content_id = content_id.trim().trim_start_matches('<').trim_end_matches('>');
            return match self.cids.resolve(content_id).filter(|t| valid_token(t)) {
                Some(token) => {
                    Counters::bump(&self.counters.resolved);
                    Some(Cow::Owned(format!("{}:{token}", self.policy.inline_scheme)))
                }
                None => {
                    Counters::bump(&self.counters.unresolved);
                    None
                }
            };
        }
        if has_prefix_ci(trimmed, "data:") {
            let allowed = self.policy.allow_data_images && DATA_IMAGE_PREFIXES.iter().any(|p| has_prefix_ci(trimmed, p));
            return allowed.then_some(Cow::Borrowed(value));
        }
        if has_prefix_ci(trimmed, "http:") || has_prefix_ci(trimmed, "https:") {
            if self.trackers.contains(value) || self.trackers.contains(trimmed) || is_tracker_url(trimmed) {
                Counters::bump(&self.counters.trackers);
                return None;
            }
            return match self.policy.remote_images {
                RemoteContent::Allow => Some(Cow::Borrowed(value)),
                RemoteContent::Block => {
                    Counters::bump(&self.counters.blocked);
                    None
                }
            };
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_cids() -> Arc<dyn CidResolver> {
        Arc::new(|_: &str| None)
    }

    fn clean(policy: HtmlPolicy, html: &str) -> SanitizedHtml {
        match HtmlSanitizer::new(policy).sanitize(html, no_cids()) {
            Ok(result) => result,
            Err(error) => panic!("temizleme başarısız: {error}"),
        }
    }

    #[test]
    fn strips_active_content() {
        let out = clean(
            HtmlPolicy::default(),
            r#"<script>alert(1)</script><style>p{color:red}</style>
               <p onclick="x()" style="color:blue;background-image:url(https://t.example/a.png)">Merhaba</p>
               <span style="color:red;position:fixed">kırmızı</span>
               <a href="javascript:alert(1)">kötü</a><a href="https://iyi.example/">iyi</a>
               <form action="https://x"><input name=p></form><iframe src="https://x"></iframe>
               <svg><script>1</script></svg><!-- yorum -->"#,
        );
        let html = out.html.to_ascii_lowercase();
        for bad in ["<script", "alert", "onclick", "javascript", "<form", "<input", "<iframe", "<svg", "url(", "<!--"] {
            assert!(!html.contains(bad), "{bad} kalmamalı: {html}");
        }
        assert!(html.contains("<style>.olr-mail p{color:red;}</style>"), "{html}");
        assert!(html.starts_with(r#"<div class="olr-mail">"#));
        assert!(html.contains("merhaba"));
        assert!(html.contains("color:red"), "güvenli stil korunmalı");
        assert!(!html.contains("position"), "izinsiz CSS özelliği atılmalı");
        assert!(!html.contains("color:blue"), "url() içeren stil tümden atılmalı");
        assert!(html.contains(r#"href="https://iyi.example/""#));
        assert!(html.contains("noopener"));
    }

    #[test]
    fn blocks_remote_images_by_default() {
        let out = clean(HtmlPolicy::default(), r#"<img src="https://cdn.example/logo.png" alt="logo">"#);
        assert!(!out.html.contains("cdn.example"));
        assert!(out.html.contains(r#"alt="logo""#));
        assert_eq!(out.report.blocked_remote_images, 1);
    }

    #[test]
    fn removes_trackers_even_when_images_allowed() {
        let policy = HtmlPolicy {
            remote_images: RemoteContent::Allow,
            ..HtmlPolicy::default()
        };
        let out = clean(
            policy,
            r#"<img src="https://cdn.example/logo.png" width="120">
               <img src="https://t.example/p.gif" width="1" height="1">
               <img src="https://u1.ct.sendgrid.net/wf/open?upn=x">"#,
        );
        assert!(out.html.contains("https://cdn.example/logo.png"));
        assert!(!out.html.contains("t.example"));
        assert!(!out.html.contains("sendgrid"));
        assert_eq!(out.report.removed_trackers, 2);
        assert_eq!(out.report.blocked_remote_images, 0);
    }

    #[test]
    fn rewrites_cid_images_and_filters_data_urls() {
        let resolver: Arc<dyn CidResolver> = Arc::new(|id: &str| (id == "logo@ornek").then(|| "abc123".to_owned()));
        let out = HtmlSanitizer::default()
            .sanitize(
                r#"<img src="cid:logo%40ornek"><img src="cid:yok@ornek">
                   <img src="data:image/png;base64,iVBORw0KGgo="><img src="data:image/svg+xml;base64,PHN2Zz4=">"#,
                resolver,
            )
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(out.html.contains(r#"src="olr-blob:abc123""#));
        assert!(out.html.contains("data:image/png;base64"));
        assert!(!out.html.contains("svg"));
        assert_eq!(out.report.resolved_inline_images, 1);
        assert_eq!(out.report.unresolved_inline_images, 1);
    }

    #[test]
    fn style_blocks_are_scoped_and_ids_prefixed() {
        let out = clean(
            HtmlPolicy::default(),
            r#"<html><head><style>
                 body { background-color: #f4f4f4 } #ust .baslik { font-size: 22px }
                 .kart { background: url(https://t.example/p.gif); border: 1px solid #ddd }
                 @import "https://t.example/a.css";
               </style></head>
               <body><div id="ust"><h1 class="baslik">Bülten</h1></div><div class="kart">x</div>
               <style>@media (max-width: 600px) { .kart { width: 100% } }</style></body></html>"#,
        );
        let html = &out.html;
        assert!(html.contains(".olr-mail{background-color:#f4f4f4;}"), "{html}");
        assert!(html.contains(".olr-mail #olr-m-ust .baslik{font-size:22px;}"), "{html}");
        assert!(html.contains(".olr-mail .kart{border:1px solid #ddd;}"), "{html}");
        assert!(html.contains("@media (max-width: 600px){.olr-mail .kart{width:100%;}}"), "{html}");
        assert!(html.contains(r#"id="olr-m-ust""#), "{html}");
        assert!(html.contains(r#"class="baslik""#), "{html}");
        assert!(!html.contains("t.example"), "{html}");
        assert_eq!(html.matches("<style>").count(), 1);
    }

    #[test]
    fn style_blocks_can_be_disabled() {
        let policy = HtmlPolicy {
            keep_style_blocks: false,
            ..HtmlPolicy::default()
        };
        let out = clean(policy, "<style>p{color:red}</style><p>x</p>");
        assert!(!out.html.contains("<style>"));
    }

    #[test]
    fn rejects_oversized_input() {
        let policy = HtmlPolicy {
            max_input_bytes: 10,
            ..HtmlPolicy::default()
        };
        assert!(HtmlSanitizer::new(policy).sanitize("<p>çok uzun bir gövde</p>", no_cids()).is_err());
    }

    #[test]
    fn percent_decoding_is_lenient() {
        assert_eq!(percent_decode("a%40b"), "a@b");
        assert_eq!(percent_decode("a%4"), "a%4");
        assert_eq!(percent_decode("%zz"), "%zz");
    }
}
