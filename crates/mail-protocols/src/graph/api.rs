//! Senkronizasyon motorunun gördüğü Microsoft Graph portu. Üretim uygulaması
//! [`super::client::GraphClient`]; testler `wiremock` sunucusuna karşı çalışır.

use rustlook_core::DomainResult;
use rustlook_core::model::{FlagChange, FolderRole, MessageFlags};
use rustlook_core::ports::BoxedAsyncRead;

/// Delta sayfasının devamı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaNext {
    /// Bu tur sürüyor (`@odata.nextLink`): sıradaki sayfa.
    More(String),
    /// Tur bitti (`@odata.deltaLink`): bir sonraki turun başlangıcı.
    Done(String),
}

impl DeltaNext {
    /// Kaydedilecek bağlantı.
    #[must_use]
    pub fn link(&self) -> &str {
        match self {
            Self::More(link) | Self::Done(link) => link,
        }
    }
}

/// Sunucudaki posta klasörü.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphFolder {
    /// Değişmez kimlik.
    pub id: String,
    /// Üst klasör.
    pub parent_id: Option<String>,
    /// Görünen ad.
    pub display_name: String,
}

/// Klasör ağacı delta sayfası.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPage {
    /// Eklenen veya değişen klasörler.
    pub changed: Vec<GraphFolder>,
    /// Silinen klasör kimlikleri.
    pub removed: Vec<String>,
    /// Devam.
    pub next: DeltaNext,
}

/// İleti delta kaydı (içerik değil, yalnızca durum).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphItem {
    /// Değişmez kimlik.
    pub id: String,
    /// Bayraklar (`isRead`, `flag`, `isDraft`).
    pub flags: MessageFlags,
    /// `receivedDateTime` (epoch ms).
    pub received_at: Option<i64>,
}

/// Klasör içeriği delta sayfası.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePage {
    /// Eklenen veya değişen iletiler.
    pub changed: Vec<GraphItem>,
    /// Silinen veya klasörden çıkan ileti kimlikleri.
    pub removed: Vec<String>,
    /// Devam.
    pub next: DeltaNext,
}

/// Microsoft Graph posta API'si.
#[async_trait::async_trait]
pub trait GraphApi: Send + Sync + 'static {
    /// Klasör ağacı delta sayfası; `link` yoksa tur baştan başlar.
    async fn folder_delta(&self, link: Option<&str>) -> DomainResult<FolderPage>;

    /// Bilinen klasörlerin (Gelen, Gönderilmiş, ...) sunucu kimlikleri.
    async fn well_known_folders(&self) -> DomainResult<Vec<(FolderRole, String)>>;

    /// Klasör içeriği delta sayfası. `since` (epoch ms) yalnızca ilk turda
    /// kullanılır: daha eski iletiler indirilmez.
    async fn message_delta(&self, folder_id: &str, link: Option<&str>, since: Option<i64>) -> DomainResult<MessagePage>;

    /// İletinin ham MIME içeriği, akış olarak.
    async fn download_mime(&self, message_id: &str) -> DomainResult<BoxedAsyncRead>;

    /// Bayrakları değiştirir (`answered`/`forwarded` Graph'ta yazılamaz, yok sayılır).
    async fn update_flags(&self, message_id: &str, change: &FlagChange) -> DomainResult<()>;

    /// İletiyi taşır; yeni (değişmez kimlik kullanıldığından genellikle aynı) kimliği döndürür.
    async fn move_message(&self, message_id: &str, destination_folder_id: &str) -> DomainResult<String>;

    /// Ham MIME iletisini gönderir; sunucu Gönderilmiş Öğeler'e kendisi kaydeder.
    async fn send_mime(&self, message: BoxedAsyncRead, size: u64) -> DomainResult<()>;
}
