//! Klasör senkronizasyon motoru (RFC 4549 "disconnected client" + RFC 7162).
//!
//! Bir klasör için sıra:
//!
//! 1. `SELECT` (QRESYNC varsa son `UIDVALIDITY`/`HIGHESTMODSEQ` ile).
//! 2. `UIDVALIDITY` değiştiyse yerel UID'ler geçersizdir: klasör sıfırlanır.
//! 3. Silinenler: QRESYNC `VANISHED`; yoksa `UID SEARCH ALL` ile yerel küme farkı.
//! 4. Bayrak değişiklikleri: CONDSTORE `CHANGEDSINCE`; yoksa bilinen UID'lerin tam bayrak listesi.
//! 5. Yeni iletiler (`UID >= eski UIDNEXT`): en yeniden eskiye, parça parça indirilir ve
//!    küçük partiler halinde depoya yazılır. Boyutu sınırı aşanların yalnızca başlığı alınır.
//! 6. Durum (`UIDVALIDITY`, `UIDNEXT`, `HIGHESTMODSEQ`) **en son** kaydedilir: yarıda
//!    kesilen bir senkronizasyon bir sonraki turda aynı noktadan güvenle tekrarlanır
//!    (tüm depo işlemleri idempotenttir).

use super::session::{ImapSession, QresyncParams, Section};
use super::uidset;
use crate::ingest::{RemoteMeta, ingest_full, ingest_headers};
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{FolderRole, FolderSyncState, NewFolder, NewMessage, RemoteFlagUpdate, SyncFolder};
use rustlook_core::ports::{BoxedAsyncRead, Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use parser_engine::ParseLimits;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use crate::progress::{ProgressSink, SyncProgress};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

/// Senkronizasyon ayarları.
#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// İlk senkronizasyonda indirilecek en fazla ileti (en yeniler). Eskiler sonraki
    /// fazlarda geri doldurma ile alınır.
    pub initial_window: usize,
    /// Her turda geri doldurulacak (sunucuda olup yerelde olmayan) eski ileti.
    pub backfill_batch: usize,
    /// Bundan büyük iletilerin yalnızca başlığı otomatik indirilir.
    pub max_auto_download: u64,
    /// Parçalı indirme boyutu.
    pub chunk_size: u32,
    /// Depoya tek seferde yazılacak ileti.
    pub ingest_batch: usize,
    /// MIME sınırları.
    pub limits: ParseLimits,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            initial_window: 500,
            backfill_batch: 1000,
            max_auto_download: 25 * 1024 * 1024,
            chunk_size: 1024 * 1024,
            ingest_batch: 25,
            limits: ParseLimits::default(),
        }
    }
}

/// Tek klasörün senkronizasyon özeti.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderSyncReport {
    /// `UIDVALIDITY` değiştiği için klasör sıfırlandı mı?
    pub reset: bool,
    /// Eklenen/güncellenen iletiler.
    pub ingested: u64,
    /// Bayrağı değişen iletiler.
    pub flags_changed: u64,
    /// Silinen iletiler.
    pub removed: u64,
    /// Henüz indirilmemiş eski iletiler (sonraki turlarda alınır).
    pub backfill_remaining: u64,
}

/// Oturumu veya turu sonlandırması gereken hata mı?
pub(crate) const fn is_fatal(error: &DomainError) -> bool {
    error.is_transient() || matches!(error, DomainError::Cancelled | DomainError::AuthRequired(_) | DomainError::Network(_))
}

/// IMAP → yerel depo senkronizasyon motoru.
pub struct ImapSynchronizer {
    store: Arc<dyn MailSyncStore>,
    clock: Arc<dyn Clock>,
    account_id: AccountId,
    options: SyncOptions,
    progress: Option<ProgressSink>,
}

impl std::fmt::Debug for ImapSynchronizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapSynchronizer")
            .field("account_id", &self.account_id)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl ImapSynchronizer {
    /// Yeni motor.
    #[must_use]
    pub fn new(store: Arc<dyn MailSyncStore>, clock: Arc<dyn Clock>, account_id: AccountId, options: SyncOptions) -> Self {
        Self {
            store,
            clock,
            account_id,
            options,
            progress: None,
        }
    }

    /// İndirme ilerlemesini bildirecek alıcı.
    #[must_use]
    pub fn with_progress(mut self, sink: ProgressSink) -> Self {
        self.progress = Some(sink);
        self
    }

    /// Depo.
    #[must_use]
    pub fn store(&self) -> &Arc<dyn MailSyncStore> {
        &self.store
    }

    /// Hesap.
    #[must_use]
    pub const fn account_id(&self) -> AccountId {
        self.account_id
    }

    /// Sunucudaki klasör ağacını yerelle birleştirir; yerel klasör listesini döndürür.
    ///
    /// Sunucuda olmayan klasörler silinmez (yerel taslak klasörü olabilir); yeni
    /// klasörler üst klasörleriyle birlikte eklenir.
    ///
    /// # Errors
    /// Ağ veya depolama hatası.
    pub async fn sync_folder_tree(&self, session: &mut dyn ImapSession) -> DomainResult<Vec<SyncFolder>> {
        let remote = session.list_mailboxes().await?;
        let local = self.store.sync_folders(self.account_id).await?;
        let mut by_remote: HashMap<String, FolderId> = local
            .iter()
            .filter_map(|f| f.remote_id.clone().map(|r| (r, f.id)))
            .collect();
        let mut taken_roles: HashSet<FolderRole> = local.iter().map(|f| f.role).filter(|r| *r != FolderRole::Custom).collect();
        // Üst klasörler önce gelsin.
        let mut remote = remote;
        remote.sort_by_key(|m| m.name.len());
        for mailbox in remote {
            if by_remote.contains_key(&mailbox.name) {
                continue;
            }
            let parent_id = mailbox.delimiter.as_deref().and_then(|d| {
                mailbox
                    .name
                    .rsplit_once(d)
                    .and_then(|(parent, _)| by_remote.get(parent).copied())
            });
            // Rol hesap başına tektir; ikinci aday özel klasör olur.
            let role = if mailbox.role == FolderRole::Custom || taken_roles.insert(mailbox.role) {
                mailbox.role
            } else {
                FolderRole::Custom
            };
            let id = FolderId::new();
            self.store
                .upsert_folder(NewFolder {
                    id,
                    account_id: self.account_id,
                    parent_id,
                    remote_id: Some(mailbox.name.clone()),
                    name: mailbox.display_name.clone(),
                    role,
                })
                .await?;
            by_remote.insert(mailbox.name, id);
        }
        self.store.sync_folders(self.account_id).await
    }

    /// Tek klasörü senkronize eder.
    ///
    /// # Errors
    /// Ağ, depolama veya iptal.
    pub async fn sync_folder(
        &self,
        session: &mut dyn ImapSession,
        folder: &SyncFolder,
        cancel: &CancellationToken,
    ) -> DomainResult<FolderSyncReport> {
        let Some(remote_name) = folder.remote_id.as_deref() else {
            return Ok(FolderSyncReport::default());
        };
        let caps = session.capabilities();
        let mut state = folder.state;
        let qresync = match (caps.qresync, state.uid_validity, state.highest_modseq) {
            (true, Some(uid_validity), Some(modseq)) => Some(QresyncParams { uid_validity, modseq }),
            _ => None,
        };
        let used_qresync = qresync.is_some();
        let selected = session.select(remote_name, qresync).await?;
        let mut report = FolderSyncReport::default();

        if state.uid_validity.is_some() && selected.uid_validity != state.uid_validity {
            tracing::info!(folder = %folder.id, "UIDVALIDITY değişti; klasör yeniden senkronize edilecek");
            report.removed = self.store.reset_folder(folder.id).await?;
            report.reset = true;
            state = FolderSyncState::default();
        }

        let known = self.store.known_uids(folder.id).await?;
        let first_sync = state.uid_next.is_none();

        // --- Silinenler ve bayraklar ---
        if !first_sync && !known.is_empty() {
            let condstore_delta = match (state.highest_modseq, selected.highest_modseq) {
                (Some(old), Some(new)) if caps.condstore => Some((old, new)),
                _ => None,
            };
            let (changed, vanished) = match condstore_delta {
                // QRESYNC: değişiklikler ve silinenler SELECT yanıtıyla geldi.
                Some(_) if used_qresync => (selected.changed.clone(), uidset::intersect(&known, &selected.vanished)),
                // CONDSTORE: yalnızca değişen bayraklar; silinenler küme farkıyla.
                Some((old, new)) => {
                    let changed = if new > old {
                        session.fetch_changes(old).await?.changed
                    } else {
                        Vec::new()
                    };
                    (changed, self.missing_on_server(session, &known).await?)
                }
                // Uzantı yok: tam karşılaştırma.
                None => {
                    let vanished = self.missing_on_server(session, &known).await?;
                    (session.fetch_flags(&known).await?, vanished)
                }
            };
            if !vanished.is_empty() {
                report.removed += self.store.remove_remote_messages(folder.id, vanished).await?;
            }
            let updates: Vec<RemoteFlagUpdate> = changed
                .into_iter()
                .map(|c| RemoteFlagUpdate {
                    uid: c.uid,
                    flags: c.flags,
                    modseq: c.modseq,
                })
                .collect();
            if !updates.is_empty() {
                report.flags_changed = self.store.apply_remote_flags(folder.id, updates).await?;
            }
        }

        // --- Yeni iletiler ---
        let since = state.uid_next.unwrap_or(1);
        let mut new_uids = session.uid_search_from(since).await?;
        let known_set: HashSet<u32> = known.iter().copied().collect();
        new_uids.retain(|uid| !known_set.contains(uid));
        new_uids.sort_unstable_by(|a, b| b.cmp(a));
        if first_sync {
            new_uids.truncate(self.options.initial_window);
        }

        // --- Geri doldurma: sunucuda olup yerelde olmayan eski iletiler ---
        // İlk tur en yenileri hızlıca getirir; eskiler her turda bir parti
        // halinde, en yeniden eskiye indirilir.
        let mut backfill = Vec::new();
        let mut backfill_remaining = 0_u64;
        if u64::from(selected.exists) > known.len() as u64 + new_uids.len() as u64 {
            let queued: HashSet<u32> = new_uids.iter().copied().collect();
            let mut missing: Vec<u32> = session
                .uid_search_all()
                .await?
                .into_iter()
                .filter(|uid| !known_set.contains(uid) && !queued.contains(uid))
                .collect();
            missing.sort_unstable_by(|a, b| b.cmp(a));
            let take = self.options.backfill_batch.max(1).min(missing.len());
            backfill_remaining = (missing.len() - take) as u64;
            missing.truncate(take);
            backfill = missing;
        }
        let mut wanted = new_uids.clone();
        wanted.extend_from_slice(&backfill);
        report.ingested = self.download(session, folder, &wanted, backfill_remaining, cancel).await?;
        report.backfill_remaining = backfill_remaining;

        let next = FolderSyncState {
            uid_validity: selected.uid_validity,
            uid_next: selected
                .uid_next
                .or_else(|| new_uids.first().and_then(|max| max.checked_add(1)))
                .or(state.uid_next),
            highest_modseq: selected.highest_modseq,
            last_synced_at: Some(self.clock.now_ms()),
        };
        self.store.save_folder_state(folder.id, next).await?;
        Ok(report)
    }

    async fn missing_on_server(&self, session: &mut dyn ImapSession, known: &[u32]) -> DomainResult<Vec<u32>> {
        let on_server: HashSet<u32> = session.uid_search_all().await?.into_iter().collect();
        Ok(known.iter().copied().filter(|uid| !on_server.contains(uid)).collect())
    }

    /// İletileri indirir ve partiler halinde depoya yazar.
    async fn download(
        &self,
        session: &mut dyn ImapSession,
        folder: &SyncFolder,
        uids: &[u32],
        remaining: u64,
        cancel: &CancellationToken,
    ) -> DomainResult<u64> {
        let folder_id = folder.id;
        let mut total = 0_u64;
        let mut done = 0_u64;
        let report = |done: u64| {
            if let Some(sink) = &self.progress {
                sink(SyncProgress { folder: folder.name.clone(), done, total: uids.len() as u64, remaining });
            }
        };
        if !uids.is_empty() {
            report(0);
        }
        for batch in uids.chunks(self.options.ingest_batch.max(1)) {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }
            let summaries = session.fetch_summaries(batch).await?;
            let mut messages = Vec::with_capacity(summaries.len());
            // Sunucu sırası garantili değil: en yeniden eskiye.
            let mut summaries = summaries;
            summaries.sort_unstable_by_key(|s| std::cmp::Reverse(s.uid));
            for summary in summaries {
                let meta = RemoteMeta {
                    uid: summary.uid,
                    flags: summary.flags,
                    modseq: summary.modseq,
                    received_at: summary.internal_date,
                    size: summary.size,
                };
                let headers_only = summary.size > self.options.max_auto_download;
                let uid = meta.uid;
                match self.fetch_message(session, meta, headers_only).await {
                    Ok(message) => messages.push(message),
                    // Bağlantı/oturum hataları turu bitirir; tek iletinin bozukluğu bitirmez.
                    Err(error) if is_fatal(&error) => return Err(error),
                    Err(error) => tracing::warn!(folder = %folder.name, uid, %error, "ileti alınamadı; atlandı"),
                }
            }
            total += self.store.ingest_messages(self.account_id, folder_id, messages).await?.len() as u64;
            done += batch.len() as u64;
            report(done);
        }
        Ok(total)
    }

    /// Tek iletiyi parça parça indirip ayrıştırır. İndirme (oturum) ile
    /// depolama (boru tüketicisi) aynı görevde eşzamanlı ilerler.
    async fn fetch_message(&self, session: &mut dyn ImapSession, meta: RemoteMeta, headers_only: bool) -> DomainResult<NewMessage> {
        let (mut writer, reader) = tokio::io::duplex(usize::try_from(self.options.chunk_size).unwrap_or(1 << 20));
        let section = if headers_only { Section::Header } else { Section::Full };
        let chunk = self.options.chunk_size.max(1024);
        let produce = async {
            let mut offset = 0_u64;
            loop {
                let data = session.fetch_chunk(meta.uid, section, offset, chunk).await?;
                if !data.is_empty() {
                    writer
                        .write_all(&data)
                        .await
                        .map_err(|e| DomainError::io("ileti borusu", &e))?;
                }
                offset += data.len() as u64;
                if data.len() < usize::try_from(chunk).unwrap_or(usize::MAX) {
                    break;
                }
            }
            writer.shutdown().await.map_err(|e| DomainError::io("ileti borusu", &e))?;
            drop(writer);
            Ok::<u64, DomainError>(offset)
        };
        let reader: BoxedAsyncRead = Box::pin(reader);
        let now = self.clock.now_ms();
        let consume = async {
            if headers_only {
                ingest_headers(reader, meta, &self.options.limits, now).await
            } else {
                ingest_full(&self.store, reader, meta, &self.options.limits, now).await
            }
        };
        match tokio::join!(produce, consume) {
            (Ok(_), consumed) => consumed,
            // Tüketici önce düştüyse boru kopar; asıl neden tüketicinin hatasıdır.
            (Err(DomainError::Io { .. }), Err(consumed)) => Err(consumed),
            (Err(produced), _) => Err(produced),
        }
    }
}
