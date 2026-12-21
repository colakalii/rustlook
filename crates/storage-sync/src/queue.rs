//! Çevrimdışı komut kuyruğunun saf kuralları: geri çekilme, birleştirme
//! anahtarları ve işleme özgü yük / geri alma biçimleri.
//!
//! Veritabanı tarafı [`crate::db::ops`] içindedir; buradaki her şey G/Ç
//! yapmaz ve doğrudan birim testlenir.

use rustlook_core::ids::MessageId;

/// İlk yeniden denemeden önceki taban bekleme.
pub const BACKOFF_BASE_MS: i64 = 2_000;
/// En uzun bekleme (15 dakika).
pub const BACKOFF_CAP_MS: i64 = 15 * 60 * 1_000;

/// `attempt`. başarısız denemeden sonra beklenecek süre (ms).
///
/// Üstel artış, `BACKOFF_CAP_MS` ile sınırlı, "eşit jitter": sürenin yarısı
/// sabit, yarısı `jitter ∈ [0, 1]` ile rastgele. Böylece çevrimiçi olunduğunda
/// yüzlerce komut aynı anda sunucuya yüklenmez.
#[must_use]
pub fn backoff_delay_ms(attempt: u32, jitter: f64) -> i64 {
    let exponent = attempt.saturating_sub(1).min(20);
    let exp = BACKOFF_BASE_MS.saturating_mul(1_i64 << exponent).min(BACKOFF_CAP_MS);
    let jitter = if jitter.is_finite() { jitter.clamp(0.0, 1.0) } else { 0.0 };
    let half = exp / 2;
    // half en fazla 450_000: f64'e kayıpsız sığar.
    half + (half as f64 * jitter) as i64
}

/// Kriptografik kaynaktan [0, 1) aralığında jitter; kaynak başarısızsa 0.5.
#[must_use]
pub fn random_jitter() -> f64 {
    let mut bytes = [0u8; 4];
    match aws_lc_rs::rand::fill(&mut bytes) {
        Ok(()) => f64::from(u32::from_be_bytes(bytes)) / (f64::from(u32::MAX) + 1.0),
        Err(_) => 0.5,
    }
}

/// Bir e-postanın bayrak komutlarını birleştiren anahtar.
#[must_use]
pub fn flags_coalesce_key(message_id: MessageId) -> String {
    format!("flags:{message_id}")
}

/// Bir e-postanın taşıma komutlarını birleştiren anahtar.
#[must_use]
pub fn move_coalesce_key(message_id: MessageId) -> String {
    format!("move:{message_id}")
}

pub use rustlook_core::model::{MovePayload, MoveRollback, SetFlagsPayload, SetFlagsRollback};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff_delay_ms(1, 0.0), 1_000);
        assert_eq!(backoff_delay_ms(1, 1.0), 2_000);
        assert_eq!(backoff_delay_ms(4, 0.0), 8_000);
        assert_eq!(backoff_delay_ms(30, 1.0), BACKOFF_CAP_MS);
        assert_eq!(backoff_delay_ms(30, 0.0), BACKOFF_CAP_MS / 2);
        assert_eq!(backoff_delay_ms(3, f64::NAN), 4_000);
    }

    #[test]
    fn jitter_in_range() {
        for _ in 0..100 {
            let j = random_jitter();
            assert!((0.0..1.0).contains(&j));
        }
    }
}
