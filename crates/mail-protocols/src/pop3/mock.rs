//! Bellek içi sahte POP3 sunucusu (yalnızca testler).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::session::{Pop3Capabilities, Pop3Connect, Pop3Listing, Pop3Session, Retrieved};
use rustlook_core::ports::MailSyncStore;
use rustlook_core::{DomainError, DomainResult};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
pub(crate) struct Pop3Server {
    pub(crate) messages: Vec<(String, Vec<u8>)>,
    pub(crate) caps: Pop3Capabilities,
    pub(crate) log: Vec<String>,
    /// Bu UIDL'in `RETR`'i `-ERR` döner.
    pub(crate) reject_retr: Option<String>,
    /// Bu UIDL'in `RETR`'i sırasında bağlantı kopar.
    pub(crate) drop_on_retr: Option<String>,
    pub(crate) fail_logins: Option<DomainError>,
    /// Gmail kipi: her oturumda en eski bu kadar "indirilmemiş" ileti listelenir;
    /// `RETR` edilenler `QUIT` ile "indirildi" sayılır ve bir daha listelenmez.
    pub(crate) gmail_batch: Option<usize>,
    pub(crate) popped: BTreeSet<String>,
    /// Gmail gecikmesi: `QUIT` ile "indirildi" sayılanlar ancak bu kadar
    /// bağlantı sonra listeden düşer (gerçek Gmail'de birkaç saniye).
    pub(crate) gmail_lag: usize,
    pub(crate) pending_pops: Vec<(usize, BTreeSet<String>)>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct MockPop3 {
    pub(crate) server: Arc<Mutex<Pop3Server>>,
}

impl MockPop3 {
    pub(crate) fn new() -> Self {
        let mock = Self::default();
        mock.server.lock().unwrap().caps = Pop3Capabilities {
            uidl: true,
            pipelining: true,
            top: true,
            user: true,
            stls: false,
            sasl: Vec::new(),
        };
        mock
    }

    pub(crate) fn deliver(&self, uidl: &str, raw: &[u8]) {
        self.server.lock().unwrap().messages.push((uidl.to_owned(), raw.to_vec()));
    }

    pub(crate) fn uidls(&self) -> Vec<String> {
        self.server.lock().unwrap().messages.iter().map(|(u, _)| u.clone()).collect()
    }

    pub(crate) fn log(&self) -> Vec<String> {
        self.server.lock().unwrap().log.clone()
    }
}

pub(crate) struct MockPop3Session {
    mock: MockPop3,
    /// Oturum başındaki ileti listesi (POP3 oturum içi numaralar sabittir).
    snapshot: Vec<(String, Vec<u8>)>,
    caps: Pop3Capabilities,
    deleted: BTreeSet<u32>,
    retrieved: BTreeSet<String>,
    broken: bool,
}

impl MockPop3Session {
    fn log(&self, line: String) {
        self.mock.server.lock().unwrap().log.push(line);
    }

    fn check(&self) -> DomainResult<()> {
        if self.broken {
            Err(DomainError::Network("bağlantı koptu".into()))
        } else {
            Ok(())
        }
    }
}

#[async_trait::async_trait]
impl Pop3Connect for MockPop3 {
    async fn connect(&self) -> DomainResult<Box<dyn Pop3Session>> {
        let mut server = self.server.lock().unwrap();
        if let Some(error) = server.fail_logins.clone() {
            return Err(error);
        }
        let mut matured = BTreeSet::new();
        for (left, uidls) in &mut server.pending_pops {
            if *left == 0 {
                matured.append(uidls);
            } else {
                *left -= 1;
            }
        }
        server.pending_pops.retain(|(_, u)| !u.is_empty());
        server.popped.extend(matured);
        let snapshot = match server.gmail_batch {
            Some(batch) => server.messages.iter().filter(|(u, _)| !server.popped.contains(u)).take(batch).cloned().collect(),
            None => server.messages.clone(),
        };
        Ok(Box::new(MockPop3Session {
            mock: self.clone(),
            snapshot,
            caps: server.caps.clone(),
            deleted: BTreeSet::new(),
            retrieved: BTreeSet::new(),
            broken: false,
        }))
    }
}

#[async_trait::async_trait]
impl Pop3Session for MockPop3Session {
    fn capabilities(&self) -> &Pop3Capabilities {
        &self.caps
    }

    async fn listing(&mut self) -> DomainResult<Vec<Pop3Listing>> {
        self.check()?;
        self.log("UIDL".into());
        Ok(self
            .snapshot
            .iter()
            .enumerate()
            .map(|(i, (uidl, raw))| Pop3Listing {
                msgno: u32::try_from(i + 1).unwrap(),
                uidl: uidl.clone(),
                size: raw.len() as u64,
            })
            .collect())
    }

    async fn retrieve(&mut self, msgnos: &[u32], store: &Arc<dyn MailSyncStore>) -> DomainResult<Retrieved> {
        self.check()?;
        self.log(format!("RETR {msgnos:?}"));
        let (reject, drop_on) = {
            let server = self.mock.server.lock().unwrap();
            (server.reject_retr.clone(), server.drop_on_retr.clone())
        };
        let mut out = Vec::new();
        for &n in msgnos {
            let (uidl, raw) = self.snapshot[(n - 1) as usize].clone();
            if drop_on.as_deref() == Some(uidl.as_str()) {
                self.broken = true;
                out.push(Err(DomainError::Network("RETR sırasında bağlantı koptu".into())));
                return Ok(out);
            }
            if reject.as_deref() == Some(uidl.as_str()) {
                out.push(Err(DomainError::Validation("POP3 RETR reddedildi".into())));
                continue;
            }
            self.retrieved.insert(uidl.clone());
            out.push(store.store_blob(Box::pin(std::io::Cursor::new(raw))).await);
        }
        Ok(out)
    }

    async fn header_dates(&mut self, msgnos: &[u32]) -> DomainResult<Vec<Option<i64>>> {
        self.check()?;
        if !self.caps.top {
            return Err(DomainError::Validation("TOP desteklenmiyor".into()));
        }
        self.log(format!("TOP {msgnos:?}"));
        Ok(msgnos
            .iter()
            .map(|&n| parser_engine::mime::header_date(&self.snapshot[(n - 1) as usize].1))
            .collect())
    }

    async fn discard(&mut self, msgnos: &[u32]) -> DomainResult<()> {
        self.check()?;
        self.log(format!("RETR-DISCARD {msgnos:?}"));
        for &n in msgnos {
            self.retrieved.insert(self.snapshot[(n - 1) as usize].0.clone());
        }
        Ok(())
    }

    async fn delete(&mut self, msgnos: &[u32]) -> DomainResult<()> {
        self.check()?;
        self.log(format!("DELE {msgnos:?}"));
        self.deleted.extend(msgnos.iter().copied());
        Ok(())
    }

    async fn quit(&mut self) -> DomainResult<()> {
        self.check()?;
        self.log("QUIT".into());
        let gone: BTreeSet<String> = self
            .deleted
            .iter()
            .map(|n| self.snapshot[(*n - 1) as usize].0.clone())
            .collect();
        let mut server = self.mock.server.lock().unwrap();
        server.messages.retain(|(u, _)| !gone.contains(u));
        if server.gmail_lag == 0 {
            server.popped.extend(self.retrieved.iter().cloned());
        } else {
            let lag = server.gmail_lag - 1;
            server.pending_pops.push((lag, self.retrieved.clone()));
        }
        drop(server);
        Ok(())
    }
}
