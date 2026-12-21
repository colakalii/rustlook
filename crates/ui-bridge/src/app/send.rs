//! Kullanıcının yazma penceresinden gönderdiği ileti: MIME kurulumu (metin +
//! isteğe bağlı HTML, dosya ekleri, yanıt zinciri başlıkları, ek olarak
//! iletilen özgün ileti) ve Giden Kutusu'na teslim.

use super::outbox::{Outbox, Outgoing};
use base64::Engine as _;
use mail_builder::MessageBuilder;
use mail_builder::mime::MimePart;
use mail_builder::headers::address::Address;
use rustlook_core::ids::{AccountId, MessageId};
use rustlook_core::ports::{BoxedAsyncRead, Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use storage_sync::Storage;
use tokio::io::AsyncReadExt as _;

/// Eklerin toplam üst sınırı (çoğu sunucunun kabul ettiği boyut).
pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

/// Yazma penceresinin gönderdiği taslak.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeDraft {
    /// Gönderen hesap.
    pub account_id: AccountId,
    /// Kime ("Ad <adres>" veya "adres").
    pub to: Vec<String>,
    /// Bilgi.
    #[serde(default)]
    pub cc: Vec<String>,
    /// Gizli.
    #[serde(default)]
    pub bcc: Vec<String>,
    /// Konu.
    pub subject: String,
    /// Düz metin gövde.
    pub body_text: String,
    /// İsteğe bağlı HTML gövde (imza biçimi için). `data:` görselleri satır
    /// içi (`cid:`) parçalara çevrilir.
    #[serde(default)]
    pub body_html: Option<String>,
    /// Yanıtlanan ileti (zincir başlıkları için).
    #[serde(default)]
    pub reply_to: Option<MessageId>,
    /// Ek olarak iletilecek ileti.
    #[serde(default)]
    pub forward_of: Option<MessageId>,
    /// Diskteki ek dosyaları.
    #[serde(default)]
    pub attachments: Vec<PathBuf>,
}

/// Tek alıcı metnini ayrıştırır.
///
/// # Errors
/// Geçerli bir adres yoksa.
pub fn parse_recipient(text: &str) -> DomainResult<(Option<String>, String)> {
    let text = text.trim();
    let (name, address) = match (text.rfind('<'), text.rfind('>')) {
        (Some(open), Some(close)) if open < close => {
            let name = text.get(..open).unwrap_or_default().trim().trim_matches('"').trim();
            (if name.is_empty() { None } else { Some(name.to_owned()) }, text.get(open + 1..close).unwrap_or_default().trim())
        }
        _ => (None, text),
    };
    let valid = address.split_once('@').is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.') && !address.contains(char::is_whitespace));
    if !valid {
        return Err(DomainError::Validation(format!("geçersiz adres: {text}")));
    }
    Ok((name, address.to_owned()))
}

fn addresses(list: &[String]) -> DomainResult<Vec<(Option<String>, String)>> {
    list.iter().filter(|s| !s.trim().is_empty()).map(|s| parse_recipient(s)).collect()
}

fn address_list(list: &[(Option<String>, String)]) -> Address<'static> {
    Address::new_list(list.iter().map(|(name, address)| Address::new_address(name.clone(), address.clone())).collect())
}

/// Dosya uzantısından içerik türü (bilinmeyen: `application/octet-stream`).
#[must_use]
pub fn content_type_for(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "eml" => "message/rfc822",
        "ics" => "text/calendar",
        "vcf" => "text/vcard",
        _ => "application/octet-stream",
    }
}

/// Satır içi görsel: içerik türü, `Content-ID`, bayt.
type InlineImage = (String, String, Vec<u8>);

/// HTML'deki `src="data:image/…;base64,…"` görsellerini `cid:` başvurusuna
/// çevirir; görsel baytları ek bütçesinden düşülür.
fn inline_images(html: &str, domain: &str, budget: &mut u64) -> DomainResult<(String, Vec<InlineImage>)> {
    const MARK: &str = "data:image/";
    let mut out = String::with_capacity(html.len());
    let mut images: Vec<InlineImage> = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find(MARK) {
        let (before, tail) = rest.split_at(pos);
        out.push_str(before);
        let quote_end = tail.find(['"', '\'', ')', ' ']).unwrap_or(tail.len());
        let (uri, after) = tail.split_at(quote_end);
        let parsed = uri.strip_prefix("data:").and_then(|u| u.split_once(";base64,")).and_then(|(ct, b64)| {
            let clean: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
            base64::engine::general_purpose::STANDARD.decode(clean).ok().map(|data| (ct.to_ascii_lowercase(), data))
        });
        match parsed {
            Some((ct, data)) => {
                let len = data.len() as u64;
                if len > *budget {
                    return Err(DomainError::Validation(format!("ekler toplam {} MB sınırını aşıyor", MAX_ATTACHMENT_BYTES / (1024 * 1024))));
                }
                *budget -= len;
                // Aynı görsel (ör. imza logosu iki kez) tek parça olarak gider.
                let cid = match images.iter().find(|(_, _, d)| *d == data) {
                    Some((_, cid, _)) => cid.clone(),
                    None => {
                        let cid = format!("img{}.{}@{domain}", images.len() + 1, uuid::Uuid::now_v7().simple());
                        images.push((ct, cid.clone(), data));
                        cid
                    }
                };
                out.push_str("cid:");
                out.push_str(&cid);
            }
            None => out.push_str(uri),
        }
        rest = after;
    }
    out.push_str(rest);
    Ok((out, images))
}

async fn read_limited(mut reader: BoxedAsyncRead, budget: &mut u64, what: &'static str) -> DomainResult<Vec<u8>> {
    let mut data = Vec::new();
    (&mut reader)
        .take(budget.saturating_add(1))
        .read_to_end(&mut data)
        .await
        .map_err(|e| DomainError::io(what, &e))?;
    let len = data.len() as u64;
    if len > *budget {
        return Err(DomainError::Validation(format!("ekler toplam {} MB sınırını aşıyor", MAX_ATTACHMENT_BYTES / (1024 * 1024))));
    }
    *budget -= len;
    Ok(data)
}

/// Kullanıcı gönderimi.
pub struct UserMailer {
    storage: Arc<Storage>,
    outbox: Arc<Outbox>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for UserMailer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserMailer").finish_non_exhaustive()
    }
}

impl UserMailer {
    /// Yeni hizmet.
    #[must_use]
    pub fn new(storage: Arc<Storage>, outbox: Arc<Outbox>, clock: Arc<dyn Clock>) -> Self {
        Self { storage, outbox, clock }
    }

    /// Taslağı MIME iletisine çevirir (Bcc başlığı yazılmaz).
    ///
    /// # Errors
    /// Geçersiz adres, okunamayan ek, boyut sınırı.
    pub async fn build(&self, draft: &ComposeDraft) -> DomainResult<(Vec<u8>, Vec<String>, Vec<String>)> {
        let to = addresses(&draft.to)?;
        let cc = addresses(&draft.cc)?;
        let bcc = addresses(&draft.bcc)?;
        if to.is_empty() && cc.is_empty() && bcc.is_empty() {
            return Err(DomainError::Validation("en az bir alıcı girin".into()));
        }
        let account = self
            .storage
            .read()
            .account(draft.account_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "account", id: draft.account_id.to_string() })?;
        let domain = account.email_address.rsplit_once('@').map_or("localhost", |(_, d)| d).to_owned();
        let mut builder = MessageBuilder::new()
            .from(Address::new_address(Some(account.display_name.clone()), account.email_address.clone()))
            .subject(draft.subject.trim().to_owned())
            .date(self.clock.now_ms().div_euclid(1000))
            .message_id(format!("{}@{domain}", uuid::Uuid::now_v7().simple()));
        if !to.is_empty() {
            builder = builder.to(address_list(&to));
        }
        if !cc.is_empty() {
            builder = builder.cc(address_list(&cc));
        }
        if let Some(parent) = draft.reply_to
            && let Some(envelope) = self.storage.read().message_envelope(parent).await?
            && let Some(id) = envelope.message_id_header.clone()
        {
            let mut references: Vec<String> = envelope.in_reply_to.iter().cloned().collect();
            references.push(id.clone());
            builder = builder.in_reply_to(id).references(references);
        }

        let mut budget = MAX_ATTACHMENT_BYTES;
        let text = draft.body_text.replace("\r\n", "\n").replace('\n', "\r\n");
        let mut main = match draft.body_html.as_deref().filter(|h| !h.trim().is_empty()) {
            Some(html) => {
                let (html, images) = inline_images(html, &domain, &mut budget)?;
                let alternative = MimePart::new(
                    "multipart/alternative",
                    vec![MimePart::new("text/plain", text), MimePart::new("text/html", html)],
                );
                if images.is_empty() {
                    alternative
                } else {
                    let mut related = vec![alternative];
                    related.extend(images.into_iter().map(|(ct, cid, data)| MimePart::new(ct, data).inline().cid(cid)));
                    MimePart::new("multipart/related", related)
                }
            }
            None => MimePart::new("text/plain", text),
        };
        let mut attached: Vec<MimePart<'static>> = Vec::new();
        for path in &draft.attachments {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("ek").to_owned();
            let file = tokio::fs::File::open(path).await.map_err(|e| DomainError::io("ek dosyası", &e))?;
            let data = read_limited(Box::pin(file), &mut budget, "ek dosyası").await?;
            attached.push(MimePart::new(content_type_for(path), data).attachment(name));
        }
        if let Some(original) = draft.forward_of {
            let envelope = self
                .storage
                .read()
                .message_envelope(original)
                .await?
                .ok_or_else(|| DomainError::NotFound { entity: "message", id: original.to_string() })?;
            let hash = envelope.raw_blob.ok_or_else(|| DomainError::Validation("iletinin gövdesi henüz indirilmedi".into()))?;
            let data = read_limited(self.storage.open_blob(hash).await?, &mut budget, "özgün ileti").await?;
            let subject: String = envelope.subject.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')).take(80).collect();
            let name = if subject.trim().is_empty() { "ileti.eml".to_owned() } else { format!("{}.eml", subject.trim()) };
            attached.push(MimePart::new("message/rfc822", data).attachment(name));
        }
        if !attached.is_empty() {
            let mut mixed = vec![main];
            mixed.extend(attached);
            main = MimePart::new("multipart/mixed", mixed);
        }
        let raw = builder.body(main).write_to_vec().map_err(|e| DomainError::Integrity(format!("ileti yazılamadı: {e}")))?;
        let recipients = to.into_iter().chain(cc).map(|(_, a)| a).collect();
        Ok((raw, recipients, bcc.into_iter().map(|(_, a)| a).collect()))
    }

    /// Taslağı kurar ve Giden Kutusu'na teslim eder.
    ///
    /// # Errors
    /// [`Self::build`] veya kuyruğa alma hatası.
    pub async fn send(&self, draft: &ComposeDraft) -> DomainResult<MessageId> {
        let (raw, recipients, bcc) = self.build(draft).await?;
        let raw: BoxedAsyncRead = Box::pin(std::io::Cursor::new(raw));
        self.outbox.submit(Outgoing { account_id: draft.account_id, raw, recipients, bcc }).await
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn recipients_parse() {
        assert_eq!(parse_recipient("Ayşe Yılmaz <ayse@ornek.com>").unwrap(), (Some("Ayşe Yılmaz".into()), "ayse@ornek.com".into()));
        assert_eq!(parse_recipient(" deniz@ornek.com.tr ").unwrap(), (None, "deniz@ornek.com.tr".into()));
        assert!(parse_recipient("deniz").is_err());
        assert!(parse_recipient("a b@c.d").is_err());
    }

    #[test]
    fn data_images_become_inline_parts() {
        let png = base64::engine::general_purpose::STANDARD.encode([137u8, 80, 78, 71, 1, 2, 3]);
        let html = format!("<p>Saygılarımla</p><img src=\"data:image/png;base64,{png}\"><img src='data:image/png;base64,{png}'>");
        let mut budget = 1000;
        let (out, images) = inline_images(&html, "example.com", &mut budget).unwrap();
        assert_eq!(images.len(), 1, "aynı logo tek parça");
        assert_eq!(out.matches("cid:img1.").count(), 2, "{out}");
        assert!(!out.contains("base64"));
        assert_eq!(budget, 1000 - 7 * 2);
        let mut small = 3;
        assert!(inline_images(&html, "x", &mut small).is_err());
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type_for(Path::new("C:/x/Rapor.PDF")), "application/pdf");
        assert_eq!(content_type_for(Path::new("x.bin")), "application/octet-stream");
    }
}
