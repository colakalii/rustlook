//! Zamanlanmış otomatik Gönder/Al.
//!
//! Kullanıcı ayarı ("her N dakikada bir Gönder/Al", ya da kapalı) çalışan
//! işçilere bir `watch` kanalıyla ulaşır: işçi her beklemede güncel değeri
//! okur ve değer değişince beklemesini hemen yeniden başlatır. Böylece ayar
//! değişikliği için işçileri yeniden kurmak gerekmez.

use std::time::Duration;
use tokio::sync::watch;

/// En kısa izin verilen aralık (sunucuları yormamak için).
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);

/// Otomatik Gönder/Al zamanlaması: `None` = yalnız elle ("Şimdi eşitle").
#[derive(Debug, Clone)]
pub struct SyncSchedule(watch::Receiver<Option<Duration>>);

/// Zamanlamayı değiştiren uç.
#[derive(Debug)]
pub struct SyncScheduleControl(watch::Sender<Option<Duration>>);

/// Yeni zamanlama kanalı.
#[must_use]
pub fn channel(initial: Option<Duration>) -> (SyncScheduleControl, SyncSchedule) {
    let (tx, rx) = watch::channel(initial.map(clamp));
    (SyncScheduleControl(tx), SyncSchedule(rx))
}

fn clamp(interval: Duration) -> Duration {
    interval.max(MIN_INTERVAL)
}

impl SyncScheduleControl {
    /// Aralığı değiştirir (`None` = otomatik kapalı). Bekleyen işçiler yeni
    /// değerle beklemeye yeniden başlar.
    pub fn set(&self, interval: Option<Duration>) {
        self.0.send_replace(interval.map(clamp));
    }

    /// Güncel aralık.
    #[must_use]
    pub fn current(&self) -> Option<Duration> {
        *self.0.borrow()
    }

    /// İşçilere verilecek yeni abonelik.
    #[must_use]
    pub fn subscribe(&self) -> SyncSchedule {
        SyncSchedule(self.0.subscribe())
    }
}

impl SyncSchedule {
    /// Sabit aralık (testler ve zamanlama verilmeyen işçiler için).
    #[must_use]
    pub fn fixed(interval: Duration) -> Self {
        channel(Some(interval)).1
    }

    /// Sıradaki tura kadar bekler: aralık dolunca döner. Aralık değişirse
    /// bekleme yeni değerle (baştan) sürer; otomatik kapalıysa ve kanal
    /// kapanmışsa sonsuza dek bekler (işçi yine uyandırıcı ve iptalle çıkar).
    pub async fn wait(&mut self) {
        loop {
            let current = *self.0.borrow_and_update();
            let sleep = async {
                match current {
                    Some(interval) => tokio::time::sleep(interval).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                () = sleep => return,
                changed = self.0.changed() => {
                    if changed.is_err() {
                        // Gönderen düştü: son değerle bekle.
                        match current {
                            Some(interval) => tokio::time::sleep(interval).await,
                            None => std::future::pending::<()>().await,
                        }
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn waits_for_the_interval_and_restarts_when_it_changes() {
        let (control, mut schedule) = channel(Some(Duration::from_secs(600)));
        let start = tokio::time::Instant::now();
        let handle = tokio::spawn(async move {
            schedule.wait().await;
            tokio::time::Instant::now()
        });
        tokio::time::sleep(Duration::from_secs(30)).await;
        control.set(Some(Duration::from_secs(120)));
        let done = handle.await.ok();
        let elapsed = done.map(|d| d - start);
        assert_eq!(elapsed, Some(Duration::from_secs(150)));
    }

    #[tokio::test(start_paused = true)]
    async fn too_short_intervals_are_raised_to_the_minimum_and_off_means_manual() {
        let (control, mut schedule) = channel(Some(Duration::from_secs(5)));
        assert_eq!(control.current(), Some(MIN_INTERVAL));
        control.set(None);
        let waited = tokio::time::timeout(Duration::from_secs(3600), schedule.wait()).await;
        assert!(waited.is_err(), "kapalıyken kendiliğinden tur olmamalı");
    }
}
