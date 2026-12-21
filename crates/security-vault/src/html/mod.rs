//! Sıfır güven e-posta HTML temizleyici.
//!
//! Gelen her HTML düşmanca kabul edilir. Temizleme iki geçişlidir:
//!
//! 1. [`tracking`]: `html5ever` tokenizer'ı ile salt okunur ön tarama; 1×1, gizli
//!    veya bilinen izleme adreslerine sahip görselleri ve `<style>` bloklarını bulur.
//! 2. [`sanitize`]: `ammonia` (html5ever ağacı) ile izin listesi temizliği: betik,
//!    stil blokları, formlar, olay öznitelikleri, `javascript:` adresleri ve CSS
//!    `url()`'leri atılır; harici görseller politikaya göre engellenir; `cid:`
//!    görselleri uygulamanın iç şemasına çevrilir.
//! 3. [`sanitize_stylesheet`]: `<style>` blokları atılmaz; izin listesiyle yeniden
//!    yazılır ve tüm seçiciler kapsam sınıfının altına alınır.
//!
//! Çıktı yine de yalnızca betiksiz, CSP'li ve ağ erişimi kapalı bir görüntüleyicide
//! (Faz 8) gösterilmelidir; temizleyici tek savunma hattı değildir.

mod css;
mod policy;
mod sanitize;
pub mod tracking;

pub use css::sanitize_stylesheet;
pub use policy::{HtmlPolicy, RemoteContent};
pub use sanitize::{CidResolver, HtmlSanitizer, SanitizeReport, SanitizedHtml};
