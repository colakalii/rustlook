//! Sunucu başına istek hız sınırı (GCRA, `governor`) ve sunucunun istediği
//! geçici duraklama (HTTP 429 `Retry-After`, IMAP `[THROTTLED]`).

use governor::{DefaultDirectRateLimiter, Quota};
use std::num::NonZeroU32;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// Asenkron hız sınırlayıcı.
#[derive(Debug)]
pub struct RateLimiter {
    limiter: DefaultDirectRateLimiter,
    paused_until: Mutex<Option<Instant>>,
}

impl RateLimiter {
    /// Dakikada en fazla `per_minute` istek, `burst` kadar ani patlama.
    #[must_use]
    pub fn per_minute(per_minute: NonZeroU32, burst: NonZeroU32) -> Self {
        Self::with_quota(Quota::per_minute(per_minute).allow_burst(burst))
    }

    /// Verilen kota ile.
    #[must_use]
    pub fn with_quota(quota: Quota) -> Self {
        Self {
            limiter: DefaultDirectRateLimiter::direct(quota),
            paused_until: Mutex::new(None),
        }
    }

    /// Bir istek hakkı alınana kadar bekler (Tokio işçisini bloklamaz).
    pub async fn acquire(&self) {
        let pause = *self.paused_until.lock().await;
        if let Some(until) = pause
            && until > Instant::now()
        {
            tokio::time::sleep_until(until).await;
        }
        self.limiter.until_ready().await;
    }

    /// Sunucunun istediği süre boyunca yeni istek gönderilmez. Daha uzun bir
    /// duraklama zaten varsa kısaltılmaz.
    pub async fn pause_for(&self, duration: Duration) {
        let until = Instant::now() + duration;
        let mut paused = self.paused_until.lock().await;
        if paused.is_none_or(|current| current < until) {
            *paused = Some(until);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn pause_delays_next_acquire() {
        let one = NonZeroU32::MIN;
        let limiter = RateLimiter::per_minute(NonZeroU32::new(600).unwrap_or(one), NonZeroU32::new(10).unwrap_or(one));
        limiter.acquire().await;
        limiter.pause_for(Duration::from_secs(30)).await;
        limiter.pause_for(Duration::from_secs(5)).await;
        let start = Instant::now();
        limiter.acquire().await;
        assert!(Instant::now() - start >= Duration::from_secs(30));
    }
}
