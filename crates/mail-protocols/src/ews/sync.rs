//! EWS → yerel depo senkronizasyonu.
//!
//! Klasör ağacı `SyncFolderHierarchy`, klasör içerikleri `SyncFolderItems` ile
//! izlenir. Her sayfadan sonra `SyncState` depoya yazılır: kopan tur kaldığı
//! sayfadan sürer. Durum geçersizse (`ErrorInvalidSyncStateData`) imleç silinip
//! tur baştan yapılır; iletiler sunucu kimliğiyle eşlendiği için tekrar oluşmaz.
//! MIME içeriği bellekte toplanmadan doğrudan şifreli blob deposuna akar.

use super::api::{EwsApi, EwsFolder, EwsItem};
use crate::cloud::{RemoteFolder, apply_remote_folders};
use crate::ingest::blob_sink::{finish_blob_writer, spawn_blob_writer};
use crate::ingest::{RemoteMeta, parse_stored};
use futures::StreamExt;
use rustlook_core::ids::AccountId;
use rustlook_core::model::{CursorKind, FolderRole, MessageFlags, NewMessage, RemoteItemUpdate, SyncFolder};
use rustlook_core::ports::{Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use parser_engine::ParseLimits;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// EWS senkronizasyon ayarları.
#[derive(Debug, Clone)]
pub struct EwsSyncOptions {
    /// Eşzamanlı MIME indirme.
    pub download_parallelism: usize,
    /// MIME sınırları.
    pub limits: ParseLimits,
}

impl Default for EwsSyncOptions {
    fn default() -> Self {
        Self {
            download_parallelism: 4,
            limits: ParseLimits::default(),
        }
    }
}

/// Tek klasör turunun özeti.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EwsFolderReport {
    /// İşlenen sayfa.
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

/// Posta klasörü mü? (Takvim, kişiler, görevler vb. PIM katmanına aittir.)
fn is_mail_folder(folder: &EwsFolder) -> bool {
    folder.folder_class.as_deref().is_none_or(|class| class == "IPF.Note" || class.starts_with("IPF.Note."))
}

/// EWS senkronizasyon motoru.
pub struct EwsSynchronizer {
    store: Arc<dyn MailSyncStore>,
    clock: Arc<dyn Clock>,
    account_id: AccountId,
    options: EwsSyncOptions,
}

impl std::fmt::Debug for EwsSynchronizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EwsSynchronizer")
            .field("account_id", &self.account_id)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl EwsSynchronizer {
    /// Yeni motor.
    #[must_use]
    pub fn new(store: Arc<dyn MailSyncStore>, clock: Arc<dyn Clock>, account_id: AccountId, options: EwsSyncOptions) -> Self {
        Self {
            store,
            clock,
            account_id,
            options,
        }
    }

    /// Klasör ağacını eşler; güncel yerel klasörleri döndürür.
    ///
    /// # Errors
    /// Ağ, kimlik veya depolama hatası.
    pub async fn sync_folder_tree(&self, api: &dyn EwsApi) -> DomainResult<Vec<SyncFolder>> {
        let resource = self.account_id.as_uuid();
        let roles: HashMap<String, FolderRole> =
            api.distinguished_folders().await?.into_iter().map(|(role, id)| (id, role)).collect();
        let mut state = self.store.sync_cursor(self.account_id, CursorKind::FolderTree, resource).await?;
        let mut restarted = false;
        loop {
            let page = match api.sync_hierarchy(state.as_deref()).await {
                Ok(page) => page,
                Err(DomainError::Conflict(_)) if !restarted => {
                    restarted = true;
                    state = None;
                    self.store.save_sync_cursor(self.account_id, CursorKind::FolderTree, resource, None).await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let remote: Vec<RemoteFolder<'_>> = page
                .changed
                .iter()
                .filter(|f| is_mail_folder(f) || roles.contains_key(&f.id))
                .map(|f| RemoteFolder {
                    id: &f.id,
                    parent_id: f.parent_id.as_deref(),
                    name: &f.display_name,
                })
                .collect();
            apply_remote_folders(self.store.as_ref(), self.account_id, &remote, &roles).await?;
            if !page.removed.is_empty() {
                tracing::info!(count = page.removed.len(), "EWS klasörleri sunucuda silindi; yerelde korunuyor");
            }
            self.store
                .save_sync_cursor(self.account_id, CursorKind::FolderTree, resource, Some(page.sync_state.clone()))
                .await?;
            if page.last_page {
                break;
            }
            state = Some(page.sync_state);
        }
        self.store.sync_folders(self.account_id).await
    }

    /// Tek klasörün içeriğini eşler.
    ///
    /// # Errors
    /// Ağ, kimlik veya depolama hatası.
    pub async fn sync_folder(
        &self,
        api: &dyn EwsApi,
        folder: &SyncFolder,
        cancel: &CancellationToken,
    ) -> DomainResult<EwsFolderReport> {
        let Some(remote) = folder.remote_id.as_deref() else {
            return Ok(EwsFolderReport::default());
        };
        let resource = folder.id.as_uuid();
        let mut state = self.store.sync_cursor(self.account_id, CursorKind::Folder, resource).await?;
        let mut report = EwsFolderReport::default();
        let mut restarted = false;
        loop {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }
            let page = match api.sync_items(remote, state.as_deref()).await {
                Ok(page) => page,
                Err(DomainError::Conflict(_)) if !restarted => {
                    restarted = true;
                    state = None;
                    self.store.save_sync_cursor(self.account_id, CursorKind::Folder, resource, None).await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            report.pages += 1;
            let mut items = page.changed;
            // ReadFlagChange yalnızca okundu bilgisini taşır; öteki bayraklar ezilmesin diye güncel durum okunur.
            let read_only: Vec<String> = page
                .read_changes
                .iter()
                .filter(|(id, _)| !items.iter().any(|i| &i.id == id))
                .map(|(id, _)| id.clone())
                .collect();
            items.extend(api.item_states(&read_only).await?);
            let received: HashMap<String, (MessageFlags, Option<i64>)> =
                items.iter().map(|item| (item.id.clone(), (item.flags, item.received_at))).collect();
            let updates = items
                .iter()
                .map(|item: &EwsItem| RemoteItemUpdate {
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
                // Durum ilerletilmez: sayfa yeniden gelir, inenler tekrar inmez.
                return Err(error);
            }
            if !page.removed.is_empty() {
                report.removed += self.store.remove_remote_ids(folder.id, page.removed).await?;
            }
            self.store
                .save_sync_cursor(self.account_id, CursorKind::Folder, resource, Some(page.sync_state.clone()))
                .await?;
            if page.last_page {
                return Ok(report);
            }
            state = Some(page.sync_state);
        }
    }

    /// Tek iletiyi akışla blob deposuna indirip ayrıştırır.
    async fn fetch(&self, api: &dyn EwsApi, id: &str, meta: RemoteMeta, now: i64) -> DomainResult<NewMessage> {
        let mut writer = spawn_blob_writer(Arc::clone(&self.store));
        api.download_mime(id, &mut writer).await?;
        let blob = finish_blob_writer(writer).await?;
        let mut message = parse_stored(&self.store, &blob, meta, &self.options.limits, now).await?;
        message.remote_uid = None;
        message.remote_id = Some(id.to_owned());
        Ok(message)
    }

    /// Yeni iletileri eşzamanlı indirir. Geçici hata (ağ, kimlik) ikinci değer
    /// olarak döner; o durumda durum ilerletilmemeli.
    async fn download(
        &self,
        api: &dyn EwsApi,
        ids: &[String],
        received: &HashMap<String, (MessageFlags, Option<i64>)>,
        report: &mut EwsFolderReport,
    ) -> (Vec<NewMessage>, Option<DomainError>) {
        let now = self.clock.now_ms();
        let results: Vec<(String, DomainResult<NewMessage>)> = futures::stream::iter(ids.iter().cloned())
            .map(|id| {
                let (flags, received_at) = received.get(&id).copied().unwrap_or_default();
                let meta = RemoteMeta {
                    uid: 0,
                    flags,
                    modseq: None,
                    received_at,
                    size: 0,
                };
                async move {
                    let result = self.fetch(api, &id, meta, now).await;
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
                    tracing::warn!(%id, %error, "EWS iletisi indirilemedi");
                    report.failed += 1;
                }
            }
        }
        (out, fatal)
    }
}
