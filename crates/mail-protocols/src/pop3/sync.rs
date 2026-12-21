//! POP3 → yerel depo senkronizasyonu.
//!
//! POP3'te sunucu yalnızca Gelen Kutusu'nu tutar; klasör, bayrak ve
//! değişiklik bildirimi yoktur. Bu yüzden:
//!
//! 1. `UIDL` listesi yerel UIDL defteriyle karşılaştırılır; yalnızca yeni
//!    iletiler indirilir. Defter e-postadan bağımsızdır: yerelde silinen ileti
//!    bir daha inmez.
//! 2. İndirme boru hattıyla (PIPELINING) partiler halinde yapılır; bir parti
//!    ayrıştırılırken bir sonraki indirilir (G/Ç ile CPU örtüşür).
//! 3. Her parti, UIDL'leriyle birlikte tek işlemde depoya yazılır.
//! 4. Sunucudan silme (`DELE`) yalnızca saklama kuralı gerektiriyorsa ve
//!    yerel kopya diske kalıcı olarak yazıldıktan (fsync) **sonra** yapılır.
//!    Silme `QUIT` onaylanana kadar sunucuda geri alınabilir durumdadır;
//!    bağlantı koparsa hiçbir ileti kaybolmaz.

use super::session::{Pop3Listing, Pop3Session};
use crate::ingest::{RemoteMeta, parse_stored};
use crate::progress::{ProgressSink, SyncProgress};
use futures::StreamExt;
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{BlobRef, CursorKind, FolderRole, MessageFlags, NewFolder, NewMessage, Pop3Seen};
use rustlook_core::ports::{Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use parser_engine::ParseLimits;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Aynı ileti bu kadar kez bağlantıyı düşürür veya indirilemezse uygulama
/// oturumu boyunca atlanır (diğer iletilerin inmesini engellemesin).
const MAX_ATTEMPTS: u32 = 3;

const SKIPPED_CURSOR_VERSION: u32 = 2;

/// Tarih sınırı nedeniyle atlanan UIDL'ler (Gelen Kutusu imlecinde).
#[derive(serde::Serialize, serde::Deserialize)]
struct SkippedCursor {
    v: u32,
    uidls: Vec<String>,
}

/// Sunucudaki kopyanın ne zaman silineceği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pop3Retention {
    /// Kopyayı sunucuda bırak (varsayılan; en güvenlisi).
    LeaveOnServer {
        /// İndirildikten bu kadar gün sonra sunucudan sil.
        delete_after_days: Option<u32>,
        /// Kullanıcı yerelde kalıcı olarak silince sunucudan da sil.
        delete_when_removed_locally: bool,
    },
    /// İndirilip diske kalıcı yazıldıktan hemen sonra sunucudan sil.
    DeleteAfterDownload,
}

impl Default for Pop3Retention {
    fn default() -> Self {
        Self::LeaveOnServer {
            delete_after_days: None,
            delete_when_removed_locally: false,
        }
    }
}

/// POP3 senkronizasyon ayarları.
#[derive(Debug, Clone)]
pub struct Pop3Options {
    /// Tek partide indirilecek ileti (boru hattı derinliği).
    pub batch_size: usize,
    /// Eşzamanlı ayrıştırılacak ileti.
    pub parse_parallelism: usize,
    /// Saklama kuralı.
    pub retention: Pop3Retention,
    /// MIME sınırları.
    pub limits: ParseLimits,
    /// Bu andan (epoch ms) eski iletiler indirilmez. Tarih her ileti için
    /// tek tek denetlenir (sunucu destekliyorsa `TOP n 0` ile yalnız
    /// başlıklardan, yoksa indirilen iletiden); tahmin yapılmaz, ileti kaçmaz.
    pub since_ms: Option<i64>,
    /// Tarih sınırından eski iletiler de `RETR` edilip atılsın mı? Gmail
    /// iletileri yaklaşık 250'lik partilerle, en eskiden başlayarak sunar ve
    /// bir iletiyi ancak `RETR` edilince geçer; atlanan eski iletiler
    /// indirilmezse sonraki partiler hiç gelmez.
    pub retrieve_skipped: bool,
}

impl Default for Pop3Options {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
        Self {
            batch_size: 32,
            parse_parallelism: cores.clamp(2, 8),
            retention: Pop3Retention::default(),
            limits: ParseLimits::default(),
            since_ms: None,
            retrieve_skipped: false,
        }
    }
}

/// Tek senkronizasyonun özeti.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pop3SyncReport {
    /// Sunucudaki ileti sayısı.
    pub on_server: usize,
    /// İndirilip depoya yazılan.
    pub downloaded: usize,
    /// İndirilemeyen veya ayrıştırılamayan (sonraki turda yeniden denenir).
    pub failed: usize,
    /// Sunucudan silinen.
    pub deleted_on_server: usize,
    /// Tarih sınırından eski olduğu için atlanan.
    pub skipped_old: usize,
    /// Bu turda yeni (deftere girmemiş) ileti vardı. Gmail gibi sunucular
    /// her oturumda iletilerin bir kısmını listeler; o zaman hemen yeni bir
    /// tur gerekir.
    pub had_new: bool,
    /// Gmail kipi: sunucu yalnız zaten bilinen (indirilmiş/atlanmış) iletileri
    /// listeledi. Gmail "indirildi" işaretini birkaç saniye geç işler; bu
    /// durumda kısa aralarla yeniden denenmeli, yoksa sıradaki parti beklenir.
    pub stale_listing: bool,
}

/// POP3 senkronizasyon motoru.
pub struct Pop3Synchronizer {
    store: Arc<dyn MailSyncStore>,
    clock: Arc<dyn Clock>,
    account_id: AccountId,
    options: Pop3Options,
    progress: Option<ProgressSink>,
    /// UIDL → art arda başarısız indirme sayısı (yalnız bellekte).
    failures: std::sync::Mutex<HashMap<String, u32>>,
}

impl std::fmt::Debug for Pop3Synchronizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pop3Synchronizer")
            .field("account_id", &self.account_id)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Bir partinin ayrıştırma görevi.
type ParseTask = tokio::task::JoinHandle<Vec<(String, DomainResult<NewMessage>)>>;

impl Pop3Synchronizer {
    /// Yeni motor.
    #[must_use]
    pub fn new(store: Arc<dyn MailSyncStore>, clock: Arc<dyn Clock>, account_id: AccountId, options: Pop3Options) -> Self {
        Self {
            store,
            clock,
            account_id,
            options,
            progress: None,
            failures: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// İndirme ilerlemesini bildirecek geri çağrı.
    #[must_use]
    pub fn with_progress(mut self, sink: ProgressSink) -> Self {
        self.progress = Some(sink);
        self
    }

    fn attempts(&self, uidl: &str) -> u32 {
        self.failures.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(uidl).copied().unwrap_or(0)
    }

    fn note_failure(&self, uidl: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = failures.entry(uidl.to_owned()).or_insert(0);
        *count += 1;
        if *count == MAX_ATTEMPTS {
            tracing::warn!(%uidl, "POP3 iletisi {MAX_ATTEMPTS} kez indirilemedi; bu oturumda atlanacak");
        }
    }

    fn report_progress(&self, done: usize, total: usize) {
        if let Some(sink) = &self.progress {
            let done = u64::try_from(done).unwrap_or(u64::MAX);
            let total = u64::try_from(total).unwrap_or(u64::MAX);
            sink(SyncProgress {
                folder: "Gelen Kutusu".to_owned(),
                done,
                total,
                remaining: 0,
            });
        }
    }

    /// Tarih sınırı nedeniyle atlanmış UIDL'ler (Gelen Kutusu imlecinde JSON).
    async fn skipped_uidls(&self, inbox: FolderId) -> DomainResult<HashSet<String>> {
        let raw = self
            .store
            .sync_cursor(self.account_id, CursorKind::Folder, inbox.as_uuid())
            .await?;
        // Biçim 2: {"v":2,"uidls":[…]}. Eski biçim (düz liste) tahminle
        // atlananları içerebilir; yok sayılır ve tarihler yeniden denetlenir.
        Ok(raw
            .and_then(|json| serde_json::from_str::<SkippedCursor>(&json).ok())
            .filter(|c| c.v == SKIPPED_CURSOR_VERSION)
            .map(|c| c.uidls)
            .unwrap_or_default()
            .into_iter()
            .collect())
    }

    async fn save_skipped(&self, inbox: FolderId, skipped: &HashSet<String>) -> DomainResult<()> {
        let cursor = if skipped.is_empty() {
            None
        } else {
            let mut uidls: Vec<String> = skipped.iter().cloned().collect();
            uidls.sort();
            let cursor = SkippedCursor { v: SKIPPED_CURSOR_VERSION, uidls };
            Some(serde_json::to_string(&cursor).map_err(|e| DomainError::Integrity(format!("UIDL listesi: {e}")))?)
        };
        self.store
            .save_sync_cursor(self.account_id, CursorKind::Folder, inbox.as_uuid(), cursor)
            .await
    }

    /// POP3 hesabının yerel klasörlerini (Gelen, Gönderilmiş, Taslaklar, Çöp)
    /// yoksa oluşturur; Gelen Kutusu'nu döndürür.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn ensure_local_folders(&self) -> DomainResult<FolderId> {
        let existing = self.store.sync_folders(self.account_id).await?;
        let mut inbox = existing.iter().find(|f| f.role == FolderRole::Inbox).map(|f| f.id);
        for (role, name) in [
            (FolderRole::Inbox, "Gelen Kutusu"),
            (FolderRole::Sent, "Gönderilmiş Öğeler"),
            (FolderRole::Drafts, "Taslaklar"),
            (FolderRole::Trash, "Silinmiş Öğeler"),
            (FolderRole::Junk, "Önemsiz E-posta"),
            (FolderRole::Archive, "Arşiv"),
        ] {
            if existing.iter().any(|f| f.role == role) {
                continue;
            }
            let id = FolderId::new();
            self.store
                .upsert_folder(NewFolder {
                    id,
                    account_id: self.account_id,
                    parent_id: None,
                    remote_id: None,
                    name: name.to_owned(),
                    role,
                })
                .await?;
            if role == FolderRole::Inbox {
                inbox = Some(id);
            }
        }
        inbox.ok_or_else(|| DomainError::Integrity("POP3 Gelen Kutusu oluşturulamadı".into()))
    }

    /// Tam bir tur: yeni iletileri indirir, saklama kuralını uygular ve
    /// oturumu `QUIT` ile kapatır (silmeler ancak o zaman kalıcı olur).
    ///
    /// # Errors
    /// Ağ, kimlik veya depolama hatası; sunucu `UIDL` desteklemiyorsa doğrulama hatası.
    pub async fn sync(&self, session: &mut dyn Pop3Session, cancel: &CancellationToken) -> DomainResult<Pop3SyncReport> {
        if !session.capabilities().uidl {
            return Err(DomainError::Validation(
                "POP3 sunucusu UIDL desteklemiyor; iletiler tekrar indirilmeden izlenemez".into(),
            ));
        }
        let inbox = self.ensure_local_folders().await?;
        let listing = session.listing().await?;
        let ledger: HashMap<String, Pop3Seen> = self
            .store
            .pop3_ledger(self.account_id)
            .await?
            .into_iter()
            .map(|seen| (seen.uidl.clone(), seen))
            .collect();
        let mut report = Pop3SyncReport {
            on_server: listing.len(),
            ..Pop3SyncReport::default()
        };

        // Sunucunun artık listelemediği UIDL'ler defterden çıkar (yerel e-posta kalır).
        let listed: HashSet<&str> = listing.iter().map(|l| l.uidl.as_str()).collect();
        let gone: Vec<String> = ledger.keys().filter(|u| !listed.contains(u.as_str())).cloned().collect();
        self.store.forget_pop3(self.account_id, gone).await?;

        // Tarih sınırı: daha önce "eski" diye atlananlar yeniden indirilmez.
        let mut skipped = if self.options.since_ms.is_some() {
            self.skipped_uidls(inbox).await?
        } else {
            HashSet::new()
        };
        let skipped_before = skipped.len();
        skipped.retain(|u| listed.contains(u.as_str()));
        let mut fresh: Vec<&Pop3Listing> = listing
            .iter()
            .filter(|l| !ledger.contains_key(&l.uidl) && !skipped.contains(&l.uidl))
            .collect();
        report.had_new = !fresh.is_empty();
        report.stale_listing = self.options.retrieve_skipped && fresh.is_empty() && !listing.is_empty();
        // Tarih sınırı: başlıklar TOP ile okunur; sınırdan eski olanlar indirilmez.
        let mut old_by_header = Vec::new();
        if let Some(since) = self.options.since_ms
            && session.capabilities().top
            && !fresh.is_empty()
        {
            let mut keep = Vec::with_capacity(fresh.len());
            for chunk in fresh.chunks(200) {
                let msgnos: Vec<u32> = chunk.iter().map(|l| l.msgno).collect();
                let dates = session.header_dates(&msgnos).await?;
                for (listing, date) in chunk.iter().zip(dates) {
                    if date.is_some_and(|d| d < since) {
                        old_by_header.push(listing.uidl.clone());
                    } else {
                        keep.push(*listing);
                    }
                }
            }
            fresh = keep;
        }
        // Daha önce sorun çıkaran iletiler sona; sınırı aşanlar bu oturumda atlanır.
        let before = fresh.len();
        fresh.retain(|l| self.attempts(&l.uidl) < MAX_ATTEMPTS);
        report.failed += before - fresh.len();
        fresh.sort_by_key(|l| self.attempts(&l.uidl));
        let (downloaded, mut old) = self.download(session, inbox, &fresh, cancel, &mut report).await?;
        if self.options.retrieve_skipped && !cancel.is_cancelled() {
            // Gmail: atlanan eski iletiler de RETR edilmeli ki sonraki parti gelsin.
            let numbers: HashMap<&str, u32> = listing.iter().map(|l| (l.uidl.as_str(), l.msgno)).collect();
            let pending: Vec<u32> = old_by_header
                .iter()
                .chain(skipped.iter())
                .filter_map(|u| numbers.get(u.as_str()).copied())
                .collect();
            for chunk in pending.chunks(self.options.batch_size.max(1)) {
                if cancel.is_cancelled() {
                    break;
                }
                session.discard(chunk).await?;
            }
        }
        old.extend(old_by_header);
        if self.options.since_ms.is_some() {
            report.skipped_old = old.len();
            let changed = !old.is_empty() || skipped.len() != skipped_before;
            skipped.extend(old);
            if changed {
                self.save_skipped(inbox, &skipped).await?;
            }
        }

        let to_delete = self.deletion_candidates(&listing, &ledger, &downloaded);
        if !to_delete.is_empty() && !cancel.is_cancelled() {
            // Önce yerel kopya diske kalıcı yazılır, sonra sunucudan silinir.
            self.store.make_durable().await?;
            let msgnos: Vec<u32> = to_delete.iter().map(|l| l.msgno).collect();
            session.delete(&msgnos).await?;
            session.quit().await?;
            report.deleted_on_server = to_delete.len();
            let uidls = to_delete.iter().map(|l| l.uidl.clone()).collect();
            self.store.forget_pop3(self.account_id, uidls).await?;
        } else {
            session.quit().await?;
        }
        Ok(report)
    }

    /// Yeni iletileri partiler halinde indirir. İndirilen UIDL'leri ve tarih
    /// sınırından eski olduğu için atlananları döndürür.
    async fn download(
        &self,
        session: &mut dyn Pop3Session,
        inbox: FolderId,
        fresh: &[&Pop3Listing],
        cancel: &CancellationToken,
        report: &mut Pop3SyncReport,
    ) -> DomainResult<(HashSet<String>, Vec<String>)> {
        let mut downloaded = HashSet::new();
        let mut old = Vec::new();
        let mut pending: Option<ParseTask> = None;
        let mut processed = 0usize;
        let total = fresh.len();
        self.report_progress(0, total);
        for batch in fresh.chunks(self.options.batch_size.max(1)) {
            if cancel.is_cancelled() {
                break;
            }
            let msgnos: Vec<u32> = batch.iter().map(|l| l.msgno).collect();
            let retrieved = session.retrieve(&msgnos, &self.store).await;
            // Önceki parti, bu parti inerken ayrıştırıldı; şimdi yazılır.
            if let Some(task) = pending.take() {
                self.ingest(inbox, task, report, &mut downloaded, &mut old).await?;
                self.report_progress(processed, total);
            }
            let mut blobs = Vec::with_capacity(batch.len());
            let mut broken = None;
            for (listing, result) in batch.iter().zip(retrieved?) {
                match result {
                    Ok(blob) => blobs.push((listing.uidl.clone(), blob)),
                    Err(error) => {
                        tracing::warn!(uidl = %listing.uidl, size = listing.size, %error, "POP3 iletisi indirilemedi");
                        report.failed += 1;
                        self.note_failure(&listing.uidl);
                        if crate::imap::sync::is_fatal(&error) {
                            broken = Some(error);
                            break;
                        }
                    }
                }
            }
            processed += batch.len();
            pending = Some(self.spawn_parse(blobs));
            if let Some(error) = broken {
                // Bağlantı koptu: o ana kadar inenler yazılır, tur hatayla biter.
                if let Some(task) = pending.take() {
                    self.ingest(inbox, task, report, &mut downloaded, &mut old).await?;
                }
                return Err(error);
            }
        }
        if let Some(task) = pending.take() {
            self.ingest(inbox, task, report, &mut downloaded, &mut old).await?;
        }
        self.report_progress(processed, total);
        Ok((downloaded, old))
    }

    fn spawn_parse(&self, blobs: Vec<(String, BlobRef)>) -> ParseTask {
        let store = Arc::clone(&self.store);
        let limits = self.options.limits.clone();
        let now = self.clock.now_ms();
        let parallelism = self.options.parse_parallelism.max(1);
        tokio::spawn(async move {
            futures::stream::iter(blobs)
                .map(|(uidl, blob)| {
                    let store = Arc::clone(&store);
                    let limits = limits.clone();
                    async move {
                        let meta = RemoteMeta {
                            uid: 0,
                            flags: MessageFlags::default(),
                            modseq: None,
                            received_at: None,
                            size: blob.size_plain,
                        };
                        let parsed = parse_stored(&store, &blob, meta, &limits, now).await.map(|mut message| {
                            message.remote_uid = None;
                            message.remote_id = Some(format!("pop3:{uidl}"));
                            message
                        });
                        (uidl, parsed)
                    }
                })
                .buffered(parallelism)
                .collect()
                .await
        })
    }

    async fn ingest(
        &self,
        inbox: FolderId,
        task: ParseTask,
        report: &mut Pop3SyncReport,
        downloaded: &mut HashSet<String>,
        old: &mut Vec<String>,
    ) -> DomainResult<()> {
        let parsed = task.await.map_err(|e| DomainError::TaskFailed {
            context: "POP3 ayrıştırma",
            message: e.to_string(),
        })?;
        let mut batch = Vec::with_capacity(parsed.len());
        for (uidl, result) in parsed {
            match result {
                Ok(message) => {
                    let date = message.sent_at.unwrap_or(message.received_at);
                    if self.options.since_ms.is_some_and(|since| date < since) {
                        old.push(uidl);
                    } else {
                        batch.push((uidl, message));
                    }
                }
                Err(error) => {
                    tracing::warn!(%uidl, %error, "POP3 iletisi ayrıştırılamadı");
                    report.failed += 1;
                }
            }
        }
        if batch.is_empty() {
            return Ok(());
        }
        let uidls: Vec<String> = batch.iter().map(|(u, _)| u.clone()).collect();
        self.store.ingest_pop3(self.account_id, inbox, batch).await?;
        {
            let mut failures = self.failures.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for uidl in &uidls {
                failures.remove(uidl);
            }
        }
        report.downloaded += uidls.len();
        downloaded.extend(uidls);
        Ok(())
    }

    /// Saklama kuralına göre sunucudan silinecekler. Yalnızca yerelde
    /// defterde (yani güvenle saklanmış) olan iletiler aday olabilir.
    fn deletion_candidates<'a>(
        &self,
        listing: &'a [Pop3Listing],
        ledger: &HashMap<String, Pop3Seen>,
        downloaded: &HashSet<String>,
    ) -> Vec<&'a Pop3Listing> {
        let now = self.clock.now_ms();
        listing
            .iter()
            .filter(|l| {
                let just_downloaded = downloaded.contains(&l.uidl);
                let seen = ledger.get(&l.uidl);
                if !just_downloaded && seen.is_none() {
                    return false;
                }
                match self.options.retention {
                    Pop3Retention::DeleteAfterDownload => true,
                    Pop3Retention::LeaveOnServer {
                        delete_after_days,
                        delete_when_removed_locally,
                    } => {
                        let removed = seen.is_some_and(|s| !s.message_present);
                        let first_seen = seen.map_or(now, |s| s.first_seen_at);
                        let expired = delete_after_days
                            .is_some_and(|days| now.saturating_sub(first_seen) >= i64::from(days).saturating_mul(DAY_MS));
                        (delete_when_removed_locally && removed) || expired
                    }
                }
            })
            .collect()
    }
}
