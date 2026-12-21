//! Yazıcı aktörün uyguladığı işlemler.
//!
//! Her işlem tek bir savepoint içinde, yazıcının bağlantısı üzerinde çalışır ve
//! commit sonrası yayınlanacak [`SystemEvent`]'leri döndürür. İşlemler yalnızca
//! [`super::writer::WriterHandle`] üzerinden çağrılabilir; bu, tek yazıcı
//! kuralını derleyici seviyesinde zorlar.

mod account;
mod backup_schedule;
mod blob;
mod categories;
mod import;
mod mail;
mod pim;
mod pop3;
mod queue;
mod recovery;
mod remote;
mod remote_ids;
mod rules;
mod search;
mod sent;
mod thread;

use crate::blob::BlobStore;
use rustlook_core::ids::{AccountId, AttachmentId, CommandId, FolderId, MessageId, SyncRunId};
use rustlook_core::model::{
    BlobHash, BlobRef, CommandResult, CommandState, CursorKind, FlagChange, FolderSyncState, LeasedCommand,
    NewAccount, NewCommand, NewFolder, NewMessage, OpKind, RemoteFlagUpdate, RemoteItemUpdate,
};
use rustlook_core::{DomainResult, SystemEvent};
pub use search::{SearchIndexMark, TextExtraction};
use sqlx::SqliteConnection;
use std::sync::Arc;


/// Yazıcı aktöre gönderilen işlem.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum WriteOp {
    /// Hesap ekle/güncelle.
    UpsertAccount(NewAccount),
    /// Hesabı ve tüm verisini sil (CASCADE).
    DeleteAccount(AccountId),
    /// Klasör ekle/güncelle (döngü denetimli).
    UpsertFolder(NewFolder),
    /// Özel klasörü (alt klasörleriyle) sil.
    DeleteFolder(FolderId),
    /// Sunucudan gelen e-postaları idempotent olarak uygula (UPSERT + konuşma ataması).
    IngestMessages {
        /// Hesap.
        account_id: AccountId,
        /// Klasör.
        folder_id: FolderId,
        /// E-postalar.
        messages: Vec<NewMessage>,
    },
    /// Kullanıcının yerel bayrak değişikliği: veriyi değiştirir ve kuyruğa ekler.
    SetFlags {
        /// E-postalar.
        message_ids: Vec<MessageId>,
        /// Değişiklik.
        change: FlagChange,
    },
    /// Kullanıcının yerel taşıması: veriyi değiştirir ve kuyruğa ekler.
    MoveMessages {
        /// E-postalar.
        message_ids: Vec<MessageId>,
        /// Hedef klasör.
        target_folder: FolderId,
    },
    /// Klasörün IMAP senkronizasyon durumunu kaydet.
    SaveFolderState {
        /// Klasör.
        folder_id: FolderId,
        /// Durum.
        state: FolderSyncState,
    },
    /// `UIDVALIDITY` değişti: klasördeki UID'li e-postaları ve durumu sil.
    ResetFolder(FolderId),
    /// Sunucudaki bayrak değişikliklerini uygula.
    ApplyRemoteFlags {
        /// Klasör.
        folder_id: FolderId,
        /// Değişiklikler.
        updates: Vec<RemoteFlagUpdate>,
    },
    /// Sunucuda silinmiş UID'leri kaldır.
    RemoveRemoteMessages {
        /// Klasör.
        folder_id: FolderId,
        /// UID'ler.
        uids: Vec<u32>,
    },
    /// POP3: e-postaları uygula ve UIDL'lerini aynı işlemde deftere yaz.
    IngestPop3 {
        /// Hesap.
        account_id: AccountId,
        /// Klasör (genellikle Gelen Kutusu).
        folder_id: FolderId,
        /// `(uidl, e-posta)` çiftleri.
        messages: Vec<(String, NewMessage)>,
    },
    /// İçe aktarma çalıştırmasını başlat veya sürdür.
    StartImport(Box<rustlook_core::model::ImportRun>),
    /// İçe aktarılan e-postaları ekle ve anahtarlarını aynı işlemde deftere yaz.
    IngestImported {
        /// Hesap.
        account_id: AccountId,
        /// Hedef (yerel) klasör.
        folder_id: FolderId,
        /// Çalıştırma.
        run_id: rustlook_core::ids::ImportRunId,
        /// `(kaynak anahtarı, e-posta)` çiftleri.
        messages: Vec<(String, NewMessage)>,
    },
    /// İçe aktarılan PIM öğelerini veya atlananları deftere yaz.
    RecordImported {
        /// Çalıştırma.
        run_id: rustlook_core::ids::ImportRunId,
        /// Öğeler.
        items: Vec<rustlook_core::model::ImportedItem>,
    },
    /// İçe aktarma çalıştırmasını bitir.
    FinishImport {
        /// Çalıştırma.
        run_id: rustlook_core::ids::ImportRunId,
        /// Son durum.
        state: rustlook_core::model::ImportRunState,
        /// Bu denemedeki uyarı sayısı.
        warnings: u64,
        /// Hata.
        error: Option<String>,
    },
    /// Kişi grubunu kaydet; yeni `revision` döner.
    SaveContactGroup(Box<rustlook_core::model::ContactGroup>),
    /// Kişi grubunu sil.
    DeleteContactGroup(rustlook_core::ids::ContactGroupId),
    /// Adı verilen kategorileri bul veya oluştur (`(ad, renk)`); kimlikler döner.
    EnsureCategories {
        /// Hesap.
        account_id: AccountId,
        /// `(ad, #rrggbb)` çiftleri.
        names: Vec<(String, String)>,
    },
    /// İletilere kategori ekle.
    AddMessageCategories {
        /// İletiler.
        message_ids: Vec<MessageId>,
        /// Kategoriler.
        category_ids: Vec<rustlook_core::ids::CategoryId>,
    },
    /// Zamanlanmış yedek ayarını yaz.
    SaveBackupSchedule(Box<rustlook_core::model::BackupSchedule>),
    /// Zamanlanmış yedeğin sonucunu yaz.
    RecordBackupRun {
        /// Sonuç.
        status: rustlook_core::model::BackupRunStatus,
        /// Yazılan dosya.
        file: Option<String>,
        /// Hata.
        error: Option<String>,
    },
    /// POP3: sunucunun artık listelemediği UIDL'leri defterden çıkar.
    ForgetPop3 {
        /// Hesap.
        account_id: AccountId,
        /// UIDL'ler.
        uidls: Vec<String>,
    },
    /// Graph/EWS: kimlikle bilinen e-postaların bayraklarını/klasörünü güncelle.
    ApplyRemoteItems {
        /// Hesap.
        account_id: AccountId,
        /// Öğelerin sunucuda bulunduğu klasör.
        folder_id: FolderId,
        /// Değişiklikler.
        updates: Vec<RemoteItemUpdate>,
    },
    /// Graph/EWS: klasörden silinmiş kimlikleri kaldır.
    RemoveRemoteIds {
        /// Klasör.
        folder_id: FolderId,
        /// Sunucu kimlikleri.
        remote_ids: Vec<String>,
    },
    /// Opak senkronizasyon imlecini yaz (`None` = sil).
    SaveSyncCursor {
        /// Hesap.
        account_id: AccountId,
        /// Tür.
        kind: CursorKind,
        /// İlgili yerel varlık (klasör ağacı için hesap kimliği).
        resource: uuid::Uuid,
        /// İmleç.
        cursor: Option<String>,
    },
    /// Dayanıklılık bariyeri: bu işlemi içeren grup `synchronous=FULL` ile
    /// commit edilir; WAL fsync'lenir ve önceki tüm commit'ler de kalıcı olur.
    DurabilityBarrier,
    /// Diske yazılmış blob'u kaydet.
    RegisterBlob(BlobRef),
    /// Ham iletiden yeniden ayrıştırılan önizlemeyi ve gövde blob'larını yaz
    /// (karakter seti düzeltmesi sonrası onarım).
    RepairMessageBody {
        /// İleti.
        message_id: MessageId,
        /// Yeni önizleme.
        snippet: String,
        /// Düz metin gövdesi.
        body_text_blob: Option<BlobHash>,
        /// HTML gövdesi.
        body_html_blob: Option<BlobHash>,
    },
    /// Arama: commit edilmiş `search_documents` satırlarını işaretle.
    MarkSearchIndexed(Vec<SearchIndexMark>),
    /// Arama: satır indekslenemedi.
    MarkSearchFailed {
        /// `doc_kind`.
        doc_kind: String,
        /// Varlık.
        entity_id: uuid::Uuid,
    },
    /// Arama: hesabın indeksi yeniden kuruldu, tüm satırlar `pending`.
    ResetSearchAccount(AccountId),
    /// Ek metni çıkarma sonucu.
    CompleteTextExtraction {
        /// Ek.
        attachment_id: AttachmentId,
        /// Sonuç.
        result: TextExtraction,
    },
    /// Kural planını uygula (posta kutusu eylemleri + `rule_applications`).
    ApplyRulePlan(Box<rules_engine::ActionPlan>),
    /// Kuralı ekle/güncelle (güncellemede sürüm artar).
    SaveRule(Box<rules_engine::Rule>),
    /// Kuralı sil.
    DeleteRule(rustlook_core::ids::RuleId),
    /// Takvim ekle veya güncelle.
    UpsertCalendar(rustlook_core::model::NewCalendar),
    /// Etkinliği (tekil, seri ana kaydı veya istisna) kaydet; yeni `revision` döner.
    SaveEvent(Box<rustlook_core::model::EventRecord>),
    /// Etkinliği sil (istisnaları ve oluşumlarıyla).
    DeleteEvent(rustlook_core::ids::EventId),
    /// Serinin oluşum önbelleğini baştan yaz.
    ReplaceEventInstances {
        /// Seri ana kaydı (veya tekil etkinlik).
        master: rustlook_core::ids::EventId,
        /// Oluşumlar (ana kayıt veya istisnalarına ait).
        instances: Vec<rustlook_core::model::EventInstance>,
    },
    /// Adres defteri ekle veya güncelle.
    UpsertAddressBook(rustlook_core::model::NewAddressBook),
    /// Kişiyi kaydet; yeni `revision` döner.
    SaveContact(Box<rustlook_core::model::ContactRecord>),
    /// Kişiyi sil.
    DeleteContact(rustlook_core::ids::ContactId),
    /// Görev listesi ekle veya güncelle.
    UpsertTaskList(rustlook_core::model::NewTaskList),
    /// Görevi kaydet; yeni `revision` döner.
    SaveTask(Box<rustlook_core::model::TaskRecord>),
    /// Görevi (alt görevleriyle) sil.
    DeleteTask(rustlook_core::ids::TaskId),
    /// Notu kaydet; yeni `revision` döner.
    SaveNote(Box<rustlook_core::model::NoteRecord>),
    /// Notu sil.
    DeleteNote(rustlook_core::ids::NoteId),
    /// Öğenin hatırlatıcılarını verilen kümeyle değiştir.
    ReplaceReminders {
        /// Etkinlik veya görev.
        target: rustlook_core::model::ReminderTarget,
        /// Yeni hatırlatıcılar.
        reminders: Vec<rustlook_core::model::ReminderRecord>,
    },
    /// Hatırlatıcının zamanlamasını güncelle.
    UpdateReminder {
        /// Hatırlatıcı.
        id: rustlook_core::ids::ReminderId,
        /// Sıradaki çalma.
        next_fire_at: Option<i64>,
        /// Erteleme bitişi.
        snoozed_until: Option<i64>,
        /// Durum.
        state: rustlook_core::model::ReminderState,
    },
    /// Genel komut ekle (birleştirme anahtarı varsa bekleyenle birleştirir).
    EnqueueCommand(NewCommand),
    /// Hazır komutları kirala.
    LeaseCommands {
        /// Hesap.
        account_id: AccountId,
        /// Kiralayan işçinin adı.
        owner: String,
        /// En fazla.
        limit: u32,
        /// Yalnızca bu işlemler (boş = hepsi). IMAP ve SMTP işçileri ayrı kiralar.
        op_kinds: Vec<OpKind>,
    },
    /// Kiralanmış komutun sonucunu işle.
    CompleteCommand {
        /// Komut.
        command_id: CommandId,
        /// Kiralayan işçi.
        owner: String,
        /// Sonuç.
        result: CommandResult,
    },
    /// Süresi dolmuş kiraları serbest bırak.
    ReleaseExpiredLeases,
    /// Açılışta çökme kurtarma.
    Recover,
    /// Referanssız blob'ları "orphan" olarak işaretle (GC 1. aşama).
    MarkOrphanBlobs,
    /// Hâlâ referanssız "orphan" blob'ların dosyasını ve satırını sil (GC 2. aşama).
    ForgetOrphanBlobs {
        /// En fazla.
        limit: u32,
    },
}

/// Çökme kurtarma raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// `in_flight` kalmış ve `pending`'e döndürülmüş komutlar.
    pub released_leases: u64,
    /// `writing` durumunda kalmış ve silinmiş blob satırları.
    pub removed_writing_blobs: u64,
    /// Checkpoint'ten devam edilmesi gereken senkronizasyon çalıştırmaları.
    pub interrupted_sync_runs: Vec<SyncRunId>,
    /// Silinen yarım geçici blob dosyaları.
    pub removed_temp_files: u64,
}

/// İşlem sonucu.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum WriteOutcome {
    /// Değer döndürmeyen başarı.
    Done,
    /// Etkilenen satır/öğe sayısı.
    Count(u64),
    /// Uygulanan (yeni veya güncellenen) e-postalar, girdi sırasıyla.
    Messages(Vec<MessageId>),
    /// Eklenen veya birleştirilen komut.
    Command(CommandId),
    /// Kiralanan komutlar.
    Leased(Vec<LeasedCommand>),
    /// Komutun yeni durumu.
    CommandState(CommandState),
    /// Kurtarma raporu.
    Recovery(RecoveryReport),
    /// Silinen blob'lar.
    Blobs(Vec<BlobHash>),
    /// Yerelde bulunamayan sunucu kimlikleri.
    RemoteIds(Vec<String>),
    /// Bulunan veya oluşturulan kayıt kimlikleri (girdi sırasıyla).
    Ids(Vec<uuid::Uuid>),
}

impl WriteOp {
    /// Bu işlem grubun kalıcı (fsync'li) commit edilmesini gerektiriyor mu?
    pub(crate) const fn needs_durability(&self) -> bool {
        matches!(self, Self::DurabilityBarrier)
    }
}

/// İşlemlerin ihtiyaç duyduğu, yazıcıya ait bağlam.
pub(crate) struct OpContext {
    pub(crate) now: i64,
    pub(crate) blobs: Arc<BlobStore>,
    pub(crate) lease_ms: i64,
}

/// Tek işlemin çıktısı.
pub(crate) struct Applied {
    pub(crate) outcome: WriteOutcome,
    pub(crate) events: Vec<SystemEvent>,
}

impl Applied {
    pub(crate) fn new(outcome: WriteOutcome, events: Vec<SystemEvent>) -> Self {
        Self { outcome, events }
    }
}

/// İşlemi uygular.
pub(crate) async fn apply(conn: &mut SqliteConnection, op: WriteOp, ctx: &OpContext) -> DomainResult<Applied> {
    match op {
        WriteOp::UpsertAccount(account) => account::upsert_account(conn, &account, ctx).await,
        WriteOp::DeleteAccount(id) => account::delete_account(conn, id).await,
        WriteOp::UpsertFolder(folder) => account::upsert_folder(conn, &folder, ctx).await,
        WriteOp::DeleteFolder(id) => account::delete_folder(conn, id).await,
        WriteOp::IngestMessages {
            account_id,
            folder_id,
            messages,
        } => mail::ingest(conn, account_id, folder_id, messages, ctx).await,
        WriteOp::SetFlags { message_ids, change } => mail::set_flags(conn, &message_ids, change, ctx).await,
        WriteOp::MoveMessages {
            message_ids,
            target_folder,
        } => mail::move_messages(conn, &message_ids, target_folder, ctx).await,
        WriteOp::SaveFolderState { folder_id, state } => remote::save_folder_state(conn, folder_id, state).await,
        WriteOp::ResetFolder(folder_id) => remote::reset_folder(conn, folder_id, ctx).await,
        WriteOp::ApplyRemoteFlags { folder_id, updates } => {
            remote::apply_remote_flags(conn, folder_id, &updates, ctx).await
        }
        WriteOp::RemoveRemoteMessages { folder_id, uids } => remote::remove_remote(conn, folder_id, &uids, ctx).await,
        WriteOp::IngestPop3 {
            account_id,
            folder_id,
            messages,
        } => pop3::ingest(conn, account_id, folder_id, messages, ctx).await,
        WriteOp::ForgetPop3 { account_id, uidls } => pop3::forget(conn, account_id, &uidls).await,
        WriteOp::SaveContactGroup(group) => pim::groups::save_group(conn, &group, ctx).await,
        WriteOp::DeleteContactGroup(id) => pim::groups::delete_group(conn, id).await,
        WriteOp::EnsureCategories { account_id, names } => categories::ensure(conn, account_id, &names, ctx).await,
        WriteOp::AddMessageCategories { message_ids, category_ids } => {
            categories::add_to_messages(conn, &message_ids, &category_ids).await
        }
        WriteOp::SaveBackupSchedule(schedule) => backup_schedule::save(conn, &schedule, ctx).await,
        WriteOp::RecordBackupRun { status, file, error } => {
            backup_schedule::record_run(conn, status, file.as_deref(), error.as_deref(), ctx).await
        }
        WriteOp::StartImport(run) => import::start_run(conn, &run, ctx).await,
        WriteOp::IngestImported {
            account_id,
            folder_id,
            run_id,
            messages,
        } => import::ingest(conn, account_id, folder_id, run_id, messages, ctx).await,
        WriteOp::RecordImported { run_id, items } => import::record_items(conn, run_id, &items, ctx).await,
        WriteOp::FinishImport {
            run_id,
            state,
            warnings,
            error,
        } => import::finish_run(conn, run_id, state, warnings, error.as_deref(), ctx).await,
        WriteOp::ApplyRemoteItems {
            account_id,
            folder_id,
            updates,
        } => remote_ids::apply_items(conn, account_id, folder_id, &updates, ctx).await,
        WriteOp::RemoveRemoteIds { folder_id, remote_ids } => {
            remote_ids::remove_ids(conn, folder_id, &remote_ids, ctx).await
        }
        WriteOp::SaveSyncCursor {
            account_id,
            kind,
            resource,
            cursor,
        } => remote_ids::save_cursor(conn, account_id, kind, resource, cursor.as_deref(), ctx).await,
        WriteOp::DurabilityBarrier => Ok(Applied::new(WriteOutcome::Done, Vec::new())),
        WriteOp::RegisterBlob(blob) => blob::register(conn, &blob, ctx).await,
        WriteOp::RepairMessageBody {
            message_id,
            snippet,
            body_text_blob,
            body_html_blob,
        } => mail::repair_body(conn, message_id, &snippet, body_text_blob, body_html_blob, ctx).await,
        WriteOp::MarkSearchIndexed(marks) => search::mark_indexed(conn, &marks, ctx).await,
        WriteOp::MarkSearchFailed { doc_kind, entity_id } => search::mark_failed(conn, &doc_kind, entity_id, ctx).await,
        WriteOp::ResetSearchAccount(account_id) => search::reset_account(conn, account_id, ctx).await,
        WriteOp::CompleteTextExtraction { attachment_id, result } => {
            search::complete_extraction(conn, attachment_id, &result).await
        }
        WriteOp::ApplyRulePlan(plan) => rules::apply_plan(conn, &plan, ctx).await,
        WriteOp::SaveRule(rule) => rules::save_rule(conn, &rule, ctx).await,
        WriteOp::DeleteRule(id) => rules::delete_rule(conn, id).await,
        WriteOp::UpsertCalendar(calendar) => pim::calendar::upsert_calendar(conn, &calendar, ctx).await,
        WriteOp::SaveEvent(event) => pim::calendar::save_event(conn, &event, ctx).await,
        WriteOp::DeleteEvent(id) => pim::calendar::delete_event(conn, id).await,
        WriteOp::ReplaceEventInstances { master, instances } => {
            pim::calendar::replace_instances(conn, master, &instances).await
        }
        WriteOp::UpsertAddressBook(book) => pim::contacts::upsert_address_book(conn, &book, ctx).await,
        WriteOp::SaveContact(contact) => pim::contacts::save_contact(conn, &contact, ctx).await,
        WriteOp::DeleteContact(id) => pim::contacts::delete_contact(conn, id).await,
        WriteOp::UpsertTaskList(list) => pim::tasks::upsert_task_list(conn, &list, ctx).await,
        WriteOp::SaveTask(task) => pim::tasks::save_task(conn, &task, ctx).await,
        WriteOp::DeleteTask(id) => pim::tasks::delete_task(conn, id).await,
        WriteOp::SaveNote(note) => pim::notes::save_note(conn, &note, ctx).await,
        WriteOp::DeleteNote(id) => pim::notes::delete_note(conn, id).await,
        WriteOp::ReplaceReminders { target, reminders } => pim::reminders::replace_reminders(conn, target, &reminders).await,
        WriteOp::UpdateReminder {
            id,
            next_fire_at,
            snoozed_until,
            state,
        } => pim::reminders::update_reminder(conn, id, next_fire_at, snoozed_until, state).await,
        WriteOp::EnqueueCommand(command) => queue::enqueue(conn, command, ctx).await,
        WriteOp::LeaseCommands {
            account_id,
            owner,
            limit,
            op_kinds,
        } => queue::lease(conn, account_id, &owner, limit, &op_kinds, ctx).await,
        WriteOp::CompleteCommand {
            command_id,
            owner,
            result,
        } => queue::complete(conn, command_id, &owner, result, ctx).await,
        WriteOp::ReleaseExpiredLeases => queue::release_expired(conn, ctx).await,
        WriteOp::Recover => recovery::recover(conn, ctx).await,
        WriteOp::MarkOrphanBlobs => blob::mark_orphans(conn).await,
        WriteOp::ForgetOrphanBlobs { limit } => blob::forget_orphans(conn, limit, ctx).await,
    }
}
