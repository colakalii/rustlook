//! # parser-engine
//!
//! E-posta ayrıştırma motoru. Bu fazdaki kapsam:
//!
//! - [`mime`]: **akış tabanlı** MIME ayrıştırıcı. Ham ileti `AsyncRead` olarak okunur,
//!   hiçbir parça tümüyle belleğe alınmaz: aktarım kodlaması (base64,
//!   quoted-printable) ve karakter seti dönüşümü parça parça yapılır, çıktı bir
//!   [`mime::PartSink`]'e (üretimde şifreli blob deposu) akar.
//! - [`tnef`]: Outlook'un `winmail.dat` (TNEF) ekleri: ekler akışla çıkarılır,
//!   MAPI özelliklerinden uzun dosya adı/MIME türü/Content-ID ve gövde okunur,
//!   sıkıştırılmış RTF (LZFu) açılır.
//! - [`cid`]: `Content-ID` ve `cid:` adres normalizasyonu.
//! - [`ParseLimits`] / [`ParseWarning`]: kötü niyetli girdilere karşı sınırlar ve
//!   ölümcül olmayan sorunların raporu.
//!
//! - [`pst`]: Outlook `.pst` dosyalarını okuma ve MAPI öğelerini dönüştürme.
//! - [`export`]: `.eml` ve `.mbox` yazımı (akışla).

pub mod cid;
mod limits;
pub mod mime;
pub mod export;
pub mod pst;
pub mod tnef;
mod warning;

pub use limits::ParseLimits;
pub use warning::ParseWarning;
