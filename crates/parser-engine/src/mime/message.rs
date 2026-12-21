//! Async MIME sürücüsü: belirteçleyici olaylarını sınıflandırır ve sink'e akıtır.
//!
//! İş, okunan her 64 KiB'lık parça için sınırlıdır (satır tarama, base64/QP, karakter
//! seti) ve her parçada `await` noktası vardır; bu yüzden Tokio işçisini uzun süre
//! tutmaz ve `spawn_blocking` gerektirmez. TNEF içindeki sıkıştırılmış RTF açma
//! gibi bloklu işler boyut sınırlıdır ([`ParseLimits`]).

use super::charset::TextDecoder;
use super::headers::{Disposition, MessageHeaders, PartHeaders};
use super::sink::{PartRole, PartSink, SinkPart};
use super::stream::{MimeEvent, MimeTokenizer, PartInfo};
use crate::tnef::{TnefAttachmentMeta, TnefBody, TnefDecoder, TnefEvent};
use crate::{ParseLimits, ParseWarning};
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const READ_CHUNK: usize = 64 * 1024;
/// HTML'den önizleme üretmek için saklanan en fazla bayt.
const HTML_SNIPPET_SOURCE: usize = 64 * 1024;

/// Ekin kaynağı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentSource {
    /// Doğrudan MIME parçası.
    Mime,
    /// `winmail.dat` (TNEF) içinden çıkarıldı.
    Tnef,
}

/// Saklanmış gövde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBody<T> {
    /// Sink'in saklama referansı.
    pub stored: T,
    /// UTF-8 bayt boyutu.
    pub size: u64,
    /// Kaynak parça yolu.
    pub part_path: String,
}

/// Saklanmış ek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAttachment<T> {
    /// Parça yolu (TNEF ekleri için `<yol>.tnef<n>`).
    pub part_path: String,
    /// Dosya adı.
    pub filename: Option<String>,
    /// Küçük harf MIME türü.
    pub content_type: String,
    /// Normalleştirilmiş Content-ID.
    pub content_id: Option<String>,
    /// Satır içi (gövdede gösterilen) mi.
    pub inline: bool,
    /// Çözülmüş içerik boyutu.
    pub size: u64,
    /// Sink'in saklama referansı.
    pub stored: T,
    /// Kaynak.
    pub source: AttachmentSource,
}

/// Ayrıştırılmış ileti.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMessage<T> {
    /// Zarf başlıkları.
    pub headers: MessageHeaders,
    /// Düz metin gövdesi.
    pub text_body: Option<ParsedBody<T>>,
    /// HTML gövdesi (temizlenmemiş; gösterim öncesi `security-vault` ile temizlenmeli).
    pub html_body: Option<ParsedBody<T>>,
    /// RTF gövdesi (yalnızca TNEF iletilerinde).
    pub rtf_body: Option<ParsedBody<T>>,
    /// Ekler ve satır içi görseller.
    pub attachments: Vec<ParsedAttachment<T>>,
    /// Liste önizlemesi.
    pub snippet: String,
    /// Okunan ham bayt sayısı.
    pub raw_size: u64,
    /// Ölümcül olmayan sorunlar.
    pub warnings: Vec<ParseWarning>,
}

impl<T> ParsedMessage<T> {
    /// Satır içi olmayan eki var mı (liste ataç simgesi).
    #[must_use]
    pub fn has_attachments(&self) -> bool {
        self.attachments.iter().any(|a| !a.inline)
    }

    /// Content-ID ile ek (HTML'deki `cid:` görselleri için).
    #[must_use]
    pub fn attachment_by_content_id(&self, content_id: &str) -> Option<&ParsedAttachment<T>> {
        self.attachments.iter().find(|a| a.content_id.as_deref() == Some(content_id))
    }
}

fn io_err(context: &'static str) -> impl FnOnce(std::io::Error) -> DomainError {
    move |error| DomainError::io(context, &error)
}

async fn write<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> DomainResult<()> {
    writer.write_all(data).await.map_err(io_err("parça yazma"))
}

struct BodyState<W> {
    role: PartRole,
    writer: W,
    decoder: TextDecoder,
    path: String,
    size: u64,
}

struct AttachmentState<W> {
    writer: W,
    path: String,
    headers: PartHeaders,
    size: u64,
}

struct TnefState<W> {
    decoder: TnefDecoder,
    path: String,
    headers: PartHeaders,
    raw: Option<AttachmentState<W>>,
    open: Option<(W, u32, u64)>,
    metas: HashMap<u32, TnefAttachmentMeta>,
    slots: HashMap<u32, usize>,
}

enum Current<W> {
    None,
    Body(BodyState<W>),
    Attachment(AttachmentState<W>),
    Tnef(Box<TnefState<W>>),
}

struct Driver<'s, S: PartSink> {
    sink: &'s mut S,
    limits: ParseLimits,
    current: Current<S::Writer>,
    message: ParsedMessage<S::Stored>,
    text_claimed: bool,
    html_claimed: bool,
    text_snippet: String,
    html_snippet: String,
    scratch: String,
}

fn is_tnef(headers: &PartHeaders) -> bool {
    matches!(headers.content_type.as_str(), "application/ms-tnef" | "application/vnd.ms-tnef")
        || headers.filename.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("winmail.dat"))
}

fn apply_meta<T>(attachment: &mut ParsedAttachment<T>, meta: &TnefAttachmentMeta) {
    if let Some(name) = meta.filename() {
        attachment.filename = Some(name.to_owned());
    }
    if let Some(mime) = &meta.mime_type {
        attachment.content_type.clone_from(mime);
    }
    if meta.content_id.is_some() {
        attachment.content_id.clone_from(&meta.content_id);
        attachment.inline = true;
    }
}

fn push_capped(target: &mut String, text: &str, cap: usize) {
    if target.len() < cap {
        let room = cap - target.len();
        let mut end = room.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        target.push_str(text.get(..end).unwrap_or_default());
    }
}

/// `&#55357;&#56842;` gibi UTF-16 vekil çifti olarak yazılmış sayısal
/// varlıkları (Outlook emoji yazımı) tek karaktere birleştirir; tek başına
/// kalan vekil atılır. Aksi hâlde metin çevirisi her yarıyı "�" yapar.
fn join_surrogate_entities(html: &str) -> std::borrow::Cow<'_, str> {
    if !html.contains("&#") {
        return std::borrow::Cow::Borrowed(html);
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let mut high: Option<u32> = None;
    while let Some(at) = rest.find("&#") {
        let (before, from) = rest.split_at(at);
        if !before.is_empty() {
            high = None;
            out.push_str(before);
        }
        match parse_numeric_entity(from) {
            Some((code, len)) if (0xD800..0xDC00).contains(&code) => {
                high = Some(code);
                rest = from.get(len..).unwrap_or_default();
            }
            Some((code, len)) if (0xDC00..0xE000).contains(&code) => {
                if let Some(c) = high.take().and_then(|h| char::from_u32(0x10000 + ((h - 0xD800) << 10) + (code - 0xDC00))) {
                    out.push(c);
                }
                rest = from.get(len..).unwrap_or_default();
            }
            _ => {
                high = None;
                out.push_str("&#");
                rest = from.get(2..).unwrap_or_default();
            }
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// `&#123;` / `&#x7B;` → (kod, uzunluk).
fn parse_numeric_entity(text: &str) -> Option<(u32, usize)> {
    let body = text.strip_prefix("&#")?;
    let end = body.find(';').filter(|&e| e > 0 && e <= 8)?;
    let digits = body.get(..end)?;
    let code = match digits.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => digits.parse().ok()?,
    };
    Some((code, end + 3))
}

fn finalize_snippet(source: &str, chars: usize) -> String {
    // U+FFFD: iletinin kendisinde bulunan "çözülemedi" işareti. Çoğunlukla bir
    // aracı (ör. Google Grupları) bozuk bir bölünmez boşluğu yeniden kodlarken
    // koyar; önizlemede boşluk olarak gösterilir.
    let source = source.replace('\u{fffd}', " ");
    let collapsed = source.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(chars).collect()
}

impl<S: PartSink> Driver<'_, S> {
    fn snippet_cap(&self) -> usize {
        self.limits.snippet_chars.saturating_mul(8)
    }

    async fn handle(&mut self, event: MimeEvent) -> DomainResult<()> {
        match event {
            MimeEvent::RootHeaders(headers) => self.message.headers = *headers,
            MimeEvent::PartStart(info) => self.start(info).await?,
            MimeEvent::PartData(data) => self.data(&data).await?,
            MimeEvent::PartEnd => self.end().await?,
            MimeEvent::Warning(warning) => self.message.warnings.push(warning),
        }
        Ok(())
    }

    async fn start(&mut self, info: PartInfo) -> DomainResult<()> {
        let PartInfo { path, headers } = info;
        let as_body = headers.disposition != Disposition::Attachment && headers.filename.is_none();
        if is_tnef(&headers) {
            self.current = Current::Tnef(Box::new(TnefState {
                decoder: TnefDecoder::new(self.limits.clone()),
                path,
                headers,
                raw: None,
                open: None,
                metas: HashMap::new(),
                slots: HashMap::new(),
            }));
            return Ok(());
        }
        let role = match headers.content_type.as_str() {
            "text/plain" if as_body && !self.text_claimed => Some(PartRole::BodyText),
            "text/html" if as_body && !self.html_claimed => Some(PartRole::BodyHtml),
            _ => None,
        };
        if let Some(role) = role {
            let (content_type, claimed) = match role {
                PartRole::BodyText => ("text/plain; charset=utf-8", &mut self.text_claimed),
                _ => ("text/html; charset=utf-8", &mut self.html_claimed),
            };
            *claimed = true;
            let writer = self
                .sink
                .create(&SinkPart {
                    role,
                    path: path.clone(),
                    content_type: content_type.to_owned(),
                    filename: None,
                })
                .await?;
            let decoder = TextDecoder::for_label(headers.charset.as_deref(), &mut self.message.warnings);
            self.current = Current::Body(BodyState {
                role,
                writer,
                decoder,
                path,
                size: 0,
            });
        } else {
            let writer = self
                .sink
                .create(&SinkPart {
                    role: PartRole::Attachment,
                    path: path.clone(),
                    content_type: headers.content_type.clone(),
                    filename: headers.filename.clone(),
                })
                .await?;
            self.current = Current::Attachment(AttachmentState {
                writer,
                path,
                headers,
                size: 0,
            });
        }
        Ok(())
    }

    async fn data(&mut self, data: &[u8]) -> DomainResult<()> {
        match &mut self.current {
            Current::None => {}
            Current::Body(body) => {
                self.scratch.clear();
                body.decoder.decode(data, &mut self.scratch);
                write(&mut body.writer, self.scratch.as_bytes()).await?;
                body.size += self.scratch.len() as u64;
                let cap = self.limits.snippet_chars.saturating_mul(8);
                match body.role {
                    PartRole::BodyText => push_capped(&mut self.text_snippet, &self.scratch, cap),
                    _ => push_capped(&mut self.html_snippet, &self.scratch, HTML_SNIPPET_SOURCE),
                }
            }
            Current::Attachment(attachment) => {
                write(&mut attachment.writer, data).await?;
                attachment.size += data.len() as u64;
            }
            Current::Tnef(_) => {
                let mut events = Vec::new();
                if let Current::Tnef(tnef) = &mut self.current {
                    tnef.decoder.feed(data, &mut events);
                }
                for event in events {
                    self.tnef_event(event).await?;
                }
            }
        }
        Ok(())
    }

    async fn end(&mut self) -> DomainResult<()> {
        match std::mem::replace(&mut self.current, Current::None) {
            Current::None => {}
            Current::Body(mut body) => {
                self.scratch.clear();
                body.decoder.finish(&mut self.scratch);
                write(&mut body.writer, self.scratch.as_bytes()).await?;
                body.size += self.scratch.len() as u64;
                if body.role == PartRole::BodyText {
                    let cap = self.snippet_cap();
                    push_capped(&mut self.text_snippet, &self.scratch, cap);
                }
                let stored = self.sink.finish(body.writer).await?;
                let parsed = ParsedBody {
                    stored,
                    size: body.size,
                    part_path: body.path,
                };
                match body.role {
                    PartRole::BodyText => self.message.text_body = Some(parsed),
                    _ => self.message.html_body = Some(parsed),
                }
            }
            Current::Attachment(attachment) => self.finish_attachment(attachment).await?,
            Current::Tnef(mut tnef) => {
                let mut events = Vec::new();
                tnef.decoder.finish(&mut events);
                self.current = Current::Tnef(tnef);
                for event in events {
                    self.tnef_event(event).await?;
                }
                if let Current::Tnef(mut tnef) = std::mem::replace(&mut self.current, Current::None) {
                    if let Some((writer, index, size)) = tnef.open.take() {
                        self.finish_tnef_attachment(&mut tnef, writer, index, size).await?;
                    }
                    if let Some(raw) = tnef.raw.take() {
                        self.finish_attachment(raw).await?;
                    }
                    for (index, slot) in &tnef.slots {
                        if let (Some(meta), Some(attachment)) =
                            (tnef.metas.get(index), self.message.attachments.get_mut(*slot))
                        {
                            apply_meta(attachment, meta);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn finish_attachment(&mut self, attachment: AttachmentState<S::Writer>) -> DomainResult<()> {
        let stored = self.sink.finish(attachment.writer).await?;
        let headers = attachment.headers;
        // Satır içi = gövdede gösterilebilecek görsel (`cid:` ile). `inline`
        // işaretli PDF gibi parçalar (Apple Mail) kullanıcıya ek olarak görünür.
        let inline = headers.disposition != Disposition::Attachment
            && headers.content_id.is_some()
            && headers.content_type.starts_with("image/");
        self.message.attachments.push(ParsedAttachment {
            part_path: attachment.path,
            filename: headers.filename,
            content_type: headers.content_type,
            content_id: headers.content_id,
            inline,
            size: attachment.size,
            stored,
            source: AttachmentSource::Mime,
        });
        Ok(())
    }

    async fn finish_tnef_attachment(
        &mut self,
        tnef: &mut TnefState<S::Writer>,
        writer: S::Writer,
        index: u32,
        size: u64,
    ) -> DomainResult<()> {
        let stored = self.sink.finish(writer).await?;
        let mut attachment = ParsedAttachment {
            part_path: format!("{}.tnef{index}", tnef.path),
            filename: None,
            content_type: "application/octet-stream".to_owned(),
            content_id: None,
            inline: false,
            size,
            stored,
            source: AttachmentSource::Tnef,
        };
        if let Some(meta) = tnef.metas.get(&index) {
            apply_meta(&mut attachment, meta);
        }
        tnef.slots.insert(index, self.message.attachments.len());
        self.message.attachments.push(attachment);
        Ok(())
    }

    async fn store_body(&mut self, role: PartRole, path: String, content_type: &str, bytes: &[u8]) -> DomainResult<ParsedBody<S::Stored>> {
        let mut writer = self
            .sink
            .create(&SinkPart {
                role,
                path: path.clone(),
                content_type: content_type.to_owned(),
                filename: None,
            })
            .await?;
        write(&mut writer, bytes).await?;
        let stored = self.sink.finish(writer).await?;
        Ok(ParsedBody {
            stored,
            size: bytes.len() as u64,
            part_path: path,
        })
    }

    async fn tnef_event(&mut self, event: TnefEvent) -> DomainResult<()> {
        let Current::Tnef(mut tnef) = std::mem::replace(&mut self.current, Current::None) else {
            return Ok(());
        };
        let result = self.tnef_event_inner(&mut tnef, event).await;
        self.current = Current::Tnef(tnef);
        result
    }

    async fn tnef_event_inner(&mut self, tnef: &mut TnefState<S::Writer>, event: TnefEvent) -> DomainResult<()> {
        match event {
            TnefEvent::Raw(bytes) => {
                if tnef.raw.is_none() {
                    let writer = self
                        .sink
                        .create(&SinkPart {
                            role: PartRole::Attachment,
                            path: tnef.path.clone(),
                            content_type: tnef.headers.content_type.clone(),
                            filename: tnef.headers.filename.clone(),
                        })
                        .await?;
                    tnef.raw = Some(AttachmentState {
                        writer,
                        path: tnef.path.clone(),
                        headers: tnef.headers.clone(),
                        size: 0,
                    });
                }
                if let Some(raw) = &mut tnef.raw {
                    write(&mut raw.writer, &bytes).await?;
                    raw.size += bytes.len() as u64;
                }
            }
            TnefEvent::AttachmentStart { index } => {
                let filename = tnef.metas.get(&index).and_then(|m| m.filename().map(str::to_owned));
                let writer = self
                    .sink
                    .create(&SinkPart {
                        role: PartRole::Attachment,
                        path: format!("{}.tnef{index}", tnef.path),
                        content_type: "application/octet-stream".to_owned(),
                        filename,
                    })
                    .await?;
                tnef.open = Some((writer, index, 0));
            }
            TnefEvent::AttachmentData(bytes) => {
                if let Some((writer, _, size)) = &mut tnef.open {
                    write(writer, &bytes).await?;
                    *size += bytes.len() as u64;
                }
            }
            TnefEvent::AttachmentEnd => {
                if let Some((writer, index, size)) = tnef.open.take() {
                    self.finish_tnef_attachment(tnef, writer, index, size).await?;
                }
            }
            TnefEvent::AttachmentMeta { index, meta } => {
                let merged = tnef.metas.entry(index).or_default();
                merged.merge_from(meta);
                if let (Some(slot), Some(merged)) = (tnef.slots.get(&index), tnef.metas.get(&index))
                    && let Some(attachment) = self.message.attachments.get_mut(*slot)
                {
                    apply_meta(attachment, merged);
                }
            }
            TnefEvent::Body(TnefBody::Text(text)) if !self.text_claimed => {
                self.text_claimed = true;
                let cap = self.snippet_cap();
                push_capped(&mut self.text_snippet, &text, cap);
                let path = format!("{}.tnef-body", tnef.path);
                let body = self.store_body(PartRole::BodyText, path, "text/plain; charset=utf-8", text.as_bytes()).await?;
                self.message.text_body = Some(body);
            }
            TnefEvent::Body(TnefBody::Html(html)) if !self.html_claimed => {
                self.html_claimed = true;
                push_capped(&mut self.html_snippet, &html, HTML_SNIPPET_SOURCE);
                let path = format!("{}.tnef-html", tnef.path);
                let body = self.store_body(PartRole::BodyHtml, path, "text/html; charset=utf-8", html.as_bytes()).await?;
                self.message.html_body = Some(body);
            }
            TnefEvent::Body(TnefBody::Rtf(rtf)) if self.message.rtf_body.is_none() => {
                let path = format!("{}.tnef-rtf", tnef.path);
                let body = self.store_body(PartRole::BodyRtf, path, "application/rtf", &rtf).await?;
                self.message.rtf_body = Some(body);
            }
            TnefEvent::Body(_) => {}
            TnefEvent::Warning(warning) => self.message.warnings.push(warning),
        }
        Ok(())
    }
}

/// Ham iletiyi akışla ayrıştırır; gövdeleri ve ekleri `sink`'e yazar.
///
/// Bellek kullanımı ileti boyutundan bağımsızdır (bkz. modül belgesi). Bozuk
/// girdi hata değil, [`ParsedMessage::warnings`] üretir; yalnızca okuma ve sink
/// hataları ölümcüldür.
///
/// # Errors
/// Okuma/yazma G/Ç hatası veya sink hatası.
pub async fn parse_message<R, S>(mut reader: R, sink: &mut S, limits: &ParseLimits) -> DomainResult<ParsedMessage<S::Stored>>
where
    R: AsyncRead + Unpin + Send,
    S: PartSink,
{
    let mut tokenizer = MimeTokenizer::new(limits.clone());
    let mut driver = Driver {
        sink,
        limits: limits.clone(),
        current: Current::None,
        message: ParsedMessage {
            headers: MessageHeaders::default(),
            text_body: None,
            html_body: None,
            rtf_body: None,
            attachments: Vec::new(),
            snippet: String::new(),
            raw_size: 0,
            warnings: Vec::new(),
        },
        text_claimed: false,
        html_claimed: false,
        text_snippet: String::new(),
        html_snippet: String::new(),
        scratch: String::new(),
    };
    let mut buffer = vec![0u8; READ_CHUNK];
    let mut events = Vec::new();
    loop {
        let read = reader.read(&mut buffer).await.map_err(io_err("ileti okuma"))?;
        if read == 0 {
            break;
        }
        driver.message.raw_size += read as u64;
        tokenizer.feed(buffer.get(..read).unwrap_or_default(), &mut events);
        for event in events.drain(..) {
            driver.handle(event).await?;
        }
    }
    tokenizer.finish(&mut events);
    for event in events.drain(..) {
        driver.handle(event).await?;
    }
    driver.end().await?;

    let source = if driver.text_snippet.trim().is_empty() {
        mail_parser::html_to_text(&join_surrogate_entities(&driver.html_snippet))
    } else {
        std::mem::take(&mut driver.text_snippet)
    };
    driver.message.snippet = finalize_snippet(&source, limits.snippet_chars);
    Ok(driver.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime::MemorySink;

    #[test]
    fn surrogate_entities_are_joined() {
        assert_eq!(join_surrogate_entities("a&#55357;&#56842;b &amp; &#233; &#xD83D;"), "a\u{1F60A}b &amp; &#233; ");
        assert_eq!(join_surrogate_entities("düz"), "düz");
    }
    use crate::tnef::decoder::build::{attribute, tnef};
    use crate::tnef::decoder::{ATT_ATTACH_DATA, ATT_ATTACH_REND_DATA, ATT_ATTACHMENT, ATT_MAPI_PROPS, PR_ATTACH_LONG_FILENAME, PR_BODY_HTML};
    use crate::tnef::mapi::build as mapi;
    use std::io::Cursor;

    #[tokio::test]
    async fn winmail_dat_is_unpacked_into_attachments_and_body() -> DomainResult<()> {
        let attachment_props = mapi::props(&[(0x001F, PR_ATTACH_LONG_FILENAME, mapi::unicode("Sözleşme.docx"))]);
        let message_props = mapi::props(&[(0x001F, PR_BODY_HTML, mapi::unicode("<p>Ek sözleşme</p>"))]);
        let winmail = tnef(&[
            attribute(1, ATT_MAPI_PROPS, &message_props),
            attribute(2, ATT_ATTACH_REND_DATA, &[0; 14]),
            attribute(2, ATT_ATTACH_DATA, b"PK docx icerigi"),
            attribute(2, ATT_ATTACHMENT, &attachment_props),
        ]);
        // Kimlik (identity) aktarım kodlamasıyla gömülür; ikili veri satır sonu
        // içermediği için sınır tespiti etkilenmez.
        let mut raw = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nDuz metin\r\n\
--b\r\nContent-Type: application/ms-tnef; name=winmail.dat\r\nContent-Transfer-Encoding: binary\r\n\r\n"
            .to_vec();
        raw.extend_from_slice(&winmail);
        raw.extend_from_slice(b"\r\n--b--\r\n");

        let parsed = parse_message(Cursor::new(raw), &mut MemorySink, &ParseLimits::default()).await?;
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.attachments.len(), 1);
        let attachment = parsed.attachments.first().ok_or_else(|| DomainError::Integrity("ek yok".into()))?;
        assert_eq!(attachment.filename.as_deref(), Some("Sözleşme.docx"));
        assert_eq!(attachment.stored, b"PK docx icerigi");
        assert_eq!(attachment.source, AttachmentSource::Tnef);
        assert_eq!(attachment.part_path, "2.tnef1");
        // MIME'daki düz metin korunur, HTML TNEF'ten gelir.
        assert_eq!(parsed.text_body.map(|b| b.stored), Some(b"Duz metin".to_vec()));
        assert_eq!(parsed.html_body.map(|b| b.stored), Some("<p>Ek sözleşme</p>".as_bytes().to_vec()));
        Ok(())
    }

    #[tokio::test]
    async fn invalid_tnef_is_kept_as_plain_attachment() -> DomainResult<()> {
        let raw = b"Content-Type: application/ms-tnef; name=winmail.dat\r\n\r\nbu TNEF degil";
        let parsed = parse_message(Cursor::new(raw.to_vec()), &mut MemorySink, &ParseLimits::default()).await?;
        assert_eq!(parsed.attachments.len(), 1);
        let attachment = parsed.attachments.first().ok_or_else(|| DomainError::Integrity("ek yok".into()))?;
        assert_eq!(attachment.stored, b"bu TNEF degil");
        assert_eq!(attachment.filename.as_deref(), Some("winmail.dat"));
        Ok(())
    }
}
