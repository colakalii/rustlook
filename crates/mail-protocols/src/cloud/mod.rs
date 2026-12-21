//! HTTP tabanlı posta servisleri (Microsoft Graph, EWS) için ortak katman:
//! metin kimlikli kuyruk komutlarının yürütülmesi ve hesap işçisi.
//!
//! IMAP'ten farkı: sunucu kimlikleri UID değil, opak metinlerdir; değişiklikler
//! IDLE yerine delta imleçleriyle yoklanır; gönderilen ileti sunucuda kendiliğinden
//! Gönderilmiş Öğeler'e kaydedilir.

pub mod commands;
pub mod folders;
pub mod worker;

pub use commands::{CLOUD_OPS, Execution, ItemCommands, execute, execute_with, with_bcc_header};
pub use folders::{RemoteFolder, apply_remote_folders};
pub use worker::{CloudWorker, CloudWorkerSettings, DeltaEngine};

#[cfg(test)]
mod tests;
