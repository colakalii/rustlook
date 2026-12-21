//! Kabuğa ait (makineye özgü) ayarlar: kapatınca tepsiye küçülme, yerel ağ
//! güncelleme klasörü ve içe aktarılan PST dosyalarının listesi.
//!
//! `<yapılandırma dizini>/shell.json` dosyasında tutulur. Parolalar burada
//! **tutulmaz**: ağ paylaşımı parolası Windows Kimlik Bilgisi Yöneticisi'ne
//! (`cmdkey`) verilir.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// İçe aktarılmış bir PST dosyası.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PstEntry {
    /// Tam yol.
    pub path: String,
    /// İlk içe aktarıldığı an (epoch ms).
    pub imported_at: i64,
    /// Son içe aktarmanın özeti.
    #[serde(default)]
    pub summary: Option<String>,
}

/// Bir imza (Outlook "İmzalar ve Kırtasiye").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    /// Kimlik (UI üretir).
    pub id: String,
    /// Görünen ad.
    pub name: String,
    /// Biçimli içerik (HTML; görseller `data:` olarak gömülü).
    pub html: String,
}

/// Hesabın varsayılan imzaları.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureDefaults {
    /// Yeni iletiler.
    #[serde(default)]
    pub new_message: Option<String>,
    /// Yanıtlar ve iletmeler.
    #[serde(default)]
    pub reply: Option<String>,
}

/// Son pencere durumu (açılışta geri yüklenir).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    /// Ekranı kaplıyordu.
    pub maximized: bool,
    /// Normal boyut (mantıksal piksel).
    pub width: f64,
    /// Normal boyut (mantıksal piksel).
    pub height: f64,
}

/// Kabuk ayarları.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShellSettings {
    /// Kapat düğmesi pencereyi gizleyip saatin yanındaki simgeye küçültür.
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    /// Güncelleme klasörü (`\\sunucu\paylaşım\klasör`).
    #[serde(default)]
    pub update_share: Option<String>,
    /// Paylaşım kullanıcı adı (parola Windows kimlik kasasında).
    #[serde(default)]
    pub update_user: Option<String>,
    /// Açılışta güncelleme denetlensin mi?
    #[serde(default = "default_true")]
    pub check_on_start: bool,
    /// İçe aktarılan PST dosyaları.
    #[serde(default)]
    pub pst_files: Vec<PstEntry>,
    /// Otomatik Gönder/Al aralığı (dakika; 0 = yalnız elle).
    #[serde(default = "default_sync_minutes")]
    pub sync_minutes: u32,
    /// İmzalar.
    #[serde(default)]
    pub signatures: Vec<Signature>,
    /// Hesap kimliği → varsayılan imzalar.
    #[serde(default)]
    pub signature_defaults: std::collections::BTreeMap<String, SignatureDefaults>,
    /// Son pencere durumu.
    #[serde(default)]
    pub window: Option<WindowState>,
    /// Veri kök klasörü (`data` ve `index` bunun altında); yoksa uygulama veri klasörü.
    #[serde(default)]
    pub data_root: Option<String>,
    /// Bir sonraki açılışta yapılacak veri taşıması.
    #[serde(default)]
    pub pending_data_move: Option<crate::data_location::PendingMove>,
    /// Interface language (`tr`, `en`, `de`, `es`); `None` = follow the system.
    #[serde(default)]
    pub language: Option<String>,
    /// Last installer language (LCID) adopted, so a new installer choice wins once.
    #[serde(default)]
    pub installer_language_seen: Option<String>,
}

const fn default_sync_minutes() -> u32 {
    5
}

const fn default_true() -> bool {
    true
}

impl Default for ShellSettings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            update_share: None,
            update_user: None,
            check_on_start: true,
            pst_files: Vec::new(),
            sync_minutes: default_sync_minutes(),
            signatures: Vec::new(),
            signature_defaults: std::collections::BTreeMap::new(),
            window: None,
            data_root: None,
            pending_data_move: None,
            language: None,
            installer_language_seen: None,
        }
    }
}

/// Ayar dosyası ve bellekteki kopyası.
pub struct SettingsFile {
    path: PathBuf,
    current: Mutex<ShellSettings>,
}

impl SettingsFile {
    /// Dosyayı okur; yoksa veya bozuksa varsayılanlarla başlar.
    pub fn load(config_dir: &Path) -> Self {
        let path = config_dir.join("shell.json");
        let current = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, current: Mutex::new(current) }
    }

    /// Güncel ayarlar.
    pub fn get(&self) -> ShellSettings {
        self.current.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Ayarları değiştirir ve diske yazar (önce geçici dosya, sonra yeniden adlandırma).
    pub fn update(&self, change: impl FnOnce(&mut ShellSettings)) -> Result<ShellSettings, String> {
        let mut current = self.current.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = current.clone();
        change(&mut next);
        let json = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("ayar klasörü oluşturulamadı: {e}"))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| format!("ayarlar yazılamadı: {e}"))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("ayarlar yazılamadı: {e}"))?;
        *current = next.clone();
        Ok(next)
    }
}
