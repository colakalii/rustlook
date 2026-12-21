//! [`ImapSession`] portunun `async-imap` üzerindeki uygulaması.
//!
//! CONDSTORE/QRESYNC yanıtlarını (`VANISHED`, `HIGHESTMODSEQ`, `COPYUID`)
//! async-imap'in üst düzey API'si taşımadığından komutlar ham olarak
//! gönderilir ve yanıtlar `imap-proto` ayrıştırıcısının çıktısından okunur.
//! İleti gövdeleri parça parça (`BODY.PEEK[]<offset.len>`) indirilir: bellekte
//! en fazla bir parça bulunur.

use super::session::{
    ChangeSet, FlagFetch, IdleOutcome, ImapCapabilities, ImapSession, MessageSummary, QresyncParams, RemoteMailbox,
    Section, SelectedMailbox, StoreMode, flags_from_imap,
};
use super::{uidset, utf7};
use crate::net::BoxedIo;
use async_imap::extensions::idle::IdleResponse;
use async_imap::imap_proto::rfc4315::UidSetMember;
use async_imap::imap_proto::{AttributeValue, MailboxDatum, NameAttribute, Response, ResponseCode, Status};
use rustlook_core::model::FolderRole;
use rustlook_core::{DomainError, DomainResult};
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Tek komutta gönderilecek en fazla UID (komut satırı uzunluğu sınırı).
const UID_BATCH: usize = 500;

/// async-imap oturumu.
pub type RawSession = async_imap::Session<BoxedIo>;

/// async-imap tabanlı oturum.
pub struct AsyncImapSession {
    session: Option<RawSession>,
    caps: ImapCapabilities,
    io_timeout: Duration,
}

impl std::fmt::Debug for AsyncImapSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsyncImapSession")
            .field("connected", &self.session.is_some())
            .field("caps", &self.caps)
            .finish()
    }
}

/// async-imap hatasını domain hatasına çevirir.
pub(crate) fn imap_err(context: &'static str) -> impl FnOnce(async_imap::error::Error) -> DomainError {
    move |error| match error {
        async_imap::error::Error::Io(e) => DomainError::Network(format!("IMAP {context}: {e}")),
        async_imap::error::Error::ConnectionLost => DomainError::Network(format!("IMAP {context}: bağlantı koptu")),
        async_imap::error::Error::No(text) | async_imap::error::Error::Bad(text) => {
            DomainError::Validation(format!("IMAP {context} reddedildi: {text}"))
        }
        async_imap::error::Error::Parse(e) => DomainError::Integrity(format!("IMAP {context} yanıtı: {e}")),
        async_imap::error::Error::Validate(e) => DomainError::Validation(format!("IMAP {context}: {e}")),
        other => DomainError::Network(format!("IMAP {context}: {other}")),
    }
}

/// IMAP tırnaklı dizgisi. CR/LF/NUL içeren adlar reddedilir.
pub(crate) fn quote(value: &str) -> DomainResult<String> {
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(DomainError::Validation("IMAP argümanı denetim karakteri içeremez".into()));
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    Ok(out)
}

fn status_err(context: &str, status: &Status, text: Option<&str>) -> DomainError {
    let text = text.unwrap_or_default();
    match status {
        Status::Bye => DomainError::Network(format!("IMAP {context}: sunucu bağlantıyı kapattı: {text}")),
        _ => DomainError::Validation(format!("IMAP {context} reddedildi ({status:?}): {text}")),
    }
}

fn parse_internal_date(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_str(text.trim(), "%d-%b-%Y %H:%M:%S %z")
        .ok()
        .map(|d| d.timestamp_millis())
}

/// FETCH özniteliklerinden ortak alanlar.
#[derive(Default)]
struct FetchFields {
    uid: Option<u32>,
    flags: Option<Vec<String>>,
    modseq: Option<u64>,
    size: Option<u64>,
    internal_date: Option<i64>,
}

impl FetchFields {
    fn read(attrs: &[AttributeValue<'_>]) -> Self {
        let mut fields = Self::default();
        for attr in attrs {
            match attr {
                AttributeValue::Uid(uid) => fields.uid = Some(*uid),
                AttributeValue::Flags(flags) => fields.flags = Some(flags.iter().map(|f| f.to_string()).collect()),
                AttributeValue::ModSeq(m) => fields.modseq = Some(*m),
                AttributeValue::Rfc822Size(s) => fields.size = Some(u64::from(*s)),
                AttributeValue::InternalDate(d) => fields.internal_date = parse_internal_date(d),
                _ => {}
            }
        }
        fields
    }

    fn flag_fetch(&self) -> Option<FlagFetch> {
        Some(FlagFetch {
            uid: self.uid?,
            flags: flags_from_imap(self.flags.as_ref()?.iter().map(String::as_str)),
            modseq: self.modseq,
        })
    }
}

fn role_of(attributes: &[NameAttribute<'_>], name: &str) -> FolderRole {
    for attribute in attributes {
        let role = match attribute {
            NameAttribute::All => FolderRole::All,
            NameAttribute::Archive => FolderRole::Archive,
            NameAttribute::Drafts => FolderRole::Drafts,
            NameAttribute::Junk => FolderRole::Junk,
            NameAttribute::Sent => FolderRole::Sent,
            NameAttribute::Trash => FolderRole::Trash,
            _ => continue,
        };
        return role;
    }
    if name.eq_ignore_ascii_case("INBOX") {
        FolderRole::Inbox
    } else {
        FolderRole::Custom
    }
}

impl AsyncImapSession {
    /// Oturum açılmış async-imap oturumunu sarar.
    #[must_use]
    pub const fn new(session: RawSession, caps: ImapCapabilities, io_timeout: Duration) -> Self {
        Self {
            session: Some(session),
            caps,
            io_timeout,
        }
    }

    fn raw(&mut self) -> DomainResult<&mut RawSession> {
        self.session
            .as_mut()
            .ok_or_else(|| DomainError::Network("IMAP oturumu kapalı; yeniden bağlanılmalı".into()))
    }

    /// Ham komut çalıştırır; etiketli yanıt dahil her yanıt `on_response`'a
    /// verilir. Ağ hatasında oturum bırakılır (sonraki çağrı yeniden bağlanmayı ister).
    async fn run<F>(&mut self, context: &'static str, command: &str, mut on_response: F) -> DomainResult<()>
    where
        F: FnMut(&Response<'_>) -> DomainResult<()> + Send,
    {
        let timeout = self.io_timeout;
        let result = async {
            let session = self.raw()?;
            let id = session.run_command(command).await.map_err(imap_err(context))?;
            loop {
                let response = tokio::time::timeout(timeout, session.read_response())
                    .await
                    .map_err(|_| DomainError::Network(format!("IMAP {context}: yanıt zaman aşımı")))?
                    .map_err(|e| DomainError::Network(format!("IMAP {context}: {e}")))?
                    .ok_or_else(|| DomainError::Network(format!("IMAP {context}: bağlantı kapandı")))?;
                let parsed = response.parsed();
                match parsed {
                    Response::Done { tag, status, outcome } if *tag == id => {
                        on_response(parsed)?;
                        return match status {
                            Status::Ok => Ok(()),
                            other => Err(status_err(context, other, outcome.information.as_deref())),
                        };
                    }
                    Response::Data {
                        status: Status::Bye,
                        outcome,
                    } => return Err(status_err(context, &Status::Bye, outcome.information.as_deref())),
                    _ => on_response(parsed)?,
                }
            }
        }
        .await;
        if matches!(result, Err(DomainError::Network(_))) {
            self.session = None;
        }
        result
    }

    async fn fetch_flag_set(&mut self, command: String) -> DomainResult<ChangeSet> {
        let mut changes = ChangeSet::default();
        self.run("FETCH", &command, |response| {
            match response {
                Response::Fetch(_, attrs) => {
                    if let Some(fetch) = FetchFields::read(attrs).flag_fetch() {
                        changes.changed.push(fetch);
                    }
                }
                Response::Vanished { uids, .. } => changes.vanished.extend(uids.iter().cloned()),
                _ => {}
            }
            Ok(())
        })
        .await?;
        Ok(changes)
    }

    async fn search(&mut self, command: &str) -> DomainResult<Vec<u32>> {
        let mut found = Vec::new();
        self.run("SEARCH", command, |response| {
            if let Response::MailboxData(MailboxDatum::Search(uids)) = response {
                found.extend_from_slice(uids);
            }
            Ok(())
        })
        .await?;
        found.sort_unstable();
        found.dedup();
        Ok(found)
    }

    async fn copy_uid_command(&mut self, context: &'static str, command: &str) -> DomainResult<Option<u32>> {
        let mut new_uid = None;
        self.run(context, command, |response| {
            let outcome = match response {
                Response::Data { outcome, .. } | Response::Done { outcome, .. } => outcome,
                _ => return Ok(()),
            };
            if let Some(ResponseCode::CopyUid(_, _, destination)) = &outcome.code {
                new_uid = destination.first().map(|member| match member {
                    UidSetMember::Uid(uid) => *uid,
                    UidSetMember::UidRange(range) => *range.start(),
                });
            }
            Ok(())
        })
        .await?;
        Ok(new_uid)
    }
}

#[async_trait::async_trait]
impl ImapSession for AsyncImapSession {
    fn capabilities(&self) -> ImapCapabilities {
        self.caps
    }

    async fn list_mailboxes(&mut self) -> DomainResult<Vec<RemoteMailbox>> {
        let mut boxes = Vec::new();
        let mut decode_error = None;
        self.run("LIST", "LIST \"\" \"*\"", |response| {
            if let Response::MailboxData(MailboxDatum::List(list)) = response {
                let name = list.name.to_string();
                let delimiter = list.delimiter.as_ref().map(|d| d.to_string());
                let display_full = match utf7::decode(&name) {
                    Ok(decoded) => decoded,
                    Err(e) => {
                        decode_error.get_or_insert(e);
                        name.clone()
                    }
                };
                let display_name = delimiter
                    .as_deref()
                    .and_then(|d| display_full.rsplit(d).next())
                    .unwrap_or(&display_full)
                    .to_owned();
                let selectable = !list.name_attributes.iter().any(|f| matches!(f, NameAttribute::NoSelect))
                    && !list.name_attributes.iter().any(|f| matches!(f, NameAttribute::Extension(x) if x.eq_ignore_ascii_case("\\NonExistent")));
                boxes.push(RemoteMailbox {
                    role: role_of(&list.name_attributes, &name),
                    name,
                    display_name,
                    delimiter,
                    selectable,
                });
            }
            Ok(())
        })
        .await?;
        if let Some(error) = decode_error {
            tracing::warn!(%error, "posta kutusu adı çözülemedi; kodlu ad gösterilecek");
        }
        Ok(boxes)
    }

    async fn select(&mut self, mailbox: &str, qresync: Option<QresyncParams>) -> DomainResult<SelectedMailbox> {
        let name = quote(mailbox)?;
        let command = match (&qresync, self.caps) {
            (Some(p), caps) if caps.qresync => format!("SELECT {name} (QRESYNC ({} {}))", p.uid_validity, p.modseq),
            (_, caps) if caps.condstore => format!("SELECT {name} (CONDSTORE)"),
            _ => format!("SELECT {name}"),
        };
        let mut selected = SelectedMailbox::default();
        self.run("SELECT", &command, |response| {
            match response {
                Response::MailboxData(MailboxDatum::Exists(n)) => selected.exists = *n,
                Response::Data { outcome, .. } | Response::Done { outcome, .. } => match &outcome.code {
                    Some(ResponseCode::UidValidity(v)) => selected.uid_validity = Some(*v),
                    Some(ResponseCode::UidNext(n)) => selected.uid_next = Some(*n),
                    Some(ResponseCode::HighestModSeq(m)) => selected.highest_modseq = Some(*m),
                    _ => {}
                },
                Response::Vanished { uids, .. } => selected.vanished.extend(uids.iter().cloned()),
                Response::Fetch(_, attrs) => {
                    if let Some(fetch) = FetchFields::read(attrs).flag_fetch() {
                        selected.changed.push(fetch);
                    }
                }
                _ => {}
            }
            Ok(())
        })
        .await?;
        Ok(selected)
    }

    async fn uid_search_all(&mut self) -> DomainResult<Vec<u32>> {
        self.search("UID SEARCH ALL").await
    }

    async fn uid_search_from(&mut self, since: u32) -> DomainResult<Vec<u32>> {
        let since = since.max(1);
        let mut uids = self.search(&format!("UID SEARCH UID {since}:*")).await?;
        // "N:*" son iletiyi her zaman içerir; N'den küçükleri at.
        uids.retain(|&uid| uid >= since);
        Ok(uids)
    }

    async fn fetch_changes(&mut self, modseq: u64) -> DomainResult<ChangeSet> {
        let modifier = if self.caps.qresync {
            format!("(CHANGEDSINCE {modseq} VANISHED)")
        } else {
            format!("(CHANGEDSINCE {modseq})")
        };
        self.fetch_flag_set(format!("UID FETCH 1:* (UID FLAGS) {modifier}")).await
    }

    async fn fetch_flags(&mut self, uids: &[u32]) -> DomainResult<Vec<FlagFetch>> {
        let mut out = Vec::with_capacity(uids.len());
        for batch in uidset::batches(uids, UID_BATCH) {
            let set = uidset::compress(batch);
            let changes = self.fetch_flag_set(format!("UID FETCH {set} (UID FLAGS)")).await?;
            out.extend(changes.changed);
        }
        Ok(out)
    }

    async fn fetch_summaries(&mut self, uids: &[u32]) -> DomainResult<Vec<MessageSummary>> {
        let items = if self.caps.condstore {
            "(UID RFC822.SIZE FLAGS INTERNALDATE MODSEQ)"
        } else {
            "(UID RFC822.SIZE FLAGS INTERNALDATE)"
        };
        let mut out = Vec::with_capacity(uids.len());
        for batch in uidset::batches(uids, UID_BATCH) {
            let set = uidset::compress(batch);
            self.run("FETCH", &format!("UID FETCH {set} {items}"), |response| {
                if let Response::Fetch(_, attrs) = response {
                    let fields = FetchFields::read(attrs);
                    if let Some(uid) = fields.uid {
                        out.push(MessageSummary {
                            uid,
                            size: fields.size.unwrap_or(0),
                            flags: flags_from_imap(fields.flags.iter().flatten().map(String::as_str)),
                            modseq: fields.modseq,
                            internal_date: fields.internal_date,
                        });
                    }
                }
                Ok(())
            })
            .await?;
        }
        Ok(out)
    }

    async fn fetch_chunk(&mut self, uid: u32, section: Section, offset: u64, len: u32) -> DomainResult<Vec<u8>> {
        let part = match section {
            Section::Full => "",
            Section::Header => "HEADER",
        };
        let command = format!("UID FETCH {uid} (UID BODY.PEEK[{part}]<{offset}.{len}>)");
        let mut data = Vec::new();
        self.run("FETCH", &command, |response| {
            if let Response::Fetch(_, attrs) = response {
                let fields = FetchFields::read(attrs);
                if fields.uid.is_some_and(|u| u != uid) {
                    return Ok(());
                }
                for attr in attrs {
                    if let AttributeValue::BodySection { data: Some(bytes), .. } = attr {
                        data.extend_from_slice(bytes);
                    }
                }
            }
            Ok(())
        })
        .await?;
        if data.len() > usize::try_from(len).unwrap_or(usize::MAX) {
            return Err(DomainError::Integrity("IMAP sunucusu istenenden uzun parça gönderdi".into()));
        }
        Ok(data)
    }

    async fn store_flags(&mut self, uids: &[u32], mode: StoreMode, flags: &[&str]) -> DomainResult<()> {
        if uids.is_empty() || flags.is_empty() {
            return Ok(());
        }
        let sign = match mode {
            StoreMode::Add => '+',
            StoreMode::Remove => '-',
        };
        let flag_list = flags.join(" ");
        for batch in uidset::batches(uids, UID_BATCH) {
            let set = uidset::compress(batch);
            self.run("STORE", &format!("UID STORE {set} {sign}FLAGS.SILENT ({flag_list})"), |_| Ok(()))
                .await?;
        }
        Ok(())
    }

    async fn move_message(&mut self, uid: u32, target: &str) -> DomainResult<Option<u32>> {
        let target = quote(target)?;
        if self.caps.move_command {
            return self.copy_uid_command("MOVE", &format!("UID MOVE {uid} {target}")).await;
        }
        let new_uid = self.copy_uid_command("COPY", &format!("UID COPY {uid} {target}")).await?;
        self.run("STORE", &format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)"), |_| Ok(()))
            .await?;
        if self.caps.uidplus {
            self.run("EXPUNGE", &format!("UID EXPUNGE {uid}"), |_| Ok(())).await?;
        }
        Ok(new_uid)
    }

    async fn append(
        &mut self,
        mailbox: &str,
        flags: &[&str],
        size: u64,
        message: rustlook_core::ports::BoxedAsyncRead,
    ) -> DomainResult<Option<u32>> {
        let name = quote(mailbox)?;
        if flags.iter().any(|f| f.bytes().any(|b| !(b == b'\\' || b == b'$' || b.is_ascii_alphanumeric()))) {
            return Err(DomainError::Validation("APPEND: geçersiz bayrak".into()));
        }
        let command = format!("APPEND {name} ({}) {{{size}}}", flags.join(" "));
        let timeout = self.io_timeout;
        let outcome = super::append::append_streaming(self.raw()?, &command, size, message, timeout).await;
        if outcome.poisoned {
            self.session = None;
        }
        outcome.result
    }

    async fn idle(&mut self, timeout: Duration, wake: &Notify, cancel: &CancellationToken) -> DomainResult<IdleOutcome> {
        let session = self
            .session
            .take()
            .ok_or_else(|| DomainError::Network("IMAP oturumu kapalı; yeniden bağlanılmalı".into()))?;
        let mut handle = session.idle();
        handle.init().await.map_err(imap_err("IDLE"))?;
        let mut cancelled = false;
        let response = {
            let (wait, stop) = handle.wait_with_timeout(timeout);
            tokio::pin!(wait);
            let mut stop = Some(stop);
            loop {
                tokio::select! {
                    result = &mut wait => break result,
                    () = wake.notified(), if stop.is_some() => drop(stop.take()),
                    () = cancel.cancelled(), if stop.is_some() => {
                        cancelled = true;
                        drop(stop.take());
                    }
                }
            }
        };
        let response = response.map_err(imap_err("IDLE"))?;
        let session = tokio::time::timeout(self.io_timeout, handle.done())
            .await
            .map_err(|_| DomainError::Network("IMAP IDLE bitirme zaman aşımı".into()))?
            .map_err(imap_err("IDLE DONE"))?;
        self.session = Some(session);
        if cancelled {
            return Err(DomainError::Cancelled);
        }
        Ok(match response {
            IdleResponse::NewData(_) => IdleOutcome::Changed,
            IdleResponse::Timeout => IdleOutcome::Timeout,
            IdleResponse::ManualInterrupt => IdleOutcome::Woken,
        })
    }

    async fn create_mailbox(&mut self, name: &str) -> DomainResult<()> {
        let name = quote(name)?;
        self.run("CREATE", &format!("CREATE {name}"), |_| Ok(())).await?;
        // Oluşturulan kutu listede görünsün (abonelik yoksa bazı istemciler gizler).
        self.run("SUBSCRIBE", &format!("SUBSCRIBE {name}"), |_| Ok(())).await.or(Ok(()))
    }

    async fn rename_mailbox(&mut self, from: &str, to: &str) -> DomainResult<()> {
        let (from, to) = (quote(from)?, quote(to)?);
        self.run("RENAME", &format!("RENAME {from} {to}"), |_| Ok(())).await
    }

    async fn delete_mailbox(&mut self, name: &str) -> DomainResult<()> {
        let name = quote(name)?;
        self.run("DELETE", &format!("DELETE {name}"), |_| Ok(())).await
    }

    async fn logout(&mut self) -> DomainResult<()> {
        if let Some(mut session) = self.session.take() {
            tokio::time::timeout(self.io_timeout, session.logout())
                .await
                .map_err(|_| DomainError::Network("IMAP LOGOUT zaman aşımı".into()))?
                .map_err(imap_err("LOGOUT"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_escapes_and_rejects_newlines() -> DomainResult<()> {
        assert_eq!(quote("INBOX")?, "\"INBOX\"");
        assert_eq!(quote("a\"b\\c")?, "\"a\\\"b\\\\c\"");
        assert!(quote("a\r\nb").is_err());
        Ok(())
    }

    #[test]
    fn internal_date_parses() {
        assert_eq!(parse_internal_date("17-Jul-1996 02:44:25 -0700"), Some(837_596_665_000));
        assert_eq!(parse_internal_date(" 7-Jul-1996 02:44:25 +0000"), Some(836_707_465_000));
        assert_eq!(parse_internal_date("garbage"), None);
    }
}
