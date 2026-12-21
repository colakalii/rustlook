//! Exchange Web Services istemcisi (yerel/on-premises Exchange Server 2013+).
//!
//! Exchange Online'da EWS Ekim 2026'dan itibaren varsayılan olarak kapalıdır ve
//! 2027'de tamamen kaldırılır; bulut posta kutuları için [`crate::graph`]
//! kullanılmalıdır. Bu modül kurum içi Exchange sunucuları içindir.
//!
//! - [`api`]: motorun gördüğü [`EwsApi`] portu,
//! - [`client`]: SOAP/reqwest uygulaması (akışlı `MimeContent`, DTD reddi),
//! - [`sync`]: `SyncState` ile sürdürülebilir senkronizasyon,
//! - [`engine`]: ortak bulut işçisine bağlayan katman.

pub mod api;
pub mod availability;
pub mod client;
pub mod engine;
mod mime;
mod soap;
pub mod sync;

#[cfg(test)]
mod tests;

pub use api::{EwsApi, EwsFolder, EwsItem, HierarchyPage, ItemsPage};
pub use client::{EwsAuth, EwsClient};
pub use engine::EwsEngine;
pub use sync::{EwsFolderReport, EwsSyncOptions, EwsSynchronizer};
