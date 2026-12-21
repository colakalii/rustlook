//! IMAP4rev1 istemcisi ve senkronizasyon motoru (IDLE, CONDSTORE/QRESYNC).
//!
//! - [`session`]: motorun gördüğü [`ImapSession`] portu ve tipleri,
//! - [`client`] / [`connect`]: `async-imap` uygulaması ve oturum açma,
//! - [`sync`]: klasör ağacı + delta senkronizasyonu,
//! - [`commands`]: kuyruk komutlarının sunucuda yürütülmesi,
//! - [`worker`]: hesap başına yeniden bağlanan IDLE/yoklama döngüsü.

mod append;
pub mod client;
pub mod commands;
pub mod connect;
pub mod session;
pub mod sync;
pub mod uidset;
pub mod utf7;
pub mod worker;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wire_tests;

pub use client::AsyncImapSession;
pub use connect::AsyncImapConnector;
pub use session::{
    ChangeSet, FlagFetch, IdleOutcome, ImapCapabilities, ImapConnect, ImapSession, MessageSummary, QresyncParams,
    RemoteMailbox, Section, SelectedMailbox, StoreMode, flags_from_imap,
};
pub use sync::{FolderSyncReport, ImapSynchronizer, SyncOptions};
pub use worker::{ImapWorker, WorkerSettings, WorkerStatus};
