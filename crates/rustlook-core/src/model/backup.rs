//! Zamanlanmış otomatik yedek ayarı.

str_enum! {
    /// Son yedeğin sonucu.
    pub enum BackupRunStatus {
        /// Başarılı.
        Ok => "ok",
        /// Başarısız.
        Failed => "failed",
    }
}

/// Zamanlanmış yedek ayarı ve son çalışma bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSchedule {
    /// Açık mı.
    pub enabled: bool,
    /// Aralık (saat, 1–8760).
    pub interval_hours: u32,
    /// Yedeklerin yazılacağı klasör.
    pub target_dir: String,
    /// Saklanacak en fazla yedek (eskiler silinir).
    pub keep_count: u32,
    /// Parolanın işletim sistemi kasasındaki adı.
    pub secret_ref: String,
    /// Son çalışma (Unix ms).
    pub last_run_at: Option<i64>,
    /// Son sonuç.
    pub last_status: Option<BackupRunStatus>,
    /// Son hata.
    pub last_error: Option<String>,
    /// Son yedek dosyası.
    pub last_file: Option<String>,
}

impl BackupSchedule {
    /// Sıradaki çalışma zamanı: hiç çalışmadıysa hemen, değilse son çalışma + aralık.
    #[must_use]
    pub fn next_run_at(&self, now_ms: i64) -> Option<i64> {
        if !self.enabled {
            return None;
        }
        Some(self.last_run_at.map_or(now_ms, |last| last.saturating_add(i64::from(self.interval_hours) * 3_600_000)))
    }
}
