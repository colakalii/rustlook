//! Sunucudan gelen bir iletiyi yerel modele çevirir: ham MIME şifreli blob
//! olarak saklanır, sonra blob'dan akış olarak ayrıştırılır; gövdeler ve ekler
//! ayrı blob'lara yazılır. Hiçbir aşamada ileti bütünüyle bellekte durmaz.

use super::blob_sink::BlobSink;
use rustlook_core::DomainResult;
use rustlook_core::ids::MessageId;
use rustlook_core::model::{BlobHash, BlobRef, BodyState, MessageFlags, NewAttachment, NewMessage, RecipientKind};
use rustlook_core::ports::{BoxedAsyncRead, MailSyncStore};
use parser_engine::ParseLimits;
use parser_engine::mime::{ParsedMessage, PartSink, SinkPart, parse_message};
use std::sync::Arc;

/// İletinin sunucu tarafı üstverisi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteMeta {
    /// UID.
    pub uid: u32,
    /// Bayraklar.
    pub flags: MessageFlags,
    /// `MODSEQ`.
    pub modseq: Option<u64>,
    /// `INTERNALDATE` (epoch ms); yoksa `Date:` başlığı veya şimdi.
    pub received_at: Option<i64>,
    /// `RFC822.SIZE`.
    pub size: u64,
}

/// Ham iletiyi blob olarak saklar, ayrıştırır ve [`NewMessage`] üretir.
///
/// # Errors
/// Depolama veya G/Ç hatası. Bozuk MIME hata değildir: ayrıştırıcı uyarı üretip devam eder.
pub async fn ingest_full(
    store: &Arc<dyn MailSyncStore>,
    raw: BoxedAsyncRead,
    meta: RemoteMeta,
    limits: &ParseLimits,
    now_ms: i64,
) -> DomainResult<NewMessage> {
    let raw_blob = store.store_blob(raw).await?;
    parse_stored(store, &raw_blob, meta, limits, now_ms).await
}

/// Blob deposunda duran ham iletiyi akış olarak ayrıştırır ve [`NewMessage`]
/// üretir. İndirme (G/Ç) ile ayrıştırmayı (CPU) ayırmak isteyen motorlar
/// (POP3 boru hattı) önce blob'u yazar, ayrıştırmayı eşzamanlı yürütür.
///
/// # Errors
/// Depolama veya G/Ç hatası. Bozuk MIME hata değildir.
pub async fn parse_stored(
    store: &Arc<dyn MailSyncStore>,
    raw_blob: &BlobRef,
    meta: RemoteMeta,
    limits: &ParseLimits,
    now_ms: i64,
) -> DomainResult<NewMessage> {
    let reader = store.open_blob(raw_blob.hash).await?;
    let mut sink = BlobSink::new(Arc::clone(store));
    let parsed = parse_message(reader, &mut sink, limits).await?;
    for warning in &parsed.warnings {
        tracing::debug!(uid = meta.uid, ?warning, "MIME ayrıştırma uyarısı");
    }
    let mut message = to_new_message(parsed, meta, now_ms, |blob| Some(blob.hash));
    message.raw_blob = Some(raw_blob.hash);
    message.size_bytes = message.size_bytes.max(raw_blob.size_plain);
    message.body_state = BodyState::Full;
    Ok(message)
}

/// Yalnızca başlık bloğundan (büyük iletiler için tembel indirme) model üretir.
/// Gövde, kullanıcı iletiyi açtığında indirilir.
///
/// # Errors
/// G/Ç hatası.
pub async fn ingest_headers(
    header_block: BoxedAsyncRead,
    meta: RemoteMeta,
    limits: &ParseLimits,
    now_ms: i64,
) -> DomainResult<NewMessage> {
    let parsed = parse_message(header_block, &mut DiscardSink, limits).await?;
    let mut message = to_new_message(parsed, meta, now_ms, |()| None);
    message.body_state = BodyState::Headers;
    message.attachments.clear();
    Ok(message)
}

/// İçeriği atan sink (yalnızca başlık ayrıştırması).
struct DiscardSink;

#[async_trait::async_trait]
impl PartSink for DiscardSink {
    type Writer = tokio::io::Sink;
    type Stored = ();

    async fn create(&mut self, _part: &SinkPart) -> DomainResult<tokio::io::Sink> {
        Ok(tokio::io::sink())
    }

    async fn finish(&mut self, _writer: tokio::io::Sink) -> DomainResult<()> {
        Ok(())
    }
}

fn to_new_message<T>(
    parsed: ParsedMessage<T>,
    meta: RemoteMeta,
    now_ms: i64,
    hash_of: impl Fn(&T) -> Option<BlobHash>,
) -> NewMessage {
    let headers = parsed.headers;
    let mut recipients = Vec::new();
    for (kind, list) in [
        (RecipientKind::To, headers.to),
        (RecipientKind::Cc, headers.cc),
        (RecipientKind::Bcc, headers.bcc),
        (RecipientKind::ReplyTo, headers.reply_to),
    ] {
        recipients.extend(list.into_iter().map(|address| (kind, address)));
    }
    if let Some(sender) = headers.sender {
        recipients.push((RecipientKind::Sender, sender));
    }
    let attachments = parsed
        .attachments
        .into_iter()
        .map(|a| NewAttachment {
            mime_part_path: a.part_path,
            filename: a.filename,
            content_type: a.content_type,
            content_id: a.content_id,
            inline: a.inline,
            size_bytes: a.size,
            blob: hash_of(&a.stored),
        })
        .collect();
    NewMessage {
        id: MessageId::new(),
        remote_uid: Some(meta.uid),
        remote_id: None,
        modseq: meta.modseq,
        remote_conversation_id: None,
        message_id_header: headers.message_id,
        in_reply_to: headers.in_reply_to,
        list_unsubscribe: headers.list_unsubscribe,
        references: headers.references,
        subject: headers.subject,
        snippet: parsed.snippet,
        from: headers.from,
        recipients,
        sent_at: headers.date,
        received_at: meta.received_at.or(headers.date).unwrap_or(now_ms),
        size_bytes: meta.size.max(parsed.raw_size),
        flags: meta.flags,
        importance: headers.importance,
        body_state: BodyState::Full,
        raw_blob: None,
        body_text_blob: parsed.text_body.as_ref().and_then(|b| hash_of(&b.stored)),
        body_html_blob: parsed.html_body.as_ref().and_then(|b| hash_of(&b.stored)),
        attachments,
    }
}
