//! [`MailSyncStore`] portunun üretim uygulaması: protokol motorları depoya
//! yalnızca bu cephe üzerinden erişir.

use crate::storage::Storage;
use rustlook_core::DomainResult;
use rustlook_core::ids::{AccountId, CommandId, FolderId, MessageId};
use rustlook_core::model::{
    BlobHash, BlobRef, CommandResult, CommandState, CursorKind, FolderSyncState, LeasedCommand, NewFolder,
    NewMessage, OpKind, Pop3Seen, RemoteFlagUpdate, RemoteItemUpdate, RemoteLocation, SyncFolder,
};
use rustlook_core::ports::{BoxedAsyncRead, MailSyncStore};

#[async_trait::async_trait]
impl MailSyncStore for Storage {
    async fn sync_folders(&self, account_id: AccountId) -> DomainResult<Vec<SyncFolder>> {
        self.read().sync_folders(account_id).await
    }

    async fn upsert_folder(&self, folder: NewFolder) -> DomainResult<()> {
        self.writer().upsert_folder(folder).await
    }

    async fn save_folder_state(&self, folder_id: FolderId, state: FolderSyncState) -> DomainResult<()> {
        self.writer().save_folder_state(folder_id, state).await
    }

    async fn reset_folder(&self, folder_id: FolderId) -> DomainResult<u64> {
        self.writer().reset_folder(folder_id).await
    }

    async fn known_uids(&self, folder_id: FolderId) -> DomainResult<Vec<u32>> {
        self.read().known_uids(folder_id).await
    }

    async fn ingest_messages(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        messages: Vec<NewMessage>,
    ) -> DomainResult<Vec<MessageId>> {
        self.writer().ingest_messages(account_id, folder_id, messages).await
    }

    async fn apply_remote_flags(&self, folder_id: FolderId, updates: Vec<RemoteFlagUpdate>) -> DomainResult<u64> {
        self.writer().apply_remote_flags(folder_id, updates).await
    }

    async fn remove_remote_messages(&self, folder_id: FolderId, uids: Vec<u32>) -> DomainResult<u64> {
        self.writer().remove_remote_messages(folder_id, uids).await
    }

    async fn remote_location(&self, message_id: MessageId) -> DomainResult<RemoteLocation> {
        self.read().remote_location(message_id).await
    }

    async fn lease_commands(
        &self,
        account_id: AccountId,
        owner: &str,
        limit: u32,
        op_kinds: &[OpKind],
    ) -> DomainResult<Vec<LeasedCommand>> {
        self.writer().lease_commands_of(account_id, owner, limit, op_kinds).await
    }

    async fn complete_command(
        &self,
        command_id: CommandId,
        owner: &str,
        result: CommandResult,
    ) -> DomainResult<CommandState> {
        self.writer().complete_command(command_id, owner, result).await
    }

    async fn store_blob(&self, reader: BoxedAsyncRead) -> DomainResult<BlobRef> {
        Storage::store_blob(self, reader).await
    }

    async fn open_blob(&self, hash: BlobHash) -> DomainResult<BoxedAsyncRead> {
        let reader = self.blobs().open_reader(&hash).await?;
        Ok(Box::pin(reader))
    }

    async fn make_durable(&self) -> DomainResult<()> {
        self.writer().make_durable().await
    }

    async fn pop3_ledger(&self, account_id: AccountId) -> DomainResult<Vec<Pop3Seen>> {
        self.read().pop3_ledger(account_id).await
    }

    async fn ingest_pop3(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        messages: Vec<(String, NewMessage)>,
    ) -> DomainResult<Vec<MessageId>> {
        self.writer().ingest_pop3(account_id, folder_id, messages).await
    }

    async fn forget_pop3(&self, account_id: AccountId, uidls: Vec<String>) -> DomainResult<u64> {
        self.writer().forget_pop3(account_id, uidls).await
    }

    async fn sync_cursor(
        &self,
        account_id: AccountId,
        kind: CursorKind,
        resource: uuid::Uuid,
    ) -> DomainResult<Option<String>> {
        self.read().sync_cursor(account_id, kind, resource).await
    }

    async fn save_sync_cursor(
        &self,
        account_id: AccountId,
        kind: CursorKind,
        resource: uuid::Uuid,
        cursor: Option<String>,
    ) -> DomainResult<()> {
        self.writer().save_sync_cursor(account_id, kind, resource, cursor).await
    }

    async fn apply_remote_items(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        updates: Vec<RemoteItemUpdate>,
    ) -> DomainResult<Vec<String>> {
        self.writer().apply_remote_items(account_id, folder_id, updates).await
    }

    async fn remove_remote_ids(&self, folder_id: FolderId, remote_ids: Vec<String>) -> DomainResult<u64> {
        self.writer().remove_remote_ids(folder_id, remote_ids).await
    }
}
