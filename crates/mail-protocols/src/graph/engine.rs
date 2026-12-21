//! Graph motorunu ortak bulut işçisine ([`crate::cloud::CloudWorker`]) bağlar.

use super::api::GraphApi;
use super::sync::GraphSynchronizer;
use crate::cloud::{DeltaEngine, ItemCommands};
use rustlook_core::DomainResult;
use rustlook_core::model::{FlagChange, SyncFolder};
use rustlook_core::ports::BoxedAsyncRead;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Graph hesabının senkronizasyon motoru + öğe komutları.
pub struct GraphEngine {
    api: Arc<dyn GraphApi>,
    sync: GraphSynchronizer,
}

impl std::fmt::Debug for GraphEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphEngine").field("sync", &self.sync).finish_non_exhaustive()
    }
}

impl GraphEngine {
    /// Yeni motor.
    #[must_use]
    pub fn new(api: Arc<dyn GraphApi>, sync: GraphSynchronizer) -> Self {
        Self { api, sync }
    }
}

#[async_trait::async_trait]
impl DeltaEngine for GraphEngine {
    async fn sync_tree(&self) -> DomainResult<Vec<SyncFolder>> {
        self.sync.sync_folder_tree(self.api.as_ref()).await
    }

    async fn sync_folder(&self, folder: &SyncFolder, cancel: &CancellationToken) -> DomainResult<()> {
        let report = self.sync.sync_folder(self.api.as_ref(), folder, cancel).await?;
        tracing::debug!(folder = %folder.id, ?report, "Graph klasörü senkronize edildi");
        Ok(())
    }
}

#[async_trait::async_trait]
impl ItemCommands for GraphEngine {
    async fn set_flags(&self, item_id: &str, change: &FlagChange) -> DomainResult<()> {
        self.api.update_flags(item_id, change).await
    }

    async fn move_item(&self, item_id: &str, destination_folder_id: &str) -> DomainResult<String> {
        self.api.move_message(item_id, destination_folder_id).await
    }

    async fn send(&self, message: BoxedAsyncRead, size: u64) -> DomainResult<()> {
        self.api.send_mime(message, size).await
    }

    fn mime_send_limit(&self) -> Option<u64> {
        Some(super::MAX_MIME_SEND)
    }
}
