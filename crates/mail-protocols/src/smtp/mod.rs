//! SMTP gönderimi: akışlı `DATA`, DSN, `STARTTLS`/`AUTH`, bağlantı yeniden
//! kullanımı ve kuyruklu gönderim işçisi.

pub mod client;
pub mod dot;
pub mod outbox;
pub mod reply;
pub mod sender;

#[cfg(test)]
mod tests;

pub use client::{Envelope, Extensions, SendReport, SmtpConnection};
pub use outbox::{Delivery, OutboxWorker, SMTP_OPS};
pub use reply::Reply;
pub use sender::{SmtpSender, SmtpTransport};
