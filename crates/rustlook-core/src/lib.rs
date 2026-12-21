//! # rustlook-core
//!
//! Tüm alt sistemlerin paylaştığı çekirdek domain katmanı. Bu crate hiçbir G/Ç
//! yapmaz; yalnızca tipleri, hata modelini, olay veri yolunun mesajlarını ve
//! dış dünyaya açılan port trait'lerini tanımlar.
//!
//! - [`ids`]: UUIDv7 tabanlı tip-güvenli kimlikler.
//! - [`error`]: [`DomainError`] ve [`DomainResult`].
//! - [`event`]: [`SystemEvent`] (commit sonrası yayınlanan olaylar).
//! - [`model`]: hesap, klasör, e-posta, blob, kuyruk ve PIM tipleri.
//! - [`ports`]: [`ports::Clock`], [`ports::KeyProvider`] gibi bağımlılık tersine çevirme noktaları.
//! - [`config`]: depolama yapılandırması.
//! - [`i18n`]: tip-güvenli çeviri anahtarları.

#[macro_use]
mod macros;

pub mod config;
pub mod error;
pub mod event;
pub mod i18n;
pub mod ids;
pub mod model;
pub mod ports;
pub mod secret;

pub use error::{DomainError, DomainResult};
pub use event::SystemEvent;
