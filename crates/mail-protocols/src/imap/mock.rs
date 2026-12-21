//! Testler için bellek içi IMAP sunucusu: [`ImapSession`] semantiğini
//! (UIDVALIDITY, MODSEQ, VANISHED, MOVE/COPYUID, IDLE) taklit eder.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::session::{
    ChangeSet, FlagFetch, IdleOutcome, ImapCapabilities, ImapConnect, ImapSession, MessageSummary, QresyncParams,
    RemoteMailbox, Section, SelectedMailbox, StoreMode, flags_from_imap,
};
use rustlook_core::model::{FolderRole, MessageFlags};
use rustlook_core::{DomainError, DomainResult};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub(crate) struct MockMessage {
    pub(crate) flags: Vec<String>,
    pub(crate) modseq: u64,
    pub(crate) raw: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct MockMailbox {
    pub(crate) role: FolderRole,
    pub(crate) uid_validity: u32,
    pub(crate) uid_next: u32,
    pub(crate) messages: BTreeMap<u32, MockMessage>,
    pub(crate) expunged: Vec<(u32, u64)>,
}

impl MockMailbox {
    fn new(role: FolderRole) -> Self {
        Self {
            role,
            uid_validity: 1,
            uid_next: 1,
            messages: BTreeMap::new(),
            expunged: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct MockServer {
    pub(crate) caps: ImapCapabilities,
    pub(crate) mailboxes: BTreeMap<String, MockMailbox>,
    pub(crate) modseq: u64,
    pub(crate) log: Vec<String>,
    pub(crate) fail_logins: Option<DomainError>,
    pub(crate) connections: u32,
}

/// Paylaşılan sahte sunucu.
#[derive(Debug, Clone)]
pub(crate) struct Mock {
    pub(crate) server: Arc<Mutex<MockServer>>,
    pub(crate) changed: Arc<Notify>,
}

fn flag_strings(flags: MessageFlags) -> Vec<String> {
    let mut out = Vec::new();
    if flags.read {
        out.push("\\Seen".into());
    }
    if flags.flagged {
        out.push("\\Flagged".into());
    }
    out
}

fn ranges(uids: impl IntoIterator<Item = u32>) -> Vec<RangeInclusive<u32>> {
    uids.into_iter().map(|u| u..=u).collect()
}

impl Mock {
    pub(crate) fn new(caps: ImapCapabilities) -> Self {
        let mut mailboxes = BTreeMap::new();
        mailboxes.insert("INBOX".to_owned(), MockMailbox::new(FolderRole::Inbox));
        mailboxes.insert("Arşiv".to_owned(), MockMailbox::new(FolderRole::Archive));
        Self {
            server: Arc::new(Mutex::new(MockServer {
                caps,
                mailboxes,
                modseq: 100,
                log: Vec::new(),
                fail_logins: None,
                connections: 0,
            })),
            changed: Arc::new(Notify::new()),
        }
    }

    pub(crate) fn all_caps() -> ImapCapabilities {
        ImapCapabilities {
            condstore: true,
            qresync: true,
            idle: true,
            move_command: true,
            uidplus: true,
        }
    }

    pub(crate) fn deliver(&self, mailbox: &str, raw: &[u8], flags: MessageFlags) -> u32 {
        let uid = {
            let mut server = self.server.lock().unwrap();
            server.modseq += 1;
            let modseq = server.modseq;
            let mbox = server.mailboxes.get_mut(mailbox).unwrap();
            let uid = mbox.uid_next;
            mbox.uid_next += 1;
            mbox.messages.insert(
                uid,
                MockMessage {
                    flags: flag_strings(flags),
                    modseq,
                    raw: raw.to_vec(),
                },
            );
            uid
        };
        self.changed.notify_one();
        uid
    }

    pub(crate) fn set_flags(&self, mailbox: &str, uid: u32, flags: MessageFlags) {
        let mut server = self.server.lock().unwrap();
        server.modseq += 1;
        let modseq = server.modseq;
        let message = server.mailboxes.get_mut(mailbox).unwrap().messages.get_mut(&uid).unwrap();
        message.flags = flag_strings(flags);
        message.modseq = modseq;
    }

    pub(crate) fn expunge(&self, mailbox: &str, uid: u32) {
        let mut server = self.server.lock().unwrap();
        server.modseq += 1;
        let modseq = server.modseq;
        let mbox = server.mailboxes.get_mut(mailbox).unwrap();
        mbox.messages.remove(&uid);
        mbox.expunged.push((uid, modseq));
    }

    pub(crate) fn flags_of(&self, mailbox: &str, uid: u32) -> Option<MessageFlags> {
        let server = self.server.lock().unwrap();
        let message = server.mailboxes.get(mailbox)?.messages.get(&uid)?;
        Some(flags_from_imap(message.flags.iter().map(String::as_str)))
    }

    pub(crate) fn uids(&self, mailbox: &str) -> Vec<u32> {
        let server = self.server.lock().unwrap();
        server.mailboxes[mailbox].messages.keys().copied().collect()
    }

    pub(crate) fn session(&self) -> MockSession {
        MockSession {
            mock: self.clone(),
            selected: None,
        }
    }

    pub(crate) fn add_mailbox(&self, name: &str, role: FolderRole) {
        self.server.lock().unwrap().mailboxes.insert(name.to_owned(), MockMailbox::new(role));
    }

    pub(crate) fn raw_of(&self, mailbox: &str, uid: u32) -> Option<Vec<u8>> {
        let server = self.server.lock().unwrap();
        Some(server.mailboxes.get(mailbox)?.messages.get(&uid)?.raw.clone())
    }

    pub(crate) fn log_contains(&self, needle: &str) -> bool {
        self.server.lock().unwrap().log.iter().any(|l| l.contains(needle))
    }
}

#[async_trait::async_trait]
impl ImapConnect for Mock {
    async fn connect(&self) -> DomainResult<Box<dyn ImapSession>> {
        let mut server = self.server.lock().unwrap();
        server.connections += 1;
        if let Some(error) = server.fail_logins.clone() {
            return Err(error);
        }
        drop(server);
        Ok(Box::new(self.session()))
    }
}

pub(crate) struct MockSession {
    mock: Mock,
    selected: Option<String>,
}

impl MockSession {
    fn with_selected<T>(&self, f: impl FnOnce(&mut MockServer, &str) -> DomainResult<T>) -> DomainResult<T> {
        let name = self
            .selected
            .clone()
            .ok_or_else(|| DomainError::Validation("kutu seçilmedi".into()))?;
        let mut server = self.mock.server.lock().unwrap();
        // Kutu seçildikten sonra sunucudan silinmiş olabilir (gerçek sunucu NO döner).
        if !server.mailboxes.contains_key(&name) {
            return Err(DomainError::Validation(format!("kutu yok: {name}")));
        }
        f(&mut server, &name)
    }

    fn log(&self, line: String) {
        self.mock.server.lock().unwrap().log.push(line);
    }
}

#[async_trait::async_trait]
impl ImapSession for MockSession {
    fn capabilities(&self) -> ImapCapabilities {
        self.mock.server.lock().unwrap().caps
    }

    async fn list_mailboxes(&mut self) -> DomainResult<Vec<RemoteMailbox>> {
        let server = self.mock.server.lock().unwrap();
        Ok(server
            .mailboxes
            .iter()
            .map(|(name, mbox)| RemoteMailbox {
                name: name.clone(),
                display_name: name.clone(),
                delimiter: Some("/".into()),
                role: mbox.role,
                selectable: true,
            })
            .collect())
    }

    async fn select(&mut self, mailbox: &str, qresync: Option<QresyncParams>) -> DomainResult<SelectedMailbox> {
        self.log(format!("SELECT {mailbox} qresync={}", qresync.is_some()));
        let server = self.mock.server.lock().unwrap();
        let mbox = server
            .mailboxes
            .get(mailbox)
            .ok_or_else(|| DomainError::Validation(format!("kutu yok: {mailbox}")))?;
        let mut selected = SelectedMailbox {
            uid_validity: Some(mbox.uid_validity),
            uid_next: Some(mbox.uid_next),
            highest_modseq: server.caps.condstore.then_some(server.modseq),
            exists: u32::try_from(mbox.messages.len()).unwrap(),
            ..SelectedMailbox::default()
        };
        if let Some(params) = qresync
            && server.caps.qresync
            && params.uid_validity == mbox.uid_validity
        {
            selected.changed = mbox
                .messages
                .iter()
                .filter(|(_, m)| m.modseq > params.modseq)
                .map(|(uid, m)| FlagFetch {
                    uid: *uid,
                    flags: flags_from_imap(m.flags.iter().map(String::as_str)),
                    modseq: Some(m.modseq),
                })
                .collect();
            selected.vanished = ranges(mbox.expunged.iter().filter(|(_, m)| *m > params.modseq).map(|(u, _)| *u));
        }
        drop(server);
        self.selected = Some(mailbox.to_owned());
        Ok(selected)
    }

    async fn uid_search_all(&mut self) -> DomainResult<Vec<u32>> {
        self.log("UID SEARCH ALL".into());
        self.with_selected(|server, name| Ok(server.mailboxes[name].messages.keys().copied().collect()))
    }

    async fn uid_search_from(&mut self, since: u32) -> DomainResult<Vec<u32>> {
        self.with_selected(|server, name| Ok(server.mailboxes[name].messages.range(since..).map(|(u, _)| *u).collect()))
    }

    async fn fetch_changes(&mut self, modseq: u64) -> DomainResult<ChangeSet> {
        self.log(format!("CHANGEDSINCE {modseq}"));
        self.with_selected(|server, name| {
            let mbox = &server.mailboxes[name];
            Ok(ChangeSet {
                changed: mbox
                    .messages
                    .iter()
                    .filter(|(_, m)| m.modseq > modseq)
                    .map(|(uid, m)| FlagFetch {
                        uid: *uid,
                        flags: flags_from_imap(m.flags.iter().map(String::as_str)),
                        modseq: Some(m.modseq),
                    })
                    .collect(),
                vanished: if server.caps.qresync {
                    ranges(mbox.expunged.iter().filter(|(_, m)| *m > modseq).map(|(u, _)| *u))
                } else {
                    Vec::new()
                },
            })
        })
    }

    async fn fetch_flags(&mut self, uids: &[u32]) -> DomainResult<Vec<FlagFetch>> {
        self.log("FETCH FLAGS".into());
        self.with_selected(|server, name| {
            Ok(uids
                .iter()
                .filter_map(|uid| {
                    server.mailboxes[name].messages.get(uid).map(|m| FlagFetch {
                        uid: *uid,
                        flags: flags_from_imap(m.flags.iter().map(String::as_str)),
                        modseq: None,
                    })
                })
                .collect())
        })
    }

    async fn fetch_summaries(&mut self, uids: &[u32]) -> DomainResult<Vec<MessageSummary>> {
        self.with_selected(|server, name| {
            Ok(uids
                .iter()
                .filter_map(|uid| {
                    server.mailboxes[name].messages.get(uid).map(|m| MessageSummary {
                        uid: *uid,
                        size: m.raw.len() as u64,
                        flags: flags_from_imap(m.flags.iter().map(String::as_str)),
                        modseq: Some(m.modseq),
                        internal_date: Some(1_765_000_000_000),
                    })
                })
                .collect())
        })
    }

    async fn fetch_chunk(&mut self, uid: u32, section: Section, offset: u64, len: u32) -> DomainResult<Vec<u8>> {
        self.log(format!("CHUNK {uid} {section:?} {offset}"));
        self.with_selected(|server, name| {
            let raw = &server.mailboxes[name]
                .messages
                .get(&uid)
                .ok_or_else(|| DomainError::Validation("ileti yok".into()))?
                .raw;
            let source: &[u8] = match section {
                Section::Full => raw,
                Section::Header => {
                    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |p| p + 4);
                    &raw[..end]
                }
            };
            let start = usize::try_from(offset).unwrap().min(source.len());
            let end = (start + usize::try_from(len).unwrap()).min(source.len());
            Ok(source[start..end].to_vec())
        })
    }

    async fn store_flags(&mut self, uids: &[u32], mode: StoreMode, flags: &[&str]) -> DomainResult<()> {
        if flags.is_empty() {
            return Ok(());
        }
        self.log(format!("STORE {uids:?} {mode:?} {flags:?}"));
        self.with_selected(|server, name| {
            server.modseq += 1;
            let modseq = server.modseq;
            for uid in uids {
                if let Some(message) = server.mailboxes.get_mut(name).unwrap().messages.get_mut(uid) {
                    for flag in flags {
                        message.flags.retain(|f| !f.eq_ignore_ascii_case(flag));
                        if mode == StoreMode::Add {
                            message.flags.push((*flag).to_owned());
                        }
                    }
                    message.modseq = modseq;
                }
            }
            Ok(())
        })
    }

    async fn move_message(&mut self, uid: u32, target: &str) -> DomainResult<Option<u32>> {
        self.log(format!("MOVE {uid} {target}"));
        self.with_selected(|server, name| {
            if !server.mailboxes.contains_key(target) {
                return Err(DomainError::Validation("[TRYCREATE] hedef yok".into()));
            }
            server.modseq += 1;
            let modseq = server.modseq;
            let source = server.mailboxes.get_mut(name).unwrap();
            let mut message = source
                .messages
                .remove(&uid)
                .ok_or_else(|| DomainError::Validation("ileti yok".into()))?;
            source.expunged.push((uid, modseq));
            let target = server
                .mailboxes
                .get_mut(target)
                .ok_or_else(|| DomainError::Validation("[TRYCREATE] hedef yok".into()))?;
            let new_uid = target.uid_next;
            target.uid_next += 1;
            message.modseq = modseq;
            target.messages.insert(new_uid, message);
            Ok(Some(new_uid))
        })
    }

    async fn append(
        &mut self,
        mailbox: &str,
        flags: &[&str],
        size: u64,
        mut message: rustlook_core::ports::BoxedAsyncRead,
    ) -> DomainResult<Option<u32>> {
        use tokio::io::AsyncReadExt;
        self.log(format!("APPEND {mailbox} ({}) {{{size}}}", flags.join(" ")));
        let mut raw = Vec::new();
        message.read_to_end(&mut raw).await.unwrap();
        if raw.len() as u64 != size {
            return Err(DomainError::Integrity("literal boyutu uyuşmuyor".into()));
        }
        let uid = {
            let mut server = self.mock.server.lock().unwrap();
            server.modseq += 1;
            let modseq = server.modseq;
            let uidplus = server.caps.uidplus;
            let target = server
                .mailboxes
                .get_mut(mailbox)
                .ok_or_else(|| DomainError::Validation("[TRYCREATE] hedef yok".into()))?;
            let uid = target.uid_next;
            target.uid_next += 1;
            target.messages.insert(
                uid,
                MockMessage {
                    flags: flags.iter().map(|f| (*f).to_owned()).collect(),
                    modseq,
                    raw,
                },
            );
            uidplus.then_some(uid)
        };
        self.mock.changed.notify_one();
        Ok(uid)
    }

    async fn idle(&mut self, timeout: Duration, wake: &Notify, cancel: &CancellationToken) -> DomainResult<IdleOutcome> {
        self.log("IDLE".into());
        tokio::select! {
            () = cancel.cancelled() => Err(DomainError::Cancelled),
            () = wake.notified() => Ok(IdleOutcome::Woken),
            () = self.mock.changed.notified() => Ok(IdleOutcome::Changed),
            () = tokio::time::sleep(timeout) => Ok(IdleOutcome::Timeout),
        }
    }

    async fn create_mailbox(&mut self, name: &str) -> DomainResult<()> {
        let mut server = self.mock.server.lock().unwrap();
        if server.mailboxes.contains_key(name) {
            return Err(DomainError::Validation(format!("IMAP CREATE: {name} zaten var")));
        }
        server.mailboxes.insert(name.to_owned(), MockMailbox::new(FolderRole::Custom));
        Ok(())
    }

    async fn rename_mailbox(&mut self, from: &str, to: &str) -> DomainResult<()> {
        let mut server = self.mock.server.lock().unwrap();
        let mbox = server.mailboxes.remove(from).ok_or_else(|| DomainError::Validation(format!("IMAP RENAME: {from} yok")))?;
        server.mailboxes.insert(to.to_owned(), mbox);
        Ok(())
    }

    async fn delete_mailbox(&mut self, name: &str) -> DomainResult<()> {
        let mut server = self.mock.server.lock().unwrap();
        server.mailboxes.remove(name).map(|_| ()).ok_or_else(|| DomainError::Validation(format!("IMAP DELETE: {name} yok")))
    }

    async fn logout(&mut self) -> DomainResult<()> {
        Ok(())
    }
}
