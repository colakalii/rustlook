//! Üstel geri çekilme (eşit jitter) ve geçici hatalarda yeniden deneme.

use rustlook_core::{DomainError, DomainResult};
use std::future::Future;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Geri çekilme politikası.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffPolicy {
    /// İlk bekleme.
    pub base: Duration,
    /// En uzun bekleme.
    pub max: Duration,
    /// En fazla deneme (ilk deneme dahil). `0` = sınırsız.
    pub max_attempts: u32,
}

impl BackoffPolicy {
    /// Ağ bağlantıları için varsayılan: 1 sn'den 5 dk'ya, sınırsız.
    pub const NETWORK: Self = Self {
        base: Duration::from_secs(1),
        max: Duration::from_secs(300),
        max_attempts: 0,
    };

    /// Tek bir işlemin kısa yeniden denemesi: 0,5 sn'den 8 sn'ye, 4 deneme.
    pub const QUICK: Self = Self {
        base: Duration::from_millis(500),
        max: Duration::from_secs(8),
        max_attempts: 4,
    };

    /// `attempt`. başarısızlıktan (1'den başlar) sonraki bekleme.
    ///
    /// Sürenin yarısı sabit, yarısı `jitter ∈ [0, 1]` ile rastgele ("equal
    /// jitter"): çok sayıda istemci aynı anda yeniden bağlanmaz.
    #[must_use]
    pub fn delay(&self, attempt: u32, jitter: f64) -> Duration {
        let exponent = attempt.saturating_sub(1).min(30);
        let exp = self.base.saturating_mul(1_u32 << exponent.min(31)).min(self.max);
        let jitter = if jitter.is_finite() { jitter.clamp(0.0, 1.0) } else { 0.0 };
        let half = exp / 2;
        half + half.mul_f64(jitter)
    }
}

/// Kriptografik kaynaktan [0, 1) jitter; kaynak başarısızsa 0,5.
#[must_use]
pub fn random_jitter() -> f64 {
    let mut bytes = [0_u8; 4];
    match aws_lc_rs::rand::fill(&mut bytes) {
        Ok(()) => f64::from(u32::from_be_bytes(bytes)) / (f64::from(u32::MAX) + 1.0),
        Err(_) => 0.5,
    }
}

/// Durumlu geri çekilme sayacı (yeniden bağlanma döngüleri için).
#[derive(Debug, Clone)]
pub struct Backoff {
    policy: BackoffPolicy,
    failures: u32,
}

impl Backoff {
    /// Yeni sayaç.
    #[must_use]
    pub const fn new(policy: BackoffPolicy) -> Self {
        Self { policy, failures: 0 }
    }

    /// Başarısızlığı kaydeder ve beklenecek süreyi döndürür; deneme hakkı
    /// bittiyse `None`.
    pub fn fail(&mut self) -> Option<Duration> {
        self.failures = self.failures.saturating_add(1);
        if self.policy.max_attempts != 0 && self.failures >= self.policy.max_attempts {
            return None;
        }
        Some(self.policy.delay(self.failures, random_jitter()))
    }

    /// Başarıdan sonra sıfırlar.
    pub const fn reset(&mut self) {
        self.failures = 0;
    }

    /// Ardışık başarısızlık sayısı.
    #[must_use]
    pub const fn failures(&self) -> u32 {
        self.failures
    }
}

/// İptal edilebilir uyku. İptal edilirse [`DomainError::Cancelled`].
///
/// # Errors
/// İptal.
pub async fn sleep_or_cancel(duration: Duration, cancel: &CancellationToken) -> DomainResult<()> {
    tokio::select! {
        () = cancel.cancelled() => Err(DomainError::Cancelled),
        () = tokio::time::sleep(duration) => Ok(()),
    }
}

/// İşlemi geçici hatalarda ([`DomainError::is_transient`]) politika ile
/// yeniden dener. Kalıcı hata hemen döner.
///
/// # Errors
/// Son denemenin hatası veya iptal.
pub async fn retry<T, F, Fut>(policy: BackoffPolicy, cancel: &CancellationToken, mut operation: F) -> DomainResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = DomainResult<T>>,
{
    let mut backoff = Backoff::new(policy);
    loop {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) if error.is_transient() => match backoff.fail() {
                Some(delay) => {
                    tracing::debug!(%error, ?delay, attempt = backoff.failures(), "geçici hata, yeniden denenecek");
                    sleep_or_cancel(delay, cancel).await?;
                }
                None => return Err(error),
            },
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn delay_grows_and_caps() {
        let p = BackoffPolicy::NETWORK;
        assert_eq!(p.delay(1, 0.0), Duration::from_millis(500));
        assert_eq!(p.delay(1, 1.0), Duration::from_secs(1));
        assert_eq!(p.delay(4, 0.0), Duration::from_secs(4));
        assert_eq!(p.delay(40, 1.0), Duration::from_secs(300));
        assert_eq!(p.delay(3, f64::NAN), Duration::from_secs(2));
    }

    #[test]
    fn limited_backoff_runs_out() {
        let mut backoff = Backoff::new(BackoffPolicy::QUICK);
        assert!(backoff.fail().is_some());
        assert!(backoff.fail().is_some());
        assert!(backoff.fail().is_some());
        assert!(backoff.fail().is_none());
        backoff.reset();
        assert_eq!(backoff.failures(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_retries_transient_only() {
        let calls = Arc::new(AtomicU32::new(0));
        let cancel = CancellationToken::new();
        let counter = Arc::clone(&calls);
        let result = retry(BackoffPolicy::QUICK, &cancel, || {
            let counter = Arc::clone(&counter);
            async move {
                if counter.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(DomainError::Network("geçici".into()))
                } else {
                    Ok(7)
                }
            }
        })
        .await;
        assert_eq!(result, Ok(7));
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        calls.store(0, Ordering::SeqCst);
        let counter = Arc::clone(&calls);
        let result: DomainResult<()> = retry(BackoffPolicy::QUICK, &cancel, || {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Err(DomainError::AuthRequired("parola".into()))
            }
        })
        .await;
        assert!(matches!(result, Err(DomainError::AuthRequired(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "kalıcı hata yeniden denenmez");
    }

    #[tokio::test]
    async fn cancellation_stops_sleep() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            sleep_or_cancel(Duration::from_secs(60), &cancel).await,
            Err(DomainError::Cancelled)
        );
    }
}
