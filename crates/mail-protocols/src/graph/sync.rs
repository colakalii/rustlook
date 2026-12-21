//! Microsoft Graph → yerel depo senkronizasyonu.
//!
//! Klasör ağacı ve her klasörün içeriği delta sorgularıyla izlenir. Her sayfa
//! işlendikten sonra devam bağlantısı (`nextLink`/`deltaLink`) depoya yazılır:
//! kopan senkronizasyon baştan değil, kaldığı sayfadan sürer. Bağlantının süresi
//! dolarsa (HTTP 410) imleç silinip tur baştan yapılır; iletiler değişmez
//! kimlikle eşlendiği için tekrar oluşmaz.

use super::api::{DeltaNext, GraphApi, GraphFolder};
use crate::cloud::{RemoteFolder, apply_remote_folders};
use crate::ingest::{RemoteMeta, ingest_full};
use futures::StreamExt;
use rustlook_core::ids::AccountId;
use rustlook_core::model::{CursorKind, FolderRole, NewMessage, RemoteItemUpdate, SyncFolder};
use rustlook_core::ports::{Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use parser_engine::ParseLimits;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Graph senkronizasyon ayarları.
#[derive(Debug, Clone)]
pub struct GraphSyncOptions {
    /// İlk turda yalnızca son N günün iletileri (`None` = hepsi).
    pub initial_days: Option<u32>,
    /// Eşzamanlı MIME indirme.
    pub download_parallelism: usize,
    /// MIME sınırları.
    pub limits: ParseLimits,
}

impl Default for GraphSyncOptions {
    fn default() -> Self {
        Self {
            initial_days: None,
            download_parallelism: 4,
            limits: ParseLimits::default(),
        }
    }
}

/// Tek klasör turunun özeti.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphFolderReport {
    /// İşlenen delta sayfası.
    pub pages: usize,
    /// İndirilen yeni ileti.
    pub downloaded: usize,
    /// Bayrağı/klasörü güncellenen veya zaten bilinen ileti.
    pub updated: usize,
    /// Kaldırılan ileti.
    pub removed: u64,
    /// Kalıcı olarak indirilemeyen (ör. bu arada silinmiş).
    pub failed: usize,
}

/// Graph senkronizasyon motoru.
pub struct GraphSynchronizer {
    store: Arc<dyn MailSyncStore>,
    clock: Arc<dyn Clock>,
    account_id: AccountId,
    options: GraphSyncOptions,
}

impl std::fmt::Debug for GraphSynchronizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphSynchronizer")
            .field("account_id", &self.account_id)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl GraphSynchronizer {
    /// Yeni motor.
    #[must_use]
    pub fn new(store: Arc<dyn MailSyncStore>, clock: Arc<dyn Clock>, account_id: AccountId, options: GraphSyncOptions) -> Self {
        Self {
            store,
            clock,
            account_id,
            options,
        }
    }

    /// Hesap.
    #[must_use]
    pub const fn account_id(&self) -> AccountId {
        self.account_id
    }

    /// Depo.
    #[must_use]
    pub fn store(&self) -> &Arc<dyn MailSyncStore> {
        &self.store
    }

    /// Klasör ağacını eşler; güncel yerel klasörleri döndürür.
    ///
    /// # Errors
    /// Ağ, kimlik veya depolama hatası.
    pub async fn sync_folder_tree(&self, api: &dyn GraphApi) -> DomainResult<Vec<SyncFolder>> {
        let resource = self.account_id.as_uuid();
        let roles: HashMap<String, FolderRole> =
            api.well_known_folders().await?.into_iter().map(|(role, id)| (id, role)).collect();
        let mut link = self.store.sync_cursor(self.account_id, CursorKind::FolderTree, resource).await?;
        let mut restarted = false;
        loop {
            let page = match api.folder_delta(link.as_deref()).await {
                Ok(page) => page,
                Err(DomainError::Conflict(_)) if !restarted => {
                    restarted = true;
                    link = None;
                    self.store.save_sync_cursor(self.account_id, CursorKind::FolderTree, resource, None).await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            self.apply_folders(&page.changed, &roles).await?;
            if !page.removed.is_empty() {
                tracing::info!(count = page.removed.len(), "Graph klasörleri sunucuda silindi; yerelde korunuyor");
            }
            let done = matches!(page.next, DeltaNext::Done(_));
            let next = page.next.link().to_owned();
            self.store
                .save_sync_cursor(self.account_id, CursorKind::FolderTree, resource, Some(next.clone()))
                .await?;
            if done {
                break;
            }
            link = Some(next);
        }
        self.store.sync_folders(self.account_id).await
    }

    async fn apply_folders(&self, folders: &[GraphFolder], roles: &HashMap<String, FolderRole>) -> DomainResult<()> {
        let remote: Vec<RemoteFolder<'_>> = folders
            .iter()
            .map(|f| RemoteFolder {
                id: &f.id,
                parent_id: f.parent_id.as_deref(),
                name: &f.display_name,
            })
            .collect();
        apply_remote_folders(self.store.as_ref(), self.account_id, &remote, roles).await
    }

    /// Tek klasörün içeriğini delta ile eşler.
    ///
    /// # Errors
    /// Ağ, kimlik veya depolama hatası.
    pub async fn sync_folder(
        &self,
        api: &dyn GraphApi,
        folder: &SyncFolder,
        cancel: &CancellationToken,
    ) -> DomainResult<GraphFolderReport> {
        let Some(remote) = folder.remote_id.as_deref() else {
            return Ok(GraphFolderReport::default());
        };
        let resource = folder.id.as_uuid();
        let since = self
            .options
            .initial_days
            .map(|days| self.clock.now_ms().saturating_sub(i64::from(days).saturating_mul(DAY_MS)));
        let mut link = self.store.sync_cursor(self.account_id, CursorKind::Folder, resource).await?;
        let mut report = GraphFolderReport::default();
        let mut restarted = false;
        loop {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }
            let page = match api.message_delta(remote, link.as_deref(), since).await {
                Ok(page) => page,
                Err(DomainError::Conflict(_)) if !restarted => {
                    restarted = true;
                    link = None;
                    self.store.save_sync_cursor(self.account_id, CursorKind::Folder, resource, None).await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            report.pages += 1;
            let received: HashMap<String, (rustlook_core::model::MessageFlags, Option<i64>)> = page
                .changed
                .iter()
                .map(|item| (item.id.clone(), (item.flags, item.received_at)))
                .collect();
            let updates = page
                .changed
                .iter()
                .map(|item| RemoteItemUpdate {
                    remote_id: item.id.clone(),
                    flags: item.flags,
                })
                .collect();
            let missing = self.store.apply_remote_items(self.account_id, folder.id, updates).await?;
            report.updated += received.len().saturating_sub(missing.len());
            let (fresh, fatal) = self.download(api, &missing, &received, &mut report).await;
            if !fresh.is_empty() {
                report.downloaded += fresh.len();
                self.store.ingest_messages(self.account_id, folder.id, fresh).await?;
            }
            if let Some(error) = fatal {
                // İmleç ilerletilmez: sayfa sonraki turda yeniden işlenir, inenler tekrar inmez.
                return Err(error);
            }
            if !page.removed.is_empty() {
                report.removed += self.store.remove_remote_ids(folder.id, page.removed).await?;
            }
            let done = matches!(page.next, DeltaNext::Done(_));
            let next = page.next.link().to_owned();
            self.store
                .save_sync_cursor(self.account_id, CursorKind::Folder, resource, Some(next.clone()))
                .await?;
            if done {
                return Ok(report);
            }
            link = Some(next);
        }
    }

    /// Yeni iletilerin MIME içeriğini eşzamanlı indirip ayrıştırır. Geçici bir
    /// hata (ağ, kimlik) ikinci değer olarak döner; o durumda imleç ilerletilmemeli.
    async fn download(
        &self,
        api: &dyn GraphApi,
        ids: &[String],
        received: &HashMap<String, (rustlook_core::model::MessageFlags, Option<i64>)>,
        report: &mut GraphFolderReport,
    ) -> (Vec<NewMessage>, Option<DomainError>) {
        let now = self.clock.now_ms();
        let results: Vec<(String, DomainResult<NewMessage>)> = futures::stream::iter(ids.iter().cloned())
            .map(|id| {
                let (flags, received_at) = received.get(&id).copied().unwrap_or_default();
                async move {
                    let meta = RemoteMeta {
                        uid: 0,
                        flags,
                        modseq: None,
                        received_at,
                        size: 0,
                    };
                    let result = async {
                        let raw = api.download_mime(&id).await?;
                        let mut message = ingest_full(&self.store, raw, meta, &self.options.limits, now).await?;
                        message.remote_uid = None;
                        message.remote_id = Some(id.clone());
                        Ok(message)
                    }
                    .await;
                    (id, result)
                }
            })
            .buffer_unordered(self.options.download_parallelism.max(1))
            .collect()
            .await;
        let mut out = Vec::with_capacity(results.len());
        let mut fatal = None;
        for (id, result) in results {
            match result {
                Ok(message) => out.push(message),
                Err(error @ (DomainError::Network(_) | DomainError::AuthRequired(_) | DomainError::Cancelled)) => {
                    fatal.get_or_insert(error);
                }
                Err(error) => {
                    // Ör. ileti bu arada silindi (404): atlanır.
                    tracing::warn!(%id, %error, "Graph iletisi indirilemedi");
                    report.failed += 1;
                }
            }
        }
        (out, fatal)
    }
}
