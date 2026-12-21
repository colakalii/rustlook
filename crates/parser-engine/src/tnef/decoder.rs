//! Sans-IO TNEF akış çözücü.

use super::mapi::{self, MapiValue};
use super::rtf;
use crate::{ParseLimits, ParseWarning};

const SIGNATURE: u32 = 0x223E_9F78;
pub(crate) const LVL_ATTACHMENT: u8 = 0x02;

pub(crate) const ATT_BODY: u32 = 0x0002_800C;
pub(crate) const ATT_ATTACH_DATA: u32 = 0x0006_800F;
pub(crate) const ATT_ATTACH_TITLE: u32 = 0x0001_8010;
pub(crate) const ATT_MAPI_PROPS: u32 = 0x0006_9003;
pub(crate) const ATT_ATTACH_REND_DATA: u32 = 0x0006_9002;
pub(crate) const ATT_ATTACHMENT: u32 = 0x0006_9005;
pub(crate) const ATT_OEM_CODEPAGE: u32 = 0x0006_9007;

pub(crate) const PR_BODY: u16 = 0x1000;
pub(crate) const PR_RTF_COMPRESSED: u16 = 0x1009;
pub(crate) const PR_BODY_HTML: u16 = 0x1013;
pub(crate) const PR_INTERNET_CPID: u16 = 0x3FDE;
pub(crate) const PR_ATTACH_FILENAME: u16 = 0x3704;
pub(crate) const PR_ATTACH_METHOD: u16 = 0x3705;
pub(crate) const PR_ATTACH_LONG_FILENAME: u16 = 0x3707;
pub(crate) const PR_ATTACH_MIME_TAG: u16 = 0x370E;
pub(crate) const PR_ATTACH_CONTENT_ID: u16 = 0x3712;
const ATTACH_EMBEDDED_MSG: i64 = 5;

/// Bir TNEF ekinin meta verisi; alanlar geldikçe birleştirilir.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TnefAttachmentMeta {
    /// `attAttachTitle` (8.3 olabilir).
    pub title: Option<String>,
    /// `PR_ATTACH_LONG_FILENAME` / `PR_ATTACH_FILENAME`.
    pub long_filename: Option<String>,
    /// `PR_ATTACH_MIME_TAG`.
    pub mime_type: Option<String>,
    /// `PR_ATTACH_CONTENT_ID` (normalleştirilmiş).
    pub content_id: Option<String>,
    /// Gömülü Outlook iletisi (bu sürümde içeriği çıkarılmaz).
    pub embedded_message: bool,
}

impl TnefAttachmentMeta {
    /// En iyi dosya adı.
    #[must_use]
    pub fn filename(&self) -> Option<&str> {
        self.long_filename.as_deref().or(self.title.as_deref())
    }

    pub(crate) fn merge_from(&mut self, other: Self) {
        self.title = other.title.or(self.title.take());
        self.long_filename = other.long_filename.or(self.long_filename.take());
        self.mime_type = other.mime_type.or(self.mime_type.take());
        self.content_id = other.content_id.or(self.content_id.take());
        self.embedded_message |= other.embedded_message;
    }
}

/// TNEF'ten çıkan ileti gövdesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TnefBody {
    /// Düz metin.
    Text(String),
    /// HTML (UTF-8'e çevrilmiş).
    Html(String),
    /// Açılmış RTF.
    Rtf(Vec<u8>),
}

/// Çözücü çıktısı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TnefEvent {
    /// Veri TNEF değil; baytlar olduğu gibi (çağıran düz ek olarak saklar).
    Raw(Vec<u8>),
    /// Ek verisi başladı.
    AttachmentStart { index: u32 },
    /// Ek verisi.
    AttachmentData(Vec<u8>),
    /// Ek verisi bitti.
    AttachmentEnd,
    /// Ek meta verisi (önceki değerlerle birleştirilmeli).
    AttachmentMeta { index: u32, meta: TnefAttachmentMeta },
    /// İleti gövdesi.
    Body(TnefBody),
    /// Ölümcül olmayan sorun.
    Warning(ParseWarning),
}

#[derive(Debug)]
enum Mode {
    Stream,
    Buffer(Vec<u8>),
    Skip,
}

#[derive(Debug)]
enum State {
    Signature,
    NotTnef,
    AttrHeader,
    AttrBody { level: u8, id: u32, remaining: u32, sum: u32, mode: Mode },
    Checksum { level: u8, id: u32, sum: u32, buffered: Option<Vec<u8>> },
}

/// Sans-IO TNEF çözücü.
#[derive(Debug)]
pub(crate) struct TnefDecoder {
    limits: ParseLimits,
    state: State,
    fixed: Vec<u8>,
    attachment: u32,
    data_open: bool,
    codepage: Option<u32>,
}

fn warn(detail: impl Into<String>) -> TnefEvent {
    TnefEvent::Warning(ParseWarning::Tnef { detail: detail.into() })
}

fn le_u32(bytes: &[u8], offset: usize) -> u32 {
    bytes
        .get(offset..offset + 4)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, u32::from_le_bytes)
}

impl TnefDecoder {
    pub(crate) fn new(limits: ParseLimits) -> Self {
        Self {
            limits,
            state: State::Signature,
            fixed: Vec::with_capacity(9),
            attachment: 0,
            data_open: false,
            codepage: None,
        }
    }

    /// `fixed`'i `n` bayta tamamlar; tamamlandıysa `true`.
    fn fill(&mut self, input: &mut &[u8], n: usize) -> bool {
        let need = n.saturating_sub(self.fixed.len());
        let (head, tail) = input.split_at(need.min(input.len()));
        self.fixed.extend_from_slice(head);
        *input = tail;
        self.fixed.len() >= n
    }

    pub(crate) fn feed(&mut self, mut input: &[u8], events: &mut Vec<TnefEvent>) {
        while !input.is_empty() {
            match &mut self.state {
                State::NotTnef => {
                    events.push(TnefEvent::Raw(input.to_vec()));
                    return;
                }
                State::Signature => {
                    if self.fill(&mut input, 6) {
                        if le_u32(&self.fixed, 0) == SIGNATURE {
                            self.state = State::AttrHeader;
                        } else {
                            events.push(TnefEvent::Raw(std::mem::take(&mut self.fixed)));
                            self.state = State::NotTnef;
                        }
                        self.fixed.clear();
                    }
                }
                State::AttrHeader => {
                    if self.fill(&mut input, 9) {
                        let level = self.fixed.first().copied().unwrap_or(0);
                        let id = le_u32(&self.fixed, 1);
                        let length = le_u32(&self.fixed, 5);
                        self.fixed.clear();
                        self.begin_attribute(level, id, length, events);
                    }
                }
                State::AttrBody { remaining, sum, mode, .. } => {
                    let take = (*remaining as usize).min(input.len());
                    let (chunk, rest) = input.split_at(take);
                    input = rest;
                    *sum = chunk.iter().fold(*sum, |acc, &b| acc.wrapping_add(u32::from(b)));
                    *remaining -= u32::try_from(take).unwrap_or(*remaining);
                    match mode {
                        Mode::Stream => events.push(TnefEvent::AttachmentData(chunk.to_vec())),
                        Mode::Buffer(buffer) => buffer.extend_from_slice(chunk),
                        Mode::Skip => {}
                    }
                    if *remaining == 0 {
                        self.end_attribute_body(events);
                    }
                }
                State::Checksum { .. } => {
                    if self.fill(&mut input, 2) {
                        let stored = u16::from_le_bytes([
                            self.fixed.first().copied().unwrap_or(0),
                            self.fixed.get(1).copied().unwrap_or(0),
                        ]);
                        self.fixed.clear();
                        let state = std::mem::replace(&mut self.state, State::AttrHeader);
                        if let State::Checksum { level, id, sum, buffered } = state {
                            if (sum & 0xFFFF) as u16 != stored {
                                events.push(warn(format!("öznitelik {id:#010x} sağlama toplamı uyuşmuyor")));
                            }
                            if let Some(data) = buffered {
                                self.process(level, id, &data, events);
                            }
                        }
                    }
                }
            }
        }
    }

    fn begin_attribute(&mut self, level: u8, id: u32, length: u32, events: &mut Vec<TnefEvent>) {
        let mode = if id == ATT_ATTACH_DATA && level == LVL_ATTACHMENT {
            if self.attachment == 0 {
                self.attachment = 1;
            }
            events.push(TnefEvent::AttachmentStart { index: self.attachment });
            self.data_open = true;
            Mode::Stream
        } else if matches!(
            id,
            ATT_BODY | ATT_ATTACH_TITLE | ATT_MAPI_PROPS | ATT_ATTACH_REND_DATA | ATT_ATTACHMENT | ATT_OEM_CODEPAGE
        ) {
            if length as usize <= self.limits.tnef_max_buffered_attribute {
                Mode::Buffer(Vec::with_capacity((length as usize).min(64 * 1024)))
            } else {
                events.push(warn(format!("öznitelik {id:#010x} çok büyük ({length} bayt), atlandı")));
                Mode::Skip
            }
        } else {
            Mode::Skip
        };
        self.state = State::AttrBody {
            level,
            id,
            remaining: length,
            sum: 0,
            mode,
        };
        if length == 0 {
            self.end_attribute_body(events);
        }
    }

    fn end_attribute_body(&mut self, events: &mut Vec<TnefEvent>) {
        let state = std::mem::replace(&mut self.state, State::AttrHeader);
        if let State::AttrBody { level, id, sum, mode, .. } = state {
            let buffered = match mode {
                Mode::Stream => {
                    events.push(TnefEvent::AttachmentEnd);
                    self.data_open = false;
                    None
                }
                Mode::Buffer(data) => Some(data),
                Mode::Skip => None,
            };
            self.state = State::Checksum { level, id, sum, buffered };
        }
    }

    pub(crate) fn finish(&mut self, events: &mut Vec<TnefEvent>) {
        match &self.state {
            State::Signature if !self.fixed.is_empty() => {
                events.push(TnefEvent::Raw(std::mem::take(&mut self.fixed)));
            }
            State::AttrHeader if self.fixed.is_empty() => {}
            State::NotTnef | State::Signature => {}
            _ => events.push(warn("veri eksik bitti")),
        }
        if self.data_open {
            events.push(TnefEvent::AttachmentEnd);
            self.data_open = false;
        }
        self.state = State::NotTnef;
    }

    fn text(&self, data: &[u8]) -> String {
        mapi::ansi(data, self.codepage)
    }

    fn current(&self) -> u32 {
        self.attachment.max(1)
    }

    fn process(&mut self, level: u8, id: u32, data: &[u8], events: &mut Vec<TnefEvent>) {
        match id {
            ATT_OEM_CODEPAGE => self.codepage = Some(le_u32(data, 0)).filter(|&cp| cp != 0),
            ATT_ATTACH_REND_DATA => self.attachment += 1,
            ATT_ATTACH_TITLE => {
                let meta = TnefAttachmentMeta {
                    title: Some(self.text(data)).filter(|t| !t.is_empty()),
                    ..TnefAttachmentMeta::default()
                };
                events.push(TnefEvent::AttachmentMeta {
                    index: self.current(),
                    meta,
                });
            }
            ATT_BODY => {
                let text = self.text(data);
                if !text.is_empty() {
                    events.push(TnefEvent::Body(TnefBody::Text(text)));
                }
            }
            ATT_ATTACHMENT if level == LVL_ATTACHMENT => self.attachment_props(data, events),
            ATT_MAPI_PROPS => self.message_props(data, events),
            _ => {}
        }
    }

    fn attachment_props(&mut self, data: &[u8], events: &mut Vec<TnefEvent>) {
        let (props, error) = mapi::parse(data, self.codepage);
        if let Some(error) = error {
            events.push(warn(format!("ek özellikleri okunamadı: {error}")));
        }
        let mut meta = TnefAttachmentMeta::default();
        let mut short_name = None;
        for prop in props {
            match (prop.id, prop.value) {
                (PR_ATTACH_LONG_FILENAME, MapiValue::Text(t)) if !t.is_empty() => meta.long_filename = Some(t),
                (PR_ATTACH_FILENAME, MapiValue::Text(t)) if !t.is_empty() => short_name = Some(t),
                (PR_ATTACH_MIME_TAG, MapiValue::Text(t)) if !t.is_empty() => meta.mime_type = Some(t.to_ascii_lowercase()),
                (PR_ATTACH_CONTENT_ID, MapiValue::Text(t)) => meta.content_id = crate::cid::normalize_content_id(&t),
                (PR_ATTACH_METHOD, MapiValue::Int(ATTACH_EMBEDDED_MSG)) => meta.embedded_message = true,
                _ => {}
            }
        }
        if meta.long_filename.is_none() {
            meta.long_filename = short_name;
        }
        if meta.embedded_message {
            events.push(warn("gömülü Outlook iletisi bu sürümde çıkarılmıyor"));
        }
        events.push(TnefEvent::AttachmentMeta {
            index: self.current(),
            meta,
        });
    }

    fn message_props(&mut self, data: &[u8], events: &mut Vec<TnefEvent>) {
        let (props, error) = mapi::parse(data, self.codepage);
        if let Some(error) = error {
            events.push(warn(format!("ileti özellikleri okunamadı: {error}")));
        }
        let cpid = props.iter().find_map(|p| match (p.id, &p.value) {
            (PR_INTERNET_CPID, MapiValue::Int(cp)) => u32::try_from(*cp).ok(),
            _ => None,
        });
        let mut html = None;
        let mut text = None;
        let mut rtf_compressed = None;
        for prop in props {
            match (prop.id, prop.value) {
                (PR_BODY_HTML, MapiValue::Binary(bytes)) => html = Some(mapi::ansi(&bytes, cpid.or(self.codepage))),
                (PR_BODY_HTML, MapiValue::Text(t)) => html = Some(t),
                (PR_BODY, MapiValue::Text(t)) => text = Some(t),
                (PR_RTF_COMPRESSED, MapiValue::Binary(bytes)) => rtf_compressed = Some(bytes),
                _ => {}
            }
        }
        if let Some(html) = html.filter(|h| !h.is_empty()) {
            events.push(TnefEvent::Body(TnefBody::Html(html)));
        }
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            events.push(TnefEvent::Body(TnefBody::Text(text)));
        }
        if let Some(compressed) = rtf_compressed {
            match rtf::decompress(&compressed, self.limits.max_rtf_bytes) {
                Ok(rtf) => events.push(TnefEvent::Body(TnefBody::Rtf(rtf))),
                Err(error) => events.push(warn(format!("RTF açılamadı: {error}"))),
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod build {
    //! Testler için TNEF üretici.

    /// Öznitelik.
    pub(crate) fn attribute(level: u8, id: u32, data: &[u8]) -> Vec<u8> {
        let mut out = vec![level];
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(data);
        let sum = data.iter().fold(0u32, |acc, &b| acc.wrapping_add(u32::from(b)));
        out.extend_from_slice(&((sum & 0xFFFF) as u16).to_le_bytes());
        out
    }

    /// İmza + anahtar + öznitelikler.
    pub(crate) fn tnef(attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut out = super::SIGNATURE.to_le_bytes().to_vec();
        out.extend_from_slice(&0x1234u16.to_le_bytes());
        for attribute in attributes {
            out.extend_from_slice(attribute);
        }
        out
    }

}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;
    use crate::tnef::mapi::build as mapi_build;

    fn sample() -> Vec<u8> {
        let props = mapi_build::props(&[
            (0x001F, PR_ATTACH_LONG_FILENAME, mapi_build::unicode("Bütçe 2027 taslağı.xlsx")),
            (0x001E, PR_ATTACH_MIME_TAG, b"application/vnd.ms-excel\0".to_vec()),
            (0x001E, PR_ATTACH_CONTENT_ID, b"<tablo@ornek>\0".to_vec()),
        ]);
        let message_props = mapi_build::props(&[(0x0102, PR_BODY_HTML, "<p>Merhaba Şule</p>".as_bytes().to_vec())]);
        let mut message_props_with_cpid = message_props;
        // PR_INTERNET_CPID = 65001 (UTF-8) ekle.
        let count = 2u32.to_le_bytes();
        message_props_with_cpid[..4].copy_from_slice(&count);
        message_props_with_cpid.extend_from_slice(&0x0003u16.to_le_bytes());
        message_props_with_cpid.extend_from_slice(&0x3FDEu16.to_le_bytes());
        message_props_with_cpid.extend_from_slice(&65001u32.to_le_bytes());
        tnef(&[
            attribute(1, ATT_OEM_CODEPAGE, &1254u32.to_le_bytes()),
            attribute(1, ATT_MAPI_PROPS, &message_props_with_cpid),
            attribute(2, ATT_ATTACH_REND_DATA, &[0; 14]),
            attribute(2, ATT_ATTACH_TITLE, b"BUTCE~1.XLS\0"),
            attribute(2, ATT_ATTACH_DATA, &[7u8; 50_000]),
            attribute(2, ATT_ATTACHMENT, &props),
            attribute(2, ATT_ATTACH_REND_DATA, &[0; 14]),
            attribute(2, ATT_ATTACH_TITLE, &[0xFE, 0x2E, 0x74, 0x78, 0x74, 0]),
            attribute(2, ATT_ATTACH_DATA, b"ikinci"),
        ])
    }

    fn run(input: &[u8], chunk: usize) -> Vec<TnefEvent> {
        let mut decoder = TnefDecoder::new(ParseLimits::default());
        let mut events = Vec::new();
        for piece in input.chunks(chunk) {
            decoder.feed(piece, &mut events);
        }
        decoder.finish(&mut events);
        events
    }

    #[test]
    fn extracts_attachments_meta_and_body_any_chunking() {
        let input = sample();
        for chunk in [1, 5, 9, 1000, 1 << 20] {
            let events = run(&input, chunk);
            let warnings: Vec<_> = events.iter().filter(|e| matches!(e, TnefEvent::Warning(_))).collect();
            assert!(warnings.is_empty(), "{warnings:?}");
            let data: usize = events
                .iter()
                .map(|e| if let TnefEvent::AttachmentData(d) = e { d.len() } else { 0 })
                .sum();
            assert_eq!(data, 50_000 + 6);
            assert_eq!(events.iter().filter(|e| matches!(e, TnefEvent::AttachmentStart { .. })).count(), 2);
            let mut first = TnefAttachmentMeta::default();
            let mut second = TnefAttachmentMeta::default();
            for event in &events {
                match event {
                    TnefEvent::AttachmentMeta { index: 1, meta } => first.merge_from(meta.clone()),
                    TnefEvent::AttachmentMeta { index: 2, meta } => second.merge_from(meta.clone()),
                    _ => {}
                }
            }
            assert_eq!(first.filename(), Some("Bütçe 2027 taslağı.xlsx"));
            assert_eq!(first.mime_type.as_deref(), Some("application/vnd.ms-excel"));
            assert_eq!(first.content_id.as_deref(), Some("tablo@ornek"));
            // 0xFE windows-1254'te "ş" (kod sayfası özniteliğinden).
            assert_eq!(second.filename(), Some("ş.txt"));
            assert!(events.contains(&TnefEvent::Body(TnefBody::Html("<p>Merhaba Şule</p>".into()))));
        }
    }

    #[test]
    fn checksum_mismatch_warns() {
        let mut input = tnef(&[attribute(2, ATT_ATTACH_DATA, b"abc")]);
        if let Some(last) = input.last_mut() {
            *last ^= 0xFF;
        }
        let events = run(&input, 4);
        assert!(events.iter().any(|e| matches!(e, TnefEvent::Warning(_))));
    }

    #[test]
    fn non_tnef_is_passed_through() {
        let events = run(b"PK\x03\x04 bu bir zip", 3);
        let raw: Vec<u8> = events
            .iter()
            .flat_map(|e| if let TnefEvent::Raw(d) = e { d.clone() } else { Vec::new() })
            .collect();
        assert_eq!(raw, b"PK\x03\x04 bu bir zip");
    }

    #[test]
    fn truncated_stream_closes_attachment_and_warns() {
        let input = tnef(&[attribute(2, ATT_ATTACH_DATA, &[1u8; 100])]);
        let events = run(input.get(..60).unwrap_or_default(), 7);
        assert!(events.contains(&TnefEvent::AttachmentEnd));
        assert!(events.iter().any(|e| matches!(e, TnefEvent::Warning(_))));
    }
}
