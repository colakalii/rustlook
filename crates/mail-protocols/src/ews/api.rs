//! Senkronizasyon motorunun gördüğü EWS portu.

use rustlook_core::DomainResult;
use rustlook_core::model::{FlagChange, FolderRole, MessageFlags};
use rustlook_core::ports::BoxedAsyncRead;
use tokio::io::AsyncWrite;

/// Sunucudaki klasör.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EwsFolder {
    /// `FolderId/@Id`.
    pub id: String,
    /// `ParentFolderId/@Id`.
    pub parent_id: Option<String>,
    /// Görünen ad.
    pub display_name: String,
    /// `FolderClass` (yalnızca `IPF.Note` posta klasörleri senkronize edilir).
    pub folder_class: Option<String>,
}

/// `SyncFolderHierarchy` sayfası.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchyPage {
    /// Eklenen veya değişen klasörler.
    pub changed: Vec<EwsFolder>,
    /// Silinen klasörler.
    pub removed: Vec<String>,
    /// Yeni eşitleme durumu.
    pub sync_state: String,
    /// Bu turdaki son sayfa mı?
    pub last_page: bool,
}

/// İleti durumu (içerik değil).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EwsItem {
    /// `ItemId/@Id`.
    pub id: String,
    /// Bayraklar (`IsRead`, `Flag/FlagStatus`).
    pub flags: MessageFlags,
    /// `DateTimeReceived` (epoch ms).
    pub received_at: Option<i64>,
}

/// `SyncFolderItems` sayfası.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemsPage {
    /// Eklenen veya değişen öğeler.
    pub changed: Vec<EwsItem>,
    /// Yalnızca okundu bilgisi değişenler (`ReadFlagChange`).
    pub read_changes: Vec<(String, bool)>,
    /// Silinen öğeler.
    pub removed: Vec<String>,
    /// Yeni eşitleme durumu.
    pub sync_state: String,
    /// Bu turdaki son sayfa mı?
    pub last_page: bool,
}

/// Exchange Web Services posta işlemleri.
#[async_trait::async_trait]
pub trait EwsApi: Send + Sync + 'static {
    /// Klasör ağacı değişiklikleri; `state` yoksa baştan.
    async fn sync_hierarchy(&self, state: Option<&str>) -> DomainResult<HierarchyPage>;

    /// Bilinen klasörlerin sunucu kimlikleri.
    async fn distinguished_folders(&self) -> DomainResult<Vec<(FolderRole, String)>>;

    /// Klasör içeriği değişiklikleri.
    async fn sync_items(&self, folder_id: &str, state: Option<&str>) -> DomainResult<ItemsPage>;

    /// Öğelerin güncel bayrakları (`ReadFlagChange` yalnızca okundu bilgisini
    /// taşıdığı için diğer bayraklar buradan okunur). Bulunamayanlar atlanır.
    async fn item_states(&self, item_ids: &[String]) -> DomainResult<Vec<EwsItem>>;

    /// İletinin MIME içeriğini çözerek `sink`'e yazar; yazılan bayt sayısını döndürür.
    async fn download_mime(&self, item_id: &str, sink: &mut (dyn AsyncWrite + Send + Unpin)) -> DomainResult<u64>;

    /// Bayrakları değiştirir.
    async fn update_flags(&self, item_id: &str, change: &FlagChange) -> DomainResult<()>;

    /// Taşır; yeni `ItemId`'yi döndürür (EWS'te taşımada kimlik değişir).
    async fn move_item(&self, item_id: &str, destination_folder_id: &str) -> DomainResult<String>;

    /// Ham MIME iletisini gönderir ve Gönderilmiş Öğeler'e kaydeder.
    async fn send_mime(&self, message: BoxedAsyncRead, size: u64) -> DomainResult<()>;
}
