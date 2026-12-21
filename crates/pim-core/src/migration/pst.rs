//! PST/OST içe aktarıcı.
//!
//! Dosya `parser-engine` okuyucusuyla arka plan iş parçacığında okunur ve
//! öğeler sınırlı bir kanaldan akar (bellekte aynı anda birkaç öğe). Her öğe
//! türüne göre hedefine gider:
//!
//! | PST                      | Hedef                                              |
//! |--------------------------|----------------------------------------------------|
//! | e-posta klasörleri       | `PST: <ad>` altında yerel klasörler (MIME → alım hattı) |
//! | randevular               | `PST: <ad>` takvimi (seri + istisnalar)            |
//! | kişiler                  | `PST: <ad>` adres defteri (fotoğraf dahil)         |
//! | görevler                 | `PST: <ad>` görev listesi                          |
//! | yapışkan notlar          | notlar                                             |
//! | dağıtım listeleri        | `PST: <ad>` adres defterinde kişi grupları         |
//! | günlük vb.               | atlanır (uyarı)                                    |
//!
//! Kategoriler hesabın kategorilerine eşlenir (bkz. `links`).
//!
//! Kimlikler (klasör, kişi, görev, not, e-posta) kaynak dosyanın parmak izi ve
//! öğe anahtarından türetilir; aktarılan her öğe `import_items` defterine
//! yazılır. Yarıda kalan aktarım aynı dosyayla yeniden başlatıldığında kayıtlı
//! öğeler atlanır, yarım kalan öğe çoğalmadan tamamlanır.

mod links;

use super::appointments::{to_events, zone_of};
use super::stable_uuid;
use crate::calendar::CalendarService;
use crate::contacts::ContactService;
use crate::ical::IcsCalendar;
use crate::notes::NoteService;
use crate::tasks::TaskService;
use chrono_tz::Tz;
use mail_protocols::ingest::{RemoteMeta, ingest_full};
use rustlook_core::ids::{AccountId, AddressBookId, CalendarId, CategoryId, ContactId, FolderId, ImportRunId, MessageId, NoteId, TaskId, TaskListId};
use rustlook_core::model::{
    FolderRole, ImportItemKind, ImportRun, ImportRunState, ImportSourceKind, ImportedItem, NewAddressBook, NewCalendar,
    NewFolder, NewMessage, NewTaskList, NoteFormat, NoteRecord, TaskRecord,
};
use rustlook_core::ports::{BoxedAsyncRead, Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use parser_engine::ParseLimits;
use parser_engine::pst::convert::{self, PstDistList, PstKind};
use parser_engine::pst::{PstEvent, PstFolderInfo, PstItem, PstReadOptions, PstStoreInfo, PstSummary, read_pst};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use storage_sync::Storage;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// İçe aktarma seçenekleri.
#[derive(Debug, Clone)]
pub struct PstImportOptions {
    /// Okuyucu seçenekleri (ANSI kod sayfası, ek boyutu sınırı).
    pub read: PstReadOptions,
    /// Oluşturulan takvimin varsayılan saat dilimi (dilimi bilinmeyen randevular için).
    pub default_timezone: Tz,
    /// Tek yazma işleminde en fazla e-posta.
    pub batch_size: usize,
    /// MIME ayrıştırma sınırları.
    pub parse_limits: ParseLimits,
    /// Raporda tutulacak en fazla uyarı metni (sayım sınırsız).
    pub max_warning_texts: usize,
}

impl Default for PstImportOptions {
    fn default() -> Self {
        Self {
            read: PstReadOptions::default(),
            default_timezone: chrono_tz::Europe::Istanbul,
            batch_size: 32,
            parse_limits: ParseLimits::default(),
            max_warning_texts: 500,
        }
    }
}

/// İlerleme bildirimi.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PstImportProgress {
    /// Okunan öğe (önceki denemede aktarılıp atlananlar dahil).
    pub processed: u64,
    /// Şimdiye kadar görülen klasörlerdeki toplam öğe.
    pub known_total: u64,
    /// Bu denemede aktarılan.
    pub imported: u64,
}

/// İçe aktarma raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PstImportReport {
    /// Çalıştırma (aynı dosya + hesap için hep aynı).
    pub run_id: Option<ImportRunId>,
    /// Kaynak deposu.
    pub store_name: String,
    /// Oluşturulan e-posta klasörleri.
    pub folders: u64,
    /// Aktarılan e-postalar.
    pub messages: u64,
    /// Aktarılan randevular (seri ana kaydı veya tekil).
    pub events: u64,
    /// Aktarılan kişiler.
    pub contacts: u64,
    /// Aktarılan görevler.
    pub tasks: u64,
    /// Aktarılan notlar.
    pub notes: u64,
    /// Kişi grubu olarak aktarılan dağıtım listeleri.
    pub groups: u64,
    /// Desteklenmediği için atlanan öğeler.
    pub skipped: u64,
    /// Önceki denemede aktarılmış olduğu için atlananlar.
    pub already_imported: u64,
    /// Uyarı sayısı (okuyucu + dönüştürücü).
    pub warning_count: u64,
    /// Uyarı metinleri (en fazla `max_warning_texts`).
    pub warnings: Vec<String>,
    /// Okuyucu özeti.
    pub summary: PstSummary,
}

/// PST içe aktarıcı.
#[derive(Clone)]
pub struct PstImporter {
    storage: Arc<Storage>,
    calendar: CalendarService,
    contacts: ContactService,
    tasks: TaskService,
    notes: NoteService,
}

impl std::fmt::Debug for PstImporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PstImporter").finish_non_exhaustive()
    }
}

impl PstImporter {
    /// Yeni içe aktarıcı.
    #[must_use]
    pub fn new(storage: Arc<Storage>, calendar: CalendarService, clock: Arc<dyn Clock>) -> Self {
        Self {
            contacts: ContactService::new(Arc::clone(&storage)),
            tasks: TaskService::new(Arc::clone(&storage), clock),
            notes: NoteService::new(Arc::clone(&storage)),
            calendar,
            storage,
        }
    }

    /// `path`'teki PST dosyasını `account` hesabına aktarır. `progress` her
    /// öğeden sonra çağrılır. İptal edilirse o ana kadar aktarılanlar kalır;
    /// aynı dosyayla yeniden çağrı kaldığı yerden sürer.
    ///
    /// # Errors
    /// Dosya açılamazsa, depolama hatası veya iptal ([`DomainError::Cancelled`]).
    /// Tek tek bozuk öğeler hata değildir; uyarı olarak raporlanır.
    pub async fn import(
        &self,
        path: PathBuf,
        account: AccountId,
        options: &PstImportOptions,
        progress: impl Fn(PstImportProgress) + Send + Sync,
        cancel: &CancellationToken,
    ) -> DomainResult<PstImportReport> {
        let (rx, handle) = read_pst(path, options.read);
        let reader = async move {
            tokio::task::spawn_blocking(move || handle.join())
                .await
                .map_err(|e| DomainError::TaskFailed { context: "pst-reader", message: e.to_string() })?
                .unwrap_or_else(|_| Err(DomainError::Validation("PST okuyucu çöktü".into())))
        };
        self.import_events(rx, reader, account, options, progress, cancel).await
    }

    /// Okuyucu olaylarını aktarır ([`Self::import`]'un çekirdeği; sentetik
    /// olaylarla test için ayrı). `reader`, kanal kapandıktan sonra okuyucunun
    /// sonucunu verir.
    ///
    /// # Errors
    /// [`Self::import`] ile aynı.
    pub async fn import_events(
        &self,
        mut rx: mpsc::Receiver<PstEvent>,
        reader: impl Future<Output = DomainResult<PstSummary>>,
        account: AccountId,
        options: &PstImportOptions,
        progress: impl Fn(PstImportProgress) + Send + Sync,
        cancel: &CancellationToken,
    ) -> DomainResult<PstImportReport> {
        let mut run: Option<Run<'_>> = None;
        let mut outcome: DomainResult<()> = Ok(());
        while let Some(event) = rx.recv().await {
            if run.is_some() && cancel.is_cancelled() {
                outcome = Err(DomainError::Cancelled);
                break;
            }
            let step = match (event, run.as_mut()) {
                (PstEvent::Store(store), None) => match Run::start(self, account, options, store).await {
                    Ok(started) => {
                        run = Some(started);
                        Ok(())
                    }
                    Err(e) => Err(e),
                },
                (PstEvent::Folder(folder), Some(r)) => {
                    r.progress.known_total += u64::from(folder.item_count);
                    r.folders.insert(folder.key, folder);
                    Ok(())
                }
                (PstEvent::Item(item), Some(r)) => {
                    let result = r.item(&item).await;
                    progress(r.progress);
                    result
                }
                (PstEvent::Warning(warning), Some(r)) => {
                    r.warn(warning);
                    Ok(())
                }
                (_, _) => Err(DomainError::Integrity("PST okuyucu olay sırası beklenmedik".into())),
            };
            if let Err(e) = step {
                outcome = Err(e);
                break;
            }
        }
        drop(rx);
        let reader_result = reader.await;
        let Some(mut run) = run else {
            // Depo bilgisi bile okunamadı: dosya açılamadı.
            return Err(reader_result.err().unwrap_or_else(|| DomainError::Validation("PST deposu okunamadı".into())));
        };
        // İptalde de bekleyen parti yazılır: yeniden başlatmada tekrar okunmaz.
        if matches!(outcome, Ok(()) | Err(DomainError::Cancelled))
            && let Err(e) = run.flush().await
        {
            outcome = Err(e);
        }
        // Dağıtım listeleri en sonda: üye kişilerin hepsi yazılmış olur.
        if outcome.is_ok()
            && reader_result.is_ok()
            && let Err(e) = run.save_groups().await
        {
            outcome = Err(e);
        }
        let (state, error) = match (&outcome, &reader_result) {
            (Err(DomainError::Cancelled), _) => (ImportRunState::Cancelled, None),
            (Err(e), _) => (ImportRunState::Failed, Some(e.to_string())),
            // Okuma iptali (alıcı bırakıldı) yukarıda yakalanır; diğer okuyucu hataları başarısızlıktır.
            (Ok(()), Err(e)) => (ImportRunState::Failed, Some(e.to_string())),
            (Ok(()), Ok(_)) => (ImportRunState::Completed, None),
        };
        if let Ok(summary) = &reader_result {
            run.report.summary = *summary;
        }
        let run_id = run.run_id;
        let warnings = run.report.warning_count;
        self.storage.writer().finish_import(run_id, state, warnings, error).await?;
        if state == ImportRunState::Completed {
            Ok(run.report)
        } else {
            outcome.and(reader_result.map(|_| ())).map(|()| run.report)
        }
    }
}

/// Tek çalıştırmanın durumu.
struct Run<'a> {
    importer: &'a PstImporter,
    options: &'a PstImportOptions,
    account: AccountId,
    run_id: ImportRunId,
    namespace: String,
    store_name: String,
    done: HashSet<String>,
    folders: HashMap<u32, PstFolderInfo>,
    created_folders: HashMap<u32, FolderId>,
    root_folder: Option<FolderId>,
    calendar: Option<CalendarId>,
    address_book: Option<AddressBookId>,
    task_list: Option<TaskListId>,
    pending: Vec<(String, NewMessage)>,
    pending_folder: Option<FolderId>,
    pending_categories: Vec<(MessageId, Vec<String>)>,
    pending_groups: Vec<(String, PstDistList)>,
    categories: HashMap<String, CategoryId>,
    report: PstImportReport,
    progress: PstImportProgress,
}

impl<'a> Run<'a> {
    async fn start(importer: &'a PstImporter, account: AccountId, options: &'a PstImportOptions, store: PstStoreInfo) -> DomainResult<Self> {
        let namespace = format!("pst:{}:{}", account.as_uuid(), store.fingerprint);
        let run_id = ImportRunId::from_uuid(stable_uuid(&namespace, "run"));
        importer
            .storage
            .writer()
            .start_import(ImportRun {
                id: run_id,
                account_id: account,
                source_kind: ImportSourceKind::Pst,
                source_fingerprint: store.fingerprint.clone(),
                source_name: store.display_name.clone(),
                state: ImportRunState::Running,
                items_total: 0,
                items_imported: 0,
                items_skipped: 0,
                warnings: 0,
                last_error: None,
            })
            .await?;
        let done = importer.storage.read().imported_keys(run_id).await?;
        let report = PstImportReport { run_id: Some(run_id), store_name: store.display_name.clone(), ..PstImportReport::default() };
        Ok(Self {
            importer,
            options,
            account,
            run_id,
            namespace,
            store_name: store.display_name,
            done,
            folders: HashMap::new(),
            created_folders: HashMap::new(),
            root_folder: None,
            calendar: None,
            address_book: None,
            task_list: None,
            pending: Vec::new(),
            pending_folder: None,
            pending_categories: Vec::new(),
            pending_groups: Vec::new(),
            categories: HashMap::new(),
            report,
            progress: PstImportProgress::default(),
        })
    }

    fn id(&self, key: &str) -> uuid::Uuid {
        stable_uuid(&self.namespace, key)
    }

    fn container_name(&self) -> String {
        format!("PST: {}", self.store_name)
    }

    fn warn(&mut self, warning: String) {
        self.report.warning_count += 1;
        if self.report.warnings.len() < self.options.max_warning_texts {
            self.report.warnings.push(warning);
        }
    }

    fn codepage(&self, item: &PstItem) -> u16 {
        [0x3FFD, 0x3FDE]
            .iter()
            .find_map(|tag| item.props.int(*tag).and_then(|cp| u16::try_from(cp).ok()).filter(|cp| *cp != 0))
            .unwrap_or(self.options.read.ansi_codepage)
    }

    async fn item(&mut self, item: &PstItem) -> DomainResult<()> {
        self.progress.processed += 1;
        let key = format!("item:{:x}", item.key);
        if self.done.contains(&key) {
            self.report.already_imported += 1;
            return Ok(());
        }
        let codepage = self.codepage(item);
        let subject = item.props.text(0x0037).unwrap_or("(konusuz)").to_owned();
        match convert::kind(&item.props) {
            PstKind::Mail => return self.mail(item, key, codepage).await,
            PstKind::Contact => self.contact(item, &key, codepage).await?,
            PstKind::Appointment => self.appointment(item, &key, codepage, &subject).await?,
            PstKind::Task => self.task(item, &key, codepage).await?,
            PstKind::Note => self.note(item, &key, codepage).await?,
            PstKind::DistributionList => {
                self.distribution_list(item, key, codepage);
                return Ok(());
            }
            PstKind::Other => {
                let class = item.props.text(convert::TAG_MESSAGE_CLASS).unwrap_or("?").to_owned();
                self.warn(format!("{subject}: desteklenmeyen öğe türü ({class}) atlandı"));
                self.record(key, ImportItemKind::Skipped, None).await?;
                self.report.skipped += 1;
            }
        }
        self.progress.imported += 1;
        Ok(())
    }

    async fn record(&mut self, key: String, kind: ImportItemKind, target: Option<uuid::Uuid>) -> DomainResult<()> {
        self.importer.storage.writer().record_imported(self.run_id, vec![ImportedItem { key: key.clone(), kind, target_id: target }]).await?;
        self.done.insert(key);
        Ok(())
    }

    // ---------------------------------------------------------------- e-posta

    async fn root_folder(&mut self) -> DomainResult<FolderId> {
        if let Some(id) = self.root_folder {
            return Ok(id);
        }
        let id = FolderId::from_uuid(self.id("folder:root"));
        self.upsert_folder(id, None, self.container_name()).await?;
        self.root_folder = Some(id);
        Ok(id)
    }

    async fn upsert_folder(&mut self, id: FolderId, parent: Option<FolderId>, name: String) -> DomainResult<()> {
        self.importer
            .storage
            .writer()
            .upsert_folder(NewFolder { id, account_id: self.account, parent_id: parent, remote_id: None, name, role: FolderRole::Custom })
            .await?;
        self.report.folders += 1;
        Ok(())
    }

    /// Klasörü ve (henüz yoksa) üst klasörlerini oluşturur.
    async fn mail_folder(&mut self, key: u32) -> DomainResult<FolderId> {
        if let Some(id) = self.created_folders.get(&key) {
            return Ok(*id);
        }
        // Kökten bu klasöre giden zincir (döngülere karşı sınırlı).
        let mut chain = vec![key];
        let mut cursor = self.folders.get(&key).and_then(|f| f.parent);
        while let Some(parent) = cursor {
            if self.created_folders.contains_key(&parent) || chain.contains(&parent) || chain.len() > 64 {
                break;
            }
            chain.push(parent);
            cursor = self.folders.get(&parent).and_then(|f| f.parent);
        }
        let mut last = self.root_folder().await?;
        for node in chain.into_iter().rev() {
            if let Some(id) = self.created_folders.get(&node) {
                last = *id;
                continue;
            }
            let info = self.folders.get(&node);
            let name = info.map_or_else(|| format!("Klasör {node:x}"), |f| f.name.clone());
            let parent = match info.and_then(|f| f.parent) {
                Some(p) => self.created_folders.get(&p).copied().unwrap_or(last),
                None => self.root_folder().await?,
            };
            let id = FolderId::from_uuid(self.id(&format!("folder:{node:x}")));
            self.upsert_folder(id, Some(parent), name).await?;
            self.created_folders.insert(node, id);
            last = id;
        }
        Ok(last)
    }

    async fn mail(&mut self, item: &PstItem, key: String, codepage: u16) -> DomainResult<()> {
        let folder = self.mail_folder(item.folder).await?;
        if self.pending_folder.is_some_and(|f| f != folder) {
            self.flush().await?;
        }
        let fallback_id = format!("pst-{}@import.invalid", self.id(&key).simple());
        let converted = convert::mail(item, codepage, &fallback_id);
        for warning in converted.warnings {
            self.warn(warning);
        }
        let size = u64::try_from(converted.mime.len()).unwrap_or(u64::MAX);
        let store: Arc<dyn MailSyncStore> = Arc::clone(&self.importer.storage) as Arc<dyn MailSyncStore>;
        let raw: BoxedAsyncRead = Box::pin(std::io::Cursor::new(converted.mime));
        let meta = RemoteMeta { uid: 0, flags: converted.flags, modseq: None, received_at: converted.received_at, size };
        let now = self.importer.calendar.now();
        let mut message = ingest_full(&store, raw, meta, &self.options.parse_limits, now).await?;
        message.id = MessageId::from_uuid(self.id(&key));
        message.remote_uid = None;
        message.importance = converted.importance;
        if !converted.categories.is_empty() {
            self.pending_categories.push((message.id, converted.categories));
        }
        self.pending.push((key, message));
        self.pending_folder = Some(folder);
        if self.pending.len() >= self.options.batch_size.max(1) {
            self.flush().await?;
        }
        Ok(())
    }

    async fn flush(&mut self) -> DomainResult<()> {
        let Some(folder) = self.pending_folder.take() else { return Ok(()) };
        let batch = std::mem::take(&mut self.pending);
        if batch.is_empty() {
            return Ok(());
        }
        let keys: Vec<String> = batch.iter().map(|(k, _)| k.clone()).collect();
        let ids = self.importer.storage.writer().ingest_imported(self.account, folder, self.run_id, batch).await?;
        self.report.messages += u64::try_from(ids.len()).unwrap_or(0);
        self.progress.imported += u64::try_from(ids.len()).unwrap_or(0);
        self.done.extend(keys);
        let categories = std::mem::take(&mut self.pending_categories);
        self.link_message_categories(categories).await
    }

    // ------------------------------------------------------------------- PIM

    async fn calendar(&mut self) -> DomainResult<CalendarId> {
        if let Some(id) = self.calendar {
            return Ok(id);
        }
        let id = CalendarId::from_uuid(self.id("calendar"));
        self.importer
            .storage
            .writer()
            .upsert_calendar(NewCalendar {
                id,
                account_id: self.account,
                remote_id: None,
                name: self.container_name(),
                color: None,
                timezone: self.options.default_timezone.name().to_owned(),
                is_default: false,
                can_edit: true,
            })
            .await?;
        self.calendar = Some(id);
        Ok(id)
    }

    async fn address_book(&mut self) -> DomainResult<AddressBookId> {
        if let Some(id) = self.address_book {
            return Ok(id);
        }
        let id = AddressBookId::from_uuid(self.id("address-book"));
        self.importer
            .storage
            .writer()
            .upsert_address_book(NewAddressBook { id, account_id: self.account, remote_id: None, name: self.container_name(), is_default: false })
            .await?;
        self.address_book = Some(id);
        Ok(id)
    }

    async fn task_list(&mut self) -> DomainResult<TaskListId> {
        if let Some(id) = self.task_list {
            return Ok(id);
        }
        let id = TaskListId::from_uuid(self.id("task-list"));
        self.importer
            .storage
            .writer()
            .upsert_task_list(NewTaskList { id, account_id: self.account, remote_id: None, name: self.container_name(), is_default: false })
            .await?;
        self.task_list = Some(id);
        Ok(id)
    }

    async fn contact(&mut self, item: &PstItem, key: &str, codepage: u16) -> DomainResult<()> {
        let book = self.address_book().await?;
        let converted = convert::contact(item, codepage);
        let mut record = converted.record;
        record.id = ContactId::from_uuid(self.id(key));
        record.address_book_id = book;
        if let Some(photo) = converted.photo {
            match self.importer.storage.store_blob(std::io::Cursor::new(photo)).await {
                Ok(blob) => record.photo_blob = Some(blob.hash),
                Err(e) => self.warn(format!("{}: fotoğraf atlandı ({e})", record.display_name)),
            }
        }
        let name = record.display_name.clone();
        let id = record.id.as_uuid();
        match self.importer.contacts.save(record).await {
            Ok(_) => {
                self.record(key.to_owned(), ImportItemKind::Contact, Some(id)).await?;
                self.report.contacts += 1;
            }
            Err(DomainError::Validation(reason)) => {
                self.warn(format!("{name}: kişi aktarılamadı ({reason})"));
                self.record(key.to_owned(), ImportItemKind::Skipped, None).await?;
                self.report.skipped += 1;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    async fn appointment(&mut self, item: &PstItem, key: &str, codepage: u16, subject: &str) -> DomainResult<()> {
        let fallback_uid = format!("pst-{}", self.id(key).simple());
        let Some(appointment) = convert::appointment(item, codepage, &fallback_uid) else {
            self.warn(format!("{subject}: başlangıç zamanı olmayan randevu atlandı"));
            self.record(key.to_owned(), ImportItemKind::Skipped, None).await?;
            self.report.skipped += 1;
            return Ok(());
        };
        if let Some(reason) = &appointment.recurrence_error {
            self.warn(format!("{subject}: tekrar deseni okunamadı, tekil etkinlik olarak alındı ({reason})"));
        }
        let calendar = self.calendar().await?;
        let (tz, note) = zone_of(&appointment, self.options.default_timezone);
        if let Some(note) = note {
            self.warn(note);
        }
        let parsed = IcsCalendar { events: to_events(&appointment, tz), ..IcsCalendar::default() };
        let response = appointment.my_response;
        let categories = self.category_ids(&appointment.categories).await?;
        let report = self
            .importer
            .calendar
            .import_parsed(calendar, &parsed, None, None, |_, record| {
                record.my_response = response;
                record.categories.clone_from(&categories);
            })
            .await?;
        for warning in report.warnings {
            self.warn(warning);
        }
        let target = report.event_ids.first().map(rustlook_core::ids::EventId::as_uuid);
        self.record(key.to_owned(), ImportItemKind::Event, target).await?;
        self.report.events += 1;
        Ok(())
    }

    async fn task(&mut self, item: &PstItem, key: &str, codepage: u16) -> DomainResult<()> {
        let list = self.task_list().await?;
        let converted = convert::task(item, codepage);
        if converted.recurring {
            self.warn(format!("{}: tekrarlayan görevin deseni aktarılmadı (tek görev olarak alındı)", converted.title));
        }
        let id = TaskId::from_uuid(self.id(key));
        let categories = self.category_ids(&converted.categories).await?;
        let reminders: Option<Vec<i64>> = match (converted.reminder_at, converted.due_at) {
            (Some(at), Some(due)) if at <= due => Some(vec![(due - at) / 60_000]),
            _ => None,
        };
        let task = TaskRecord {
            id,
            task_list_id: list,
            parent_task_id: None,
            remote_id: None,
            title: converted.title,
            body: converted.body,
            status: converted.status,
            priority: converted.priority,
            start_at: converted.start_at,
            due_at: converted.due_at,
            due_tz: converted.due_at.map(|_| "UTC".to_owned()),
            completed_at: converted.completed_at,
            rrule: None,
            source_message_id: None,
            sort_order: i64::try_from(self.report.tasks).unwrap_or(i64::MAX),
            categories,
        };
        self.importer.tasks.save(task, reminders.as_deref()).await?;
        self.record(key.to_owned(), ImportItemKind::Task, Some(id.as_uuid())).await?;
        self.report.tasks += 1;
        Ok(())
    }

    async fn note(&mut self, item: &PstItem, key: &str, codepage: u16) -> DomainResult<()> {
        let converted = convert::note(item, codepage);
        let id = NoteId::from_uuid(self.id(key));
        let note = NoteRecord {
            id,
            account_id: Some(self.account),
            remote_id: None,
            title: converted.title,
            format: NoteFormat::Plain,
            body: converted.body,
            color: converted.color,
            is_pinned: false,
        };
        self.importer.notes.save(note).await?;
        self.record(key.to_owned(), ImportItemKind::Note, Some(id.as_uuid())).await?;
        self.report.notes += 1;
        Ok(())
    }
}
