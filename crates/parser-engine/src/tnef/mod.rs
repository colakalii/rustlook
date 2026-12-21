//! TNEF (`application/ms-tnef`, `winmail.dat`) çözücü.
//!
//! Outlook, zengin metinli iletileri bazen TNEF kapsülüyle gönderir; alıcı
//! istemci açmazsa kullanıcı yalnızca anlamsız bir `winmail.dat` görür. Bu modül
//! kapsülü akış halinde açar:
//!
//! - Ek içerikleri (`attAttachData`) **belleğe alınmadan** olay olarak akar.
//! - Ek meta verisi (`attAttachTitle`, `attAttachment` MAPI özellikleri: uzun dosya
//!   adı, MIME türü, Content-ID) veriden *sonra* gelebildiği için ayrı olaydır.
//! - İleti gövdesi `attBody` veya `attMAPIProps` (`PR_BODY_HTML`, `PR_BODY`,
//!   `PR_RTF_COMPRESSED`) içinden okunur; sıkıştırılmış RTF açılır.
//! - Her özniteliğin sağlama toplamı doğrulanır; uyuşmazlık uyarıdır.

pub(crate) mod decoder;
pub(crate) mod mapi;
pub mod rtf;

pub(crate) use decoder::{TnefDecoder, TnefEvent};
pub use decoder::{TnefAttachmentMeta, TnefBody};
