//! Uygulama katmanı: alt crate'lerin bıraktığı, birden çok hizmeti birleştiren
//! işler.
//!
//! - [`outbox`]: üretilen iletileri kuyruğa koyma (Giden → Gönderilmiş).
//! - [`compose`]: iTIP yanıtı, otomatik yanıt ve ek olarak iletme MIME'ı.
//! - [`itip`]: davet yanıtını kaydet + düzenleyene gönder.
//! - [`rule_effects`]: kural iletme / otomatik yanıt / bildirim / kopyalama.
//! - [`accounts`]: hesap ayarları, sınama ve senkronizasyon işçileri.
//! - [`send`]: yazma penceresinden gönderim.
//! - [`rules_admin`]: kural düzenleme.
//! - [`pst_jobs`]: arka planda PST içe aktarma.
//! - [`daily_stats`]: günlük gelen/okunmamış/yanıtlanmamış sayıları.
//! - [`freebusy`]: yerel + uzak (Graph/EWS) uygunluk birleşimi.

pub mod accounts;
pub mod autocomplete;
pub mod compose;
pub mod daily_stats;
pub mod freebusy;
pub mod itip;
pub mod outbox;
pub mod pst_jobs;
pub mod repair;
pub mod rule_effects;
pub mod rules_admin;
pub mod send;
