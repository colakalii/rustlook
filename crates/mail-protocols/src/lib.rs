//! # mail-protocols
//!
//! E-posta sunucularıyla konuşan katman. Depoya yalnızca
//! [`rustlook_core::ports::MailSyncStore`] portu üzerinden erişir; her ağ
//! servisi kendi trait'inin arkasındadır ve sahte uygulamalarla test edilir.
//!
//! - [`net`]: TLS (aws-lc-rs, özel kök CA), HTTP `CONNECT`/SOCKS5 proxy, bağlantı kurucu, HTTP istemcisi.
//! - [`resilience`]: üstel geri çekilme, hız sınırlama, çevrimiçi/çevrimdışı algılama.
//! - [`auth`]: OAuth2 PKCE, geri döngü yönlendirmesi, token yenileme, SASL `PLAIN`/`XOAUTH2`.
//! - [`imap`]: [`imap::ImapSession`] portu, `async-imap` uygulaması, CONDSTORE/QRESYNC delta
//!   senkronizasyonu, IDLE döngüsü ve kuyruk komutlarının yürütülmesi.
//! - [`smtp`]: akışlı `DATA` ve DSN destekli SMTP istemcisi, kuyruklu gönderim işçisi.
//! - [`pop3`]: boru hatlı (PIPELINING) POP3 istemcisi, UIDL defteriyle tekrarsız indirme,
//!   fsync sonrası güvenli sunucu silme.
//! - [`graph`]: Microsoft Graph (Exchange Online, Outlook.com) delta senkronizasyonu ve gönderim.
//! - [`ews`]: Exchange Web Services (yerel Exchange Server) senkronizasyonu ve gönderim.
//! - [`meetings`]: Google Meet (Google Takvim) ve Teams (Graph) toplantısı oluşturma.
//! - [`ingest`]: sunucudan gelen ham iletiyi bloba yazıp ayrıştıran hat.

pub mod auth;
pub mod availability;
pub mod cloud;
pub mod ews;
pub mod graph;
pub mod imap;
pub mod ingest;
pub mod meetings;
pub mod net;
pub mod pop3;
pub mod progress;
pub mod resilience;
pub mod schedule;
pub mod smtp;

#[cfg(test)]
mod test_support;
