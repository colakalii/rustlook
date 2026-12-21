//! Akış tabanlı MIME ayrıştırma.
//!
//! Katmanlar:
//!
//! 1. [`stream`](self) belirteçleyici: satır tabanlı, sans-IO; sınırları, başlık
//!    bloklarını ve aktarım kodlamalarını işler.
//! 2. [`parse_message`]: async sürücü; parçaları sınıflandırır (metin gövdesi, HTML
//!    gövdesi, ek, satır içi görsel, TNEF), metinleri UTF-8'e çevirir ve her şeyi
//!    [`PartSink`]'e akıtır.

mod charset;
mod headers;
mod message;
mod sink;
mod stream;
mod transfer;

pub use charset::encoding_for_codepage;
pub use headers::{Disposition, MessageHeaders, PartHeaders, header_date};
pub use message::{AttachmentSource, ParsedAttachment, ParsedBody, ParsedMessage, parse_message};
pub use sink::{MemorySink, PartRole, PartSink, SinkPart};
pub use stream::PartInfo;
pub use transfer::TransferEncoding;
