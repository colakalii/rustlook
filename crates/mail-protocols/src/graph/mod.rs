//! Microsoft Graph posta istemcisi (Exchange Online, Microsoft 365, Outlook.com).
//!
//! Microsoft, Exchange Online'da EWS'i Ekim 2026'dan itibaren varsayılan olarak
//! kapattı ve 2027'de tamamen kaldırıyor; bulut posta kutuları için birincil
//! yol Graph'tır. Yerel (on-premises) Exchange Server için bkz. [`crate::ews`].
//!
//! - [`api`]: motorun gördüğü [`GraphApi`] portu,
//! - [`client`]: reqwest uygulaması (değişmez kimlikler, kısıtlama, akışlı MIME),
//! - [`sync`]: sayfa sayfa sürdürülebilir delta senkronizasyonu,
//! - [`engine`]: ortak bulut işçisine bağlayan katman.

pub mod api;
pub mod client;
pub mod engine;
pub mod schedule;
pub mod sync;

#[cfg(test)]
mod tests;

pub use api::{DeltaNext, FolderPage, GraphApi, GraphFolder, GraphItem, MessagePage};
pub use client::{GRAPH_BASE, GraphClient, MAX_MIME_SEND};
pub use engine::GraphEngine;
pub use sync::{GraphFolderReport, GraphSyncOptions, GraphSynchronizer};
