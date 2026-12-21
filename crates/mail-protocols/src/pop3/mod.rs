//! POP3 istemcisi ve senkronizasyon motoru (RFC 1939, 2449 PIPELINING/CAPA,
//! 2595 STLS, 5034 SASL, 3206 yanıt kodları).
//!
//! - [`session`]: motorun gördüğü [`Pop3Session`] portu,
//! - [`client`]: TCP/TLS uygulaması (boru hatlı `RETR`/`DELE`),
//! - [`sync`]: UIDL defteriyle tekrarsız indirme ve saklama kuralı,
//! - [`worker`]: hesap başına yoklama döngüsü.

pub mod client;
pub mod session;
pub mod sync;
pub mod worker;
pub(crate) mod wire;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wire_tests;

pub use client::{Pop3Connection, Pop3Connector};
pub use session::{Pop3Capabilities, Pop3Connect, Pop3Listing, Pop3Session, Retrieved};
pub use sync::{Pop3Options, Pop3Retention, Pop3SyncReport, Pop3Synchronizer};
pub use worker::{POP3_LOCAL_OPS, Pop3Worker, Pop3WorkerSettings};
