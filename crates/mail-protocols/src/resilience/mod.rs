//! Dayanıklılık: üstel geri çekilme, hız sınırlama ve çevrimiçi/çevrimdışı algılama.

pub mod backoff;
pub mod connectivity;
pub mod rate;

pub use backoff::{Backoff, BackoffPolicy, random_jitter, retry, sleep_or_cancel};
pub use connectivity::{Connectivity, ConnectivityMonitor, ConnectivityProbe, MonitorSettings, TcpProbe};
pub use rate::RateLimiter;
