//! Senkronizasyon motorlarının yerel depoya açılan portu.
//!
//! `mail-protocols` (IMAP/SMTP motorları) yalnızca bu trait'i bilir; üretim
//! uygulaması `storage-sync` içindedir. Böylece protokol motorları sahte bir
//! depoyla, depo da sahte bir protokolle ayrı ayrı test edilir.

use crate::DomainResult;
use crate::ids::{AccountId, CommandId, FolderId, MessageId};
use crate::model::{
    BlobHash, BlobRef, CommandResult, CommandState, CursorKind, FolderSyncState, LeasedCommand, NewFolder,
    NewMessage, OpKind, Pop3Seen, RemoteFlagUpdate, RemoteItemUpdate, RemoteLocation, SyncFolder,
};
use std::pin::Pin;
use tokio::io::AsyncRead;

/// Kutulanmış, gönderilebilir okuma akışı.
pub type BoxedAsyncRead = Pin<Box<dyn AsyncRead + Send>>;

/// Protokol motorlarının ihtiyaç duyduğu depo işlemleri.
///
/// Yazma işlemlerinin tamamı idempotenttir: aynı sunucu yanıtını iki kez
/// uygulamak (ör. bağlantı koptuktan sonra yeniden senkronizasyon) güvenlidir.
#[async_trait::async_trait]
pub trait MailSyncStore: Send + Sync + 'static {
    /// Hesabın yerel klasörleri ve senkronizasyon durumları.
    async fn sync_folders(&self, account_id: AccountId) -> DomainResult<Vec<SyncFolder>>;

    /// Sunucudan gelen klasörü ekler/günceller.
    async fn upsert_folder(&self, folder: NewFolder) -> DomainResult<()>;

    /// Klasörün senkronizasyon durumunu kaydeder.
    async fn save_folder_state(&self, folder_id: FolderId, state: FolderSyncState) -> DomainResult<()>;

    /// `UIDVALIDITY` değişti: klasördeki UID'li tüm e-postaları ve durumu siler.
    /// Silinen e-posta sayısını döndürür.
    async fn reset_folder(&self, folder_id: FolderId) -> DomainResult<u64>;

    /// Klasörde bilinen UID'ler (QRESYNC olmayan sunucularda silinenleri bulmak için).
    async fn known_uids(&self, folder_id: FolderId) -> DomainResult<Vec<u32>>;

    /// Sunucudan gelen e-postaları uygular (UPSERT).
    async fn ingest_messages(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        messages: Vec<NewMessage>,
    ) -> DomainResult<Vec<MessageId>>;

    /// Sunucudaki bayrak değişikliklerini uygular. Bekleyen yerel komutu olan
    /// e-postalarda yerel değer korunur. Güncellenen e-posta sayısını döndürür.
    async fn apply_remote_flags(&self, folder_id: FolderId, updates: Vec<RemoteFlagUpdate>) -> DomainResult<u64>;

    /// Sunucuda silinmiş (EXPUNGE/VANISHED) UID'leri yerelden kaldırır.
    async fn remove_remote_messages(&self, folder_id: FolderId, uids: Vec<u32>) -> DomainResult<u64>;

    /// Bir e-postanın sunucudaki yeri.
    async fn remote_location(&self, message_id: MessageId) -> DomainResult<RemoteLocation>;

    /// Çalıştırılmaya hazır komutları kiralar; yalnızca `op_kinds` türleri (boş = hepsi).
    async fn lease_commands(
        &self,
        account_id: AccountId,
        owner: &str,
        limit: u32,
        op_kinds: &[OpKind],
    ) -> DomainResult<Vec<LeasedCommand>>;

    /// Kiralanmış komutun sonucunu bildirir.
    async fn complete_command(
        &self,
        command_id: CommandId,
        owner: &str,
        result: CommandResult,
    ) -> DomainResult<CommandState>;

    /// Akışı şifreli blob olarak saklar ve kaydeder.
    async fn store_blob(&self, reader: BoxedAsyncRead) -> DomainResult<BlobRef>;

    /// Blob'u çözülmüş akış olarak açar.
    async fn open_blob(&self, hash: BlobHash) -> DomainResult<BoxedAsyncRead>;

    /// Şimdiye kadar commit edilmiş her şeyi elektrik kesintisine karşı kalıcı
    /// kılar. Sunucudan geri dönüşü olmayan silme (POP3 `DELE`) öncesinde çağrılır.
    async fn make_durable(&self) -> DomainResult<()>;

    /// POP3: hesabın UIDL defteri.
    async fn pop3_ledger(&self, account_id: AccountId) -> DomainResult<Vec<Pop3Seen>>;

    /// POP3: e-postaları uygular ve UIDL'lerini aynı işlemde deftere yazar.
    /// `messages` öğeleri `(uidl, e-posta)` çiftleridir.
    async fn ingest_pop3(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        messages: Vec<(String, NewMessage)>,
    ) -> DomainResult<Vec<MessageId>>;

    /// POP3: sunucudan silinmiş UIDL'leri defterden çıkarır (yerel e-postalar kalır).
    async fn forget_pop3(&self, account_id: AccountId, uidls: Vec<String>) -> DomainResult<u64>;

    /// Opak senkronizasyon imleci (Graph `deltaLink`, EWS `SyncState`).
    async fn sync_cursor(&self, account_id: AccountId, kind: CursorKind, resource: uuid::Uuid)
    -> DomainResult<Option<String>>;

    /// İmleci kaydeder; `None` siler (sonraki senkronizasyon baştan başlar).
    async fn save_sync_cursor(
        &self,
        account_id: AccountId,
        kind: CursorKind,
        resource: uuid::Uuid,
        cursor: Option<String>,
    ) -> DomainResult<()>;

    /// Graph/EWS: sunucu kimliğiyle bilinen e-postaların bayraklarını ve klasörünü
    /// günceller (sunucuda taşınmış olabilir). Yerelde bulunamayan kimlikleri
    /// döndürür; bunların içeriği indirilmelidir.
    async fn apply_remote_items(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        updates: Vec<RemoteItemUpdate>,
    ) -> DomainResult<Vec<String>>;

    /// Graph/EWS: klasörden silinmiş (veya başka klasöre taşınmış) kimlikleri kaldırır.
    /// Yalnızca hâlâ bu klasörde olan e-postalar silinir.
    async fn remove_remote_ids(&self, folder_id: FolderId, remote_ids: Vec<String>) -> DomainResult<u64>;
}
