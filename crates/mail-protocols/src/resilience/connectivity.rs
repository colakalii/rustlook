//! Çevrimiçi/çevrimdışı algılama.
//!
//! İşletim sistemi bildirimleri platforma özgü ve güvenilmez olduğundan
//! durum, gerçek bir ulaşılabilirlik yoklamasıyla belirlenir. Protokol
//! istemcileri gözlemlerini ([`ConnectivityMonitor::report_failure`]) bildirir;
//! bir ağ hatası hemen yeni bir yoklama tetikler. Durum `watch` kanalıyla
//! yayınlanır: senkronizasyon döngüleri çevrimdışıyken bekler.

use super::backoff::{Backoff, BackoffPolicy, sleep_or_cancel};
use crate::net::Connector;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

/// Ağ durumu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connectivity {
    /// Henüz yoklanmadı.
    Unknown,
    /// Sunucuya ulaşılabiliyor.
    Online,
    /// Ulaşılamıyor.
    Offline,
}

/// Ulaşılabilirlik yoklaması (testlerde sahte uygulanır).
#[async_trait::async_trait]
pub trait ConnectivityProbe: Send + Sync + 'static {
    /// Ağ şu an kullanılabilir mi?
    async fn probe(&self) -> bool;
}

/// Hesabın sunucusuna TCP (gerekirse proxy üzerinden) bağlanmayı dener.
#[derive(Debug, Clone)]
pub struct TcpProbe {
    connector: Connector,
    host: String,
    port: u16,
}

impl TcpProbe {
    /// Yeni yoklama.
    #[must_use]
    pub const fn new(connector: Connector, host: String, port: u16) -> Self {
        Self { connector, host, port }
    }
}

#[async_trait::async_trait]
impl ConnectivityProbe for TcpProbe {
    async fn probe(&self) -> bool {
        self.connector.tcp(&self.host, self.port).await.is_ok()
    }
}

/// Yoklama aralıkları.
#[derive(Debug, Clone, Copy)]
pub struct MonitorSettings {
    /// Çevrimiçiyken yoklama aralığı.
    pub online_interval: Duration,
    /// Çevrimdışıyken geri çekilme.
    pub offline_backoff: BackoffPolicy,
}

impl Default for MonitorSettings {
    fn default() -> Self {
        Self {
            online_interval: Duration::from_secs(120),
            offline_backoff: BackoffPolicy {
                base: Duration::from_secs(2),
                max: Duration::from_secs(60),
                max_attempts: 0,
            },
        }
    }
}

/// Bağlantı izleyici.
#[derive(Debug, Clone)]
pub struct ConnectivityMonitor {
    state: watch::Receiver<Connectivity>,
    wake: Arc<Notify>,
}

impl ConnectivityMonitor {
    /// İzleme görevini başlatır; `cancel` ile durur.
    #[must_use]
    pub fn spawn(probe: Arc<dyn ConnectivityProbe>, settings: MonitorSettings, cancel: CancellationToken) -> Self {
        let (tx, rx) = watch::channel(Connectivity::Unknown);
        let wake = Arc::new(Notify::new());
        let task_wake = Arc::clone(&wake);
        tokio::spawn(async move {
            let mut backoff = Backoff::new(settings.offline_backoff);
            loop {
                let online = tokio::select! {
                    () = cancel.cancelled() => break,
                    online = probe.probe() => online,
                };
                let next = if online { Connectivity::Online } else { Connectivity::Offline };
                tx.send_if_modified(|current| {
                    let changed = *current != next;
                    if changed {
                        tracing::info!(?next, "ağ durumu değişti");
                    }
                    *current = next;
                    changed
                });
                let wait = if online {
                    backoff.reset();
                    settings.online_interval
                } else {
                    backoff.fail().unwrap_or(settings.offline_backoff.max)
                };
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = task_wake.notified() => {}
                    result = sleep_or_cancel(wait, &cancel) => if result.is_err() { break },
                }
            }
        });
        Self { state: rx, wake }
    }

    /// Anlık durum.
    #[must_use]
    pub fn current(&self) -> Connectivity {
        *self.state.borrow()
    }

    /// Durum değişikliklerine abone olur.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Connectivity> {
        self.state.clone()
    }

    /// Bir protokol istemcisi ağ hatası gördü: hemen yeniden yokla.
    pub fn report_failure(&self) {
        self.wake.notify_one();
    }

    /// Çevrimiçi olana kadar bekler.
    ///
    /// # Errors
    /// İzleme görevi bittiyse [`rustlook_core::DomainError::Shutdown`].
    pub async fn wait_online(&self) -> rustlook_core::DomainResult<()> {
        let mut rx = self.state.clone();
        rx.wait_for(|state| *state == Connectivity::Online)
            .await
            .map(|_| ())
            .map_err(|_| rustlook_core::DomainError::Shutdown("connectivity-monitor"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Toggle(AtomicBool);

    #[async_trait::async_trait]
    impl ConnectivityProbe for Toggle {
        async fn probe(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reports_transitions_and_wakes_on_failure() {
        let probe = Arc::new(Toggle(AtomicBool::new(false)));
        let cancel = CancellationToken::new();
        let monitor = ConnectivityMonitor::spawn(probe.clone(), MonitorSettings::default(), cancel.clone());
        let mut rx = monitor.subscribe();
        rx.wait_for(|s| *s == Connectivity::Offline).await.ok();
        assert_eq!(monitor.current(), Connectivity::Offline);

        probe.0.store(true, Ordering::SeqCst);
        monitor.wait_online().await.ok();
        assert_eq!(monitor.current(), Connectivity::Online);

        // Çevrimiçiyken bir hata bildirimi 120 sn beklemeden yeniden yoklatır.
        probe.0.store(false, Ordering::SeqCst);
        monitor.report_failure();
        let started = tokio::time::Instant::now();
        rx.wait_for(|s| *s == Connectivity::Offline).await.ok();
        assert!(tokio::time::Instant::now() - started < Duration::from_secs(120));
        cancel.cancel();
    }
}
