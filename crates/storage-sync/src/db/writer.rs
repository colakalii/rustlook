//! Tek yazıcı aktör (Single-Writer Actor).
//!
//! Tüm yazımlar tek bir SQLite bağlantısına sahip bu aktörden geçer:
//!
//! 1. İstekler bounded `mpsc` kanalından gelir; kanal doluysa göndericiler bekler (backpressure).
//! 2. Aktör kuyruktaki istekleri en fazla `writer_max_batch` adede kadar toplar ve
//!    tek bir `BEGIN IMMEDIATE` işleminde uygular (grup commit: fsync sayısı azalır).
//! 3. Her istek kendi `SAVEPOINT`'inde çalışır; hata veren yalnızca kendisini geri alır.
//! 4. Commit'ten **sonra** yanıtlar `oneshot` ile döner ve olaylar `broadcast` ile yayınlanır.
//!    Commit başarısızsa gruptaki her istek hatayı alır ve hiçbir olay yayınlanmaz.

use super::ops::{self, Applied, OpContext, RecoveryReport, WriteOp, WriteOutcome};
use crate::blob::BlobStore;
use crate::error::db_err;
use rustlook_core::ids::{AccountId, CommandId, FolderId, ImportRunId, MessageId};
use rustlook_core::model::{
    ImportRun, ImportRunState, ImportedItem,
    BlobHash, BlobRef, CommandResult, CommandState, CursorKind, FlagChange, FolderSyncState, LeasedCommand,
    NewAccount, NewCommand, NewFolder, NewMessage, OpKind, RemoteFlagUpdate, RemoteItemUpdate,
};
use rustlook_core::ports::Clock;
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::{Connection, SqliteConnection};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

struct Envelope {
    op: WriteOp,
    reply: oneshot::Sender<DomainResult<WriteOutcome>>,
}

/// Yazıcı aktöre istek göndermek için klonlanabilir tutamaç.
#[derive(Clone, Debug)]
pub struct WriterHandle {
    tx: mpsc::Sender<Envelope>,
}

fn unexpected(outcome: &WriteOutcome) -> DomainError {
    DomainError::Integrity(format!("yazıcıdan beklenmeyen sonuç: {outcome:?}"))
}

impl WriterHandle {
    /// İşlemi kuyruğa koyar ve commit edilmiş sonucunu bekler.
    ///
    /// # Errors
    /// İşlemin kendi hatası; aktör kapanmışsa [`DomainError::Shutdown`].
    pub async fn execute(&self, op: WriteOp) -> DomainResult<WriteOutcome> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Envelope { op, reply })
            .await
            .map_err(|_| DomainError::Shutdown("db-writer"))?;
        rx.await.map_err(|_| DomainError::Shutdown("db-writer"))?
    }

    async fn execute_done(&self, op: WriteOp) -> DomainResult<()> {
        match self.execute(op).await? {
            WriteOutcome::Done => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    async fn execute_messages(&self, op: WriteOp) -> DomainResult<Vec<MessageId>> {
        match self.execute(op).await? {
            WriteOutcome::Messages(ids) => Ok(ids),
            other => Err(unexpected(&other)),
        }
    }

    async fn execute_count(&self, op: WriteOp) -> DomainResult<u64> {
        match self.execute(op).await? {
            WriteOutcome::Count(n) => Ok(n),
            other => Err(unexpected(&other)),
        }
    }

    /// Hesap ekler veya günceller.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn upsert_account(&self, account: NewAccount) -> DomainResult<()> {
        self.execute_done(WriteOp::UpsertAccount(account)).await
    }

    /// Hesabı ve tüm verisini siler.
    ///
    /// # Errors
    /// Hesap yoksa [`DomainError::NotFound`].
    pub async fn delete_account(&self, id: AccountId) -> DomainResult<()> {
        self.execute_done(WriteOp::DeleteAccount(id)).await
    }

    /// Klasör ekler veya günceller.
    ///
    /// # Errors
    /// Döngü, hesap uyuşmazlığı veya rol çakışması.
    pub async fn upsert_folder(&self, folder: NewFolder) -> DomainResult<()> {
        self.execute_done(WriteOp::UpsertFolder(folder)).await
    }

    /// Özel (kullanıcı) klasörü ve alt klasörlerini siler; içlerindeki
    /// iletiler de silinir (önce taşınmaları uygulama katmanının işidir).
    ///
    /// # Errors
    /// Klasör yoksa veya özel bir klasör değilse (Gelen Kutusu vb. silinemez).
    pub async fn delete_folder(&self, id: FolderId) -> DomainResult<()> {
        self.execute_done(WriteOp::DeleteFolder(id)).await
    }

    /// Sunucudan gelen e-postaları uygular; girdi sırasıyla e-posta kimliklerini döndürür.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası (parti bütünüyle geri alınır).
    pub async fn ingest_messages(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        messages: Vec<NewMessage>,
    ) -> DomainResult<Vec<MessageId>> {
        self.execute_messages(WriteOp::IngestMessages {
            account_id,
            folder_id,
            messages,
        })
        .await
    }

    /// Yerel bayrak değişikliği + kuyruk; gerçekten değişen e-postaları döndürür.
    ///
    /// # Errors
    /// E-posta yoksa veya değişiklik boşsa.
    pub async fn set_flags(&self, message_ids: Vec<MessageId>, change: FlagChange) -> DomainResult<Vec<MessageId>> {
        self.execute_messages(WriteOp::SetFlags { message_ids, change }).await
    }

    /// Yerel taşıma + kuyruk; taşınan e-postaları döndürür.
    ///
    /// # Errors
    /// E-posta/klasör yoksa veya hesaplar farklıysa.
    pub async fn move_messages(&self, message_ids: Vec<MessageId>, target_folder: FolderId) -> DomainResult<Vec<MessageId>> {
        self.execute_messages(WriteOp::MoveMessages {
            message_ids,
            target_folder,
        })
        .await
    }

    /// Klasörün IMAP senkronizasyon durumunu kaydeder.
    ///
    /// # Errors
    /// Klasör yoksa [`DomainError::NotFound`].
    pub async fn save_folder_state(&self, folder_id: FolderId, state: FolderSyncState) -> DomainResult<()> {
        self.execute_done(WriteOp::SaveFolderState { folder_id, state }).await
    }

    /// `UIDVALIDITY` değişikliğinde klasörü sıfırlar; silinen e-posta sayısını döndürür.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn reset_folder(&self, folder_id: FolderId) -> DomainResult<u64> {
        self.execute_count(WriteOp::ResetFolder(folder_id)).await
    }

    /// Sunucudaki bayrak değişikliklerini uygular; değişen e-posta sayısını döndürür.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn apply_remote_flags(&self, folder_id: FolderId, updates: Vec<RemoteFlagUpdate>) -> DomainResult<u64> {
        self.execute_count(WriteOp::ApplyRemoteFlags { folder_id, updates }).await
    }

    /// Sunucuda silinmiş UID'leri kaldırır; silinen e-posta sayısını döndürür.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn remove_remote_messages(&self, folder_id: FolderId, uids: Vec<u32>) -> DomainResult<u64> {
        self.execute_count(WriteOp::RemoveRemoteMessages { folder_id, uids }).await
    }

    /// POP3: e-postaları uygular ve UIDL'lerini aynı işlemde deftere yazar.
    ///
    /// # Errors
    /// Geçersiz UIDL, doğrulama veya depolama hatası (parti bütünüyle geri alınır).
    pub async fn ingest_pop3(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        messages: Vec<(String, NewMessage)>,
    ) -> DomainResult<Vec<MessageId>> {
        self.execute_messages(WriteOp::IngestPop3 {
            account_id,
            folder_id,
            messages,
        })
        .await
    }

    /// POP3: sunucunun artık listelemediği UIDL'leri defterden çıkarır.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn forget_pop3(&self, account_id: AccountId, uidls: Vec<String>) -> DomainResult<u64> {
        self.execute_count(WriteOp::ForgetPop3 { account_id, uidls }).await
    }

    /// Kişi grubunu kaydeder; yeni `revision` döner. Var olmayan kişiye bağlı üye adresiyle kalır.
    ///
    /// # Errors
    /// Ad/adres boşsa, çok üye varsa veya depolama hatası.
    pub async fn save_contact_group(&self, group: rustlook_core::model::ContactGroup) -> DomainResult<i64> {
        let revision = self.execute_count(WriteOp::SaveContactGroup(Box::new(group))).await?;
        Ok(i64::try_from(revision).unwrap_or(i64::MAX))
    }

    /// Kişi grubunu siler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete_contact_group(&self, id: rustlook_core::ids::ContactGroupId) -> DomainResult<bool> {
        Ok(self.execute_count(WriteOp::DeleteContactGroup(id)).await? > 0)
    }

    /// Kategorileri bulur veya oluşturur (`(ad, #rrggbb)`); kimlikleri girdi sırasıyla döndürür.
    ///
    /// # Errors
    /// Ad geçersizse veya depolama hatası.
    pub async fn ensure_categories(
        &self,
        account_id: AccountId,
        names: Vec<(String, String)>,
    ) -> DomainResult<Vec<rustlook_core::ids::CategoryId>> {
        match self.execute(WriteOp::EnsureCategories { account_id, names }).await? {
            WriteOutcome::Ids(ids) => Ok(ids.into_iter().map(rustlook_core::ids::CategoryId::from_uuid).collect()),
            other => Err(unexpected(&other)),
        }
    }

    /// İletilere kategori ekler; eklenen bağ sayısını döndürür.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn add_message_categories(
        &self,
        message_ids: Vec<MessageId>,
        category_ids: Vec<rustlook_core::ids::CategoryId>,
    ) -> DomainResult<u64> {
        self.execute_count(WriteOp::AddMessageCategories { message_ids, category_ids }).await
    }

    /// Zamanlanmış yedek ayarını yazar.
    ///
    /// # Errors
    /// Değerler geçersizse veya depolama hatası.
    pub async fn save_backup_schedule(&self, schedule: rustlook_core::model::BackupSchedule) -> DomainResult<()> {
        self.execute_done(WriteOp::SaveBackupSchedule(Box::new(schedule))).await
    }

    /// Zamanlanmış yedeğin sonucunu yazar.
    ///
    /// # Errors
    /// Ayar yoksa veya depolama hatası.
    pub async fn record_backup_run(
        &self,
        status: rustlook_core::model::BackupRunStatus,
        file: Option<String>,
        error: Option<String>,
    ) -> DomainResult<()> {
        self.execute_done(WriteOp::RecordBackupRun { status, file, error }).await
    }

    /// İçe aktarma çalıştırmasını başlatır veya sürdürür (aynı kimlik = aynı kaynak).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn start_import(&self, run: ImportRun) -> DomainResult<()> {
        self.execute_done(WriteOp::StartImport(Box::new(run))).await
    }

    /// İçe aktarılan e-postaları ekler ve kaynak anahtarlarını aynı işlemde deftere yazar.
    ///
    /// # Errors
    /// Geçersiz anahtar, doğrulama veya depolama hatası (parti bütünüyle geri alınır).
    pub async fn ingest_imported(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        run_id: ImportRunId,
        messages: Vec<(String, NewMessage)>,
    ) -> DomainResult<Vec<MessageId>> {
        self.execute_messages(WriteOp::IngestImported { account_id, folder_id, run_id, messages }).await
    }

    /// İçe aktarılan PIM öğelerini veya atlananları deftere yazar; yeni kayıt sayısını döndürür.
    ///
    /// # Errors
    /// Çalıştırma yoksa veya depolama hatası.
    pub async fn record_imported(&self, run_id: ImportRunId, items: Vec<ImportedItem>) -> DomainResult<u64> {
        self.execute_count(WriteOp::RecordImported { run_id, items }).await
    }

    /// İçe aktarma çalıştırmasını bitirir.
    ///
    /// # Errors
    /// Çalıştırma yoksa veya depolama hatası.
    pub async fn finish_import(
        &self,
        run_id: ImportRunId,
        state: ImportRunState,
        warnings: u64,
        error: Option<String>,
    ) -> DomainResult<()> {
        self.execute_done(WriteOp::FinishImport { run_id, state, warnings, error }).await
    }

    /// Graph/EWS: kimlikle bilinen e-postaları günceller; yerelde olmayan kimlikleri döndürür.
    ///
    /// # Errors
    /// Klasör hesaba ait değilse veya depolama hatası.
    pub async fn apply_remote_items(
        &self,
        account_id: AccountId,
        folder_id: FolderId,
        updates: Vec<RemoteItemUpdate>,
    ) -> DomainResult<Vec<String>> {
        match self
            .execute(WriteOp::ApplyRemoteItems {
                account_id,
                folder_id,
                updates,
            })
            .await?
        {
            WriteOutcome::RemoteIds(ids) => Ok(ids),
            other => Err(unexpected(&other)),
        }
    }

    /// Graph/EWS: klasörden silinmiş kimlikleri kaldırır.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn remove_remote_ids(&self, folder_id: FolderId, remote_ids: Vec<String>) -> DomainResult<u64> {
        self.execute_count(WriteOp::RemoveRemoteIds { folder_id, remote_ids }).await
    }

    /// Opak senkronizasyon imlecini yazar (`None` = siler).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn save_sync_cursor(
        &self,
        account_id: AccountId,
        kind: CursorKind,
        resource: uuid::Uuid,
        cursor: Option<String>,
    ) -> DomainResult<()> {
        self.execute_done(WriteOp::SaveSyncCursor {
            account_id,
            kind,
            resource,
            cursor,
        })
        .await
    }

    /// Commit edilmiş her şeyi kalıcı kılar (WAL fsync).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn make_durable(&self) -> DomainResult<()> {
        self.execute_done(WriteOp::DurabilityBarrier).await
    }

    /// Diske yazılmış blob'u kaydeder.
    ///
    /// # Errors
    /// Dosya diskte yoksa [`DomainError::Conflict`].
    pub async fn register_blob(&self, blob: BlobRef) -> DomainResult<()> {
        self.execute_done(WriteOp::RegisterBlob(blob)).await
    }

    /// Yeniden ayrıştırılmış önizlemeyi ve gövde blob'larını yazar.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn repair_message_body(
        &self,
        message_id: MessageId,
        snippet: String,
        body_text_blob: Option<BlobHash>,
        body_html_blob: Option<BlobHash>,
    ) -> DomainResult<()> {
        self.execute_done(WriteOp::RepairMessageBody {
            message_id,
            snippet,
            body_text_blob,
            body_html_blob,
        })
        .await
    }

    /// Arama: commit edilmiş satırları işaretler; değişen satır sayısını döndürür.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn mark_search_indexed(&self, marks: Vec<ops::SearchIndexMark>) -> DomainResult<u64> {
        self.execute_count(WriteOp::MarkSearchIndexed(marks)).await
    }

    /// Arama: satırı başarısız olarak işaretler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn mark_search_failed(&self, doc_kind: String, entity_id: uuid::Uuid) -> DomainResult<u64> {
        self.execute_count(WriteOp::MarkSearchFailed { doc_kind, entity_id }).await
    }

    /// Arama: hesabın tüm satırlarını yeniden indekslemeye işaretler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn reset_search_account(&self, account_id: AccountId) -> DomainResult<u64> {
        self.execute_count(WriteOp::ResetSearchAccount(account_id)).await
    }

    /// Ek metni çıkarma sonucunu yazar.
    ///
    /// # Errors
    /// Ek yoksa [`DomainError::NotFound`].
    pub async fn complete_text_extraction(
        &self,
        attachment_id: rustlook_core::ids::AttachmentId,
        result: ops::TextExtraction,
    ) -> DomainResult<()> {
        self.execute_done(WriteOp::CompleteTextExtraction { attachment_id, result }).await
    }

    /// Kural planını uygular.
    ///
    /// # Errors
    /// E-posta yoksa veya taşıma/bayrak işlemi başarısızsa (hiçbiri uygulanmaz).
    pub async fn apply_rule_plan(&self, plan: rules_engine::ActionPlan) -> DomainResult<()> {
        self.execute_done(WriteOp::ApplyRulePlan(Box::new(plan))).await
    }

    /// Kuralı ekler veya günceller; yeni `rule_version` değerini döndürür.
    /// Kural çalıştırıcısının önbelleği ayrıca boşaltılmalıdır.
    ///
    /// # Errors
    /// Şema kısıtı ihlali (ör. başlık koşulunda başlık adı yok).
    pub async fn save_rule(&self, rule: rules_engine::Rule) -> DomainResult<i64> {
        let version = self.execute_count(WriteOp::SaveRule(Box::new(rule))).await?;
        Ok(i64::try_from(version).unwrap_or(i64::MAX))
    }

    /// Takvim ekler veya günceller.
    ///
    /// # Errors
    /// Ad boşsa, saat dilimi bilinmiyorsa veya takvim başka hesaba aitse.
    pub async fn upsert_calendar(&self, calendar: rustlook_core::model::NewCalendar) -> DomainResult<()> {
        self.execute_done(WriteOp::UpsertCalendar(calendar)).await
    }

    /// Etkinliği kaydeder; yeni `revision` değerini döndürür.
    ///
    /// # Errors
    /// Doğrulama (UID, zaman sırası, saat dilimi, istisna kuralları) veya şema hatası.
    pub async fn save_event(&self, event: rustlook_core::model::EventRecord) -> DomainResult<i64> {
        let revision = self.execute_count(WriteOp::SaveEvent(Box::new(event))).await?;
        Ok(i64::try_from(revision).unwrap_or(i64::MAX))
    }

    /// Etkinliği siler; silindiyse `true`.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete_event(&self, id: rustlook_core::ids::EventId) -> DomainResult<bool> {
        Ok(self.execute_count(WriteOp::DeleteEvent(id)).await? > 0)
    }

    /// Serinin oluşum önbelleğini baştan yazar; yazılan oluşum sayısını döndürür.
    ///
    /// # Errors
    /// Seri yoksa veya sınır aşılırsa.
    pub async fn replace_event_instances(
        &self,
        master: rustlook_core::ids::EventId,
        instances: Vec<rustlook_core::model::EventInstance>,
    ) -> DomainResult<u64> {
        self.execute_count(WriteOp::ReplaceEventInstances { master, instances }).await
    }

    /// Adres defteri ekler veya günceller.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn upsert_address_book(&self, book: rustlook_core::model::NewAddressBook) -> DomainResult<()> {
        self.execute_done(WriteOp::UpsertAddressBook(book)).await
    }

    /// Kişiyi kaydeder; yeni `revision` değerini döndürür.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn save_contact(&self, contact: rustlook_core::model::ContactRecord) -> DomainResult<i64> {
        let revision = self.execute_count(WriteOp::SaveContact(Box::new(contact))).await?;
        Ok(i64::try_from(revision).unwrap_or(i64::MAX))
    }

    /// Kişiyi siler; silindiyse `true`.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete_contact(&self, id: rustlook_core::ids::ContactId) -> DomainResult<bool> {
        Ok(self.execute_count(WriteOp::DeleteContact(id)).await? > 0)
    }

    /// Görev listesi ekler veya günceller.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn upsert_task_list(&self, list: rustlook_core::model::NewTaskList) -> DomainResult<()> {
        self.execute_done(WriteOp::UpsertTaskList(list)).await
    }

    /// Görevi kaydeder; yeni `revision` değerini döndürür.
    ///
    /// # Errors
    /// Doğrulama (başlık, tamamlanma tutarlılığı, alt görev döngüsü) veya depolama hatası.
    pub async fn save_task(&self, task: rustlook_core::model::TaskRecord) -> DomainResult<i64> {
        let revision = self.execute_count(WriteOp::SaveTask(Box::new(task))).await?;
        Ok(i64::try_from(revision).unwrap_or(i64::MAX))
    }

    /// Görevi siler; silindiyse `true`.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete_task(&self, id: rustlook_core::ids::TaskId) -> DomainResult<bool> {
        Ok(self.execute_count(WriteOp::DeleteTask(id)).await? > 0)
    }

    /// Notu kaydeder; yeni `revision` değerini döndürür.
    ///
    /// # Errors
    /// Gövde çok büyükse veya not başka hesaba aitse.
    pub async fn save_note(&self, note: rustlook_core::model::NoteRecord) -> DomainResult<i64> {
        let revision = self.execute_count(WriteOp::SaveNote(Box::new(note))).await?;
        Ok(i64::try_from(revision).unwrap_or(i64::MAX))
    }

    /// Notu siler; silindiyse `true`.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete_note(&self, id: rustlook_core::ids::NoteId) -> DomainResult<bool> {
        Ok(self.execute_count(WriteOp::DeleteNote(id)).await? > 0)
    }

    /// Öğenin hatırlatıcılarını değiştirir.
    ///
    /// # Errors
    /// Sınır aşılırsa, öğe yoksa (FK) veya depolama hatası.
    pub async fn replace_reminders(
        &self,
        target: rustlook_core::model::ReminderTarget,
        reminders: Vec<rustlook_core::model::ReminderRecord>,
    ) -> DomainResult<u64> {
        self.execute_count(WriteOp::ReplaceReminders { target, reminders }).await
    }

    /// Hatırlatıcının zamanlamasını günceller; bulunduysa `true`.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn update_reminder(
        &self,
        id: rustlook_core::ids::ReminderId,
        next_fire_at: Option<i64>,
        snoozed_until: Option<i64>,
        state: rustlook_core::model::ReminderState,
    ) -> DomainResult<bool> {
        Ok(self.execute_count(WriteOp::UpdateReminder { id, next_fire_at, snoozed_until, state }).await? > 0)
    }

    /// Kuralı siler; silindiyse `true`.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete_rule(&self, id: rustlook_core::ids::RuleId) -> DomainResult<bool> {
        Ok(self.execute_count(WriteOp::DeleteRule(id)).await? > 0)
    }

    /// Kuyruğa komut ekler (veya bekleyenle birleştirir).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn enqueue_command(&self, command: NewCommand) -> DomainResult<CommandId> {
        match self.execute(WriteOp::EnqueueCommand(command)).await? {
            WriteOutcome::Command(id) => Ok(id),
            other => Err(unexpected(&other)),
        }
    }

    /// Hazır komutları kiralar.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn lease_commands(&self, account_id: AccountId, owner: &str, limit: u32) -> DomainResult<Vec<LeasedCommand>> {
        self.lease_commands_of(account_id, owner, limit, &[]).await
    }

    /// Yalnızca verilen türlerdeki hazır komutları kiralar (boş = hepsi).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn lease_commands_of(
        &self,
        account_id: AccountId,
        owner: &str,
        limit: u32,
        op_kinds: &[OpKind],
    ) -> DomainResult<Vec<LeasedCommand>> {
        match self
            .execute(WriteOp::LeaseCommands {
                account_id,
                owner: owner.to_owned(),
                limit,
                op_kinds: op_kinds.to_vec(),
            })
            .await?
        {
            WriteOutcome::Leased(commands) => Ok(commands),
            other => Err(unexpected(&other)),
        }
    }

    /// Kiralanmış komutun sonucunu bildirir; komutun yeni durumunu döndürür.
    ///
    /// # Errors
    /// Komut bu işçiye kiralı değilse [`DomainError::Conflict`].
    pub async fn complete_command(&self, command_id: CommandId, owner: &str, result: CommandResult) -> DomainResult<CommandState> {
        match self
            .execute(WriteOp::CompleteCommand {
                command_id,
                owner: owner.to_owned(),
                result,
            })
            .await?
        {
            WriteOutcome::CommandState(state) => Ok(state),
            other => Err(unexpected(&other)),
        }
    }

    /// Süresi dolmuş kiraları serbest bırakır.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn release_expired_leases(&self) -> DomainResult<u64> {
        self.execute_count(WriteOp::ReleaseExpiredLeases).await
    }

    /// Çökme kurtarmasını çalıştırır.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn recover(&self) -> DomainResult<RecoveryReport> {
        match self.execute(WriteOp::Recover).await? {
            WriteOutcome::Recovery(report) => Ok(report),
            other => Err(unexpected(&other)),
        }
    }

    /// GC 1. aşama.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn mark_orphan_blobs(&self) -> DomainResult<u64> {
        self.execute_count(WriteOp::MarkOrphanBlobs).await
    }

    /// GC 2. aşama; silinen blob'ları döndürür.
    ///
    /// # Errors
    /// Depolama veya dosya silme hatası.
    pub async fn forget_orphan_blobs(&self, limit: u32) -> DomainResult<Vec<BlobHash>> {
        match self.execute(WriteOp::ForgetOrphanBlobs { limit }).await? {
            WriteOutcome::Blobs(hashes) => Ok(hashes),
            other => Err(unexpected(&other)),
        }
    }
}

/// Yazıcı aktörün kendisi; yalnızca [`spawn`] ile başlatılır.
pub(crate) struct WriterActor {
    conn: SqliteConnection,
    rx: mpsc::Receiver<Envelope>,
    events: broadcast::Sender<SystemEvent>,
    clock: Arc<dyn Clock>,
    blobs: Arc<BlobStore>,
    max_batch: usize,
    lease_ms: i64,
    cancel: CancellationToken,
}

/// Aktör ayarları.
pub(crate) struct WriterSettings {
    pub(crate) channel_capacity: usize,
    pub(crate) max_batch: usize,
    pub(crate) lease_ms: i64,
}

/// Aktörü başlatır. Bağlantı çağıran tarafından açılmış ve migrasyonları uygulanmış olmalıdır.
pub(crate) fn spawn(
    conn: SqliteConnection,
    settings: &WriterSettings,
    events: broadcast::Sender<SystemEvent>,
    clock: Arc<dyn Clock>,
    blobs: Arc<BlobStore>,
    cancel: CancellationToken,
) -> (WriterHandle, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(settings.channel_capacity.max(1));
    let actor = WriterActor {
        conn,
        rx,
        events,
        clock,
        blobs,
        max_batch: settings.max_batch.max(1),
        lease_ms: settings.lease_ms,
        cancel,
    };
    let task = tokio::spawn(actor.run());
    (WriterHandle { tx }, task)
}

impl WriterActor {
    async fn run(mut self) {
        loop {
            let first = tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                next = self.rx.recv() => match next {
                    Some(envelope) => envelope,
                    None => break,
                },
            };
            let batch = self.collect_batch(first);
            self.process(batch).await;
        }
        // Kapanış: yeni istek alma, kuyrukta kalanları yine de işle (veri kaybı yok).
        self.rx.close();
        while let Some(first) = self.rx.recv().await {
            let batch = self.collect_batch(first);
            self.process(batch).await;
        }
        if let Err(error) = self.conn.close().await {
            tracing::warn!(%error, "yazıcı bağlantısı kapatılamadı");
        }
    }

    fn collect_batch(&mut self, first: Envelope) -> Vec<Envelope> {
        let mut batch = Vec::with_capacity(self.max_batch);
        batch.push(first);
        while batch.len() < self.max_batch {
            match self.rx.try_recv() {
                Ok(envelope) => batch.push(envelope),
                Err(_) => break,
            }
        }
        batch
    }

    async fn process(&mut self, batch: Vec<Envelope>) {
        let ctx = OpContext {
            now: self.clock.now_ms(),
            blobs: Arc::clone(&self.blobs),
            lease_ms: self.lease_ms,
        };
        let size = batch.len();
        tracing::trace!(size, "yazıcı grubu işleniyor");
        // WAL + synchronous=NORMAL'da commit fsync'lenmez. Bariyer içeren grup
        // FULL ile commit edilir: WAL fsync'lenir, önceki commit'ler de kalıcı olur.
        let durable = batch.iter().any(|envelope| envelope.op.needs_durability());
        if durable
            && let Err(error) = sqlx::query("PRAGMA synchronous = FULL").execute(&mut self.conn).await
        {
            let error = db_err("synchronous=FULL")(error);
            for envelope in batch {
                let _ = envelope.reply.send(Err(error.clone()));
            }
            return;
        }
        self.apply_batch(batch, &ctx).await;
        if durable
            && let Err(error) = sqlx::query("PRAGMA synchronous = NORMAL").execute(&mut self.conn).await
        {
            tracing::warn!(error = %db_err("synchronous=NORMAL")(error), "senkron kipi geri alınamadı");
        }
    }

    async fn apply_batch(&mut self, batch: Vec<Envelope>, ctx: &OpContext) {
        let size = batch.len();

        let mut tx = match self.conn.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => {
                let error = db_err("işlem başlatma")(error);
                for envelope in batch {
                    let _ = envelope.reply.send(Err(error.clone()));
                }
                return;
            }
        };

        let mut results: Vec<(oneshot::Sender<DomainResult<WriteOutcome>>, DomainResult<Applied>)> =
            Vec::with_capacity(size);
        let mut fatal: Option<DomainError> = None;
        for envelope in batch {
            if let Some(error) = &fatal {
                let _ = envelope.reply.send(Err(error.clone()));
                continue;
            }
            match Connection::begin(&mut *tx).await {
                Ok(mut savepoint) => {
                    let result = ops::apply(&mut savepoint, envelope.op, ctx).await;
                    let closed = if result.is_ok() {
                        savepoint.commit().await
                    } else {
                        savepoint.rollback().await
                    };
                    match closed {
                        Ok(()) => results.push((envelope.reply, result)),
                        Err(error) => {
                            let error = db_err("savepoint kapatma")(error);
                            let _ = envelope.reply.send(Err(error.clone()));
                            fatal = Some(error);
                        }
                    }
                }
                Err(error) => {
                    let error = db_err("savepoint açma")(error);
                    let _ = envelope.reply.send(Err(error.clone()));
                    fatal = Some(error);
                }
            }
        }

        let committed = match fatal {
            Some(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
            None => tx.commit().await.map_err(db_err("commit")),
        };

        match committed {
            Ok(()) => {
                for (reply, result) in results {
                    match result {
                        Ok(applied) => {
                            for event in applied.events {
                                // Abone yoksa olay düşer; bu bir hata değildir.
                                let _ = self.events.send(event);
                            }
                            let _ = reply.send(Ok(applied.outcome));
                        }
                        Err(error) => {
                            let _ = reply.send(Err(error));
                        }
                    }
                }
            }
            Err(error) => {
                tracing::error!(%error, size, "grup commit başarısız");
                for (reply, _) in results {
                    let _ = reply.send(Err(error.clone()));
                }
            }
        }
    }
}
