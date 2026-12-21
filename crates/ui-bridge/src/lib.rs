//! # ui-bridge
//!
//! UI çatısından bağımsız uygulama katmanı ve bileşim kökü (composition root).
//! Tauri bağımlılığı içermez; Tauri kabuğu (`apps/desktop`) bu crate'in üzerine
//! ince bir katmandır ve aynı komut/olay sözleşmesini tarayıcı prototipi de
//! (sahte köprüyle) kullanır.
//!
//! - [`runtime`]: hizmetleri kurar, arka plan işçilerini başlatır/durdurur.
//! - [`bridge`]: [`bridge::contract::Command`] → [`bridge::contract::Reply`],
//!   [`bridge::contract::UiEvent`], imleçli sayfalama, kısayollar, reaktif durum.
//! - [`app`]: giden kutusu, iTIP gönderimi, kural yan etkileri, uzak uygunluk.

pub mod app;
pub mod bridge;
pub mod runtime;
