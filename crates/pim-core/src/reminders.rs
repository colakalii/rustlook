//! Hatırlatıcılar: zamanlama hesabı ve arka plan daemon'u.
//!
//! Her hatırlatıcının sıradaki çalma zamanı `reminders.next_fire_at`'te tutulur;
//! daemon yalnızca `ix_reminders_due` üzerinden en yakın zamanı okur ve o ana
//! kadar uyur (en fazla [`ReminderDaemonConfig::max_sleep`]; saat değişikliği ve
//! uyku modundan sonra kendini düzeltir). Tekrarlayan etkinliklerde
//! hatırlatıcı çaldıktan sonra bir sonraki oluşuma kurulur. Uygulama
//! kapalıyken kaçırılan hatırlatıcılar `max_lateness`'tan eskiyse sessizce
//! yeniden kurulur, değilse bir kez çalar.

use crate::store;
use rustlook_core::ids::ReminderId;
use rustlook_core::model::{ReminderRecord, ReminderState, ReminderTarget, ReminderTrigger, TaskStatus};
use rustlook_core::ports::Clock;
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use std::sync::Arc;
use std::time::Duration;
use storage_sync::Storage;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

const MINUTE: i64 = 60_000;

/// Hatırlatıcının `after`'dan sonraki çalma zamanı ve ilgili oluşum başlangıcı.
///
/// # Errors
/// Depolama hatası.
pub async fn next_fire(storage: &Storage, reminder: &ReminderRecord, after: i64) -> DomainResult<Option<(i64, Option<i64>)>> {
    match (reminder.trigger, reminder.target) {
        (ReminderTrigger::At(at), _) => Ok((at > after).then_some((at, None))),
        (ReminderTrigger::BeforeStart { minutes }, ReminderTarget::Event(master)) => {
            let offset = minutes.saturating_mul(MINUTE);
            let start = store::next_instance_start(storage, master, after.saturating_add(offset)).await?;
            Ok(start.map(|s| (s - offset, Some(s))))
        }
        (ReminderTrigger::BeforeStart { minutes }, ReminderTarget::Task(task)) => {
            let Some(task) = store::load_task(storage, task).await? else { return Ok(None) };
            if task.status == TaskStatus::Completed {
                return Ok(None);
            }
            let fire = task.due_at.map(|due| (due - minutes.saturating_mul(MINUTE), Some(due)));
            Ok(fire.filter(|(at, _)| *at > after))
        }
    }
}

/// Öğenin tüm etkin hatırlatıcılarının `next_fire_at` değerini yeniden hesaplar
/// (etkinlik saati değişti, seri yeniden açıldı, görev son tarihi değişti).
///
/// # Errors
/// Depolama hatası.
pub async fn reschedule(storage: &Storage, target: ReminderTarget, now: i64) -> DomainResult<u64> {
    let mut changed = 0;
    for reminder in store::reminders_for(storage, target).await? {
        if reminder.state == ReminderState::Dismissed {
            continue;
        }
        // Ertelenmiş hatırlatıcı, erteleme bitene kadar olduğu gibi kalır.
        if reminder.snoozed_until.is_some_and(|s| s > now) {
            continue;
        }
        let next = next_fire(storage, &reminder, now).await?.map(|(at, _)| at);
        let state = if next.is_some() { ReminderState::Active } else { reminder.state };
        if next != reminder.next_fire_at || state != reminder.state {
            storage.writer().update_reminder(reminder.id, next, None, state).await?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// Öğeye “başlangıçtan N dakika önce” hatırlatıcıları kurar (öncekilerin yerine).
///
/// # Errors
/// Depolama hatası veya sınır aşımı.
pub async fn set_reminders(storage: &Storage, target: ReminderTarget, minutes_before: &[i64], now: i64) -> DomainResult<()> {
    let mut minutes: Vec<i64> = minutes_before.to_vec();
    minutes.sort_unstable();
    minutes.dedup();
    let mut records = Vec::with_capacity(minutes.len());
    for m in minutes {
        let mut record = ReminderRecord {
            id: ReminderId::new(),
            target,
            trigger: ReminderTrigger::BeforeStart { minutes: m },
            next_fire_at: None,
            snoozed_until: None,
            state: ReminderState::Active,
        };
        record.next_fire_at = next_fire(storage, &record, now).await?.map(|(at, _)| at);
        records.push(record);
    }
    storage.writer().replace_reminders(target, records).await?;
    Ok(())
}

/// Ertele: `until` zamanında yeniden çalar.
///
/// # Errors
/// Hatırlatıcı yoksa veya depolama hatası.
pub async fn snooze(storage: &Storage, id: ReminderId, until: i64) -> DomainResult<()> {
    if !storage.writer().update_reminder(id, Some(until), Some(until), ReminderState::Active).await? {
        return Err(DomainError::NotFound { entity: "reminder", id: id.to_string() });
    }
    Ok(())
}

/// Kapat: tekrarlayan etkinlikte sıradaki oluşuma kurulur, diğerlerinde biter.
///
/// # Errors
/// Hatırlatıcı yoksa veya depolama hatası.
pub async fn dismiss(storage: &Storage, id: ReminderId, now: i64) -> DomainResult<()> {
    let reminder = store::load_reminder(storage, id)
        .await?
        .ok_or_else(|| DomainError::NotFound { entity: "reminder", id: id.to_string() })?;
    let next = match reminder.target {
        ReminderTarget::Event(_) => next_fire(storage, &reminder, now).await?.map(|(at, _)| at),
        ReminderTarget::Task(_) => None,
    };
    let state = if next.is_some() { ReminderState::Active } else { ReminderState::Dismissed };
    storage.writer().update_reminder(id, next, None, state).await?;
    Ok(())
}

/// Daemon ayarları.
#[derive(Debug, Clone, Copy)]
pub struct ReminderDaemonConfig {
    /// Bundan eski kaçırılmış hatırlatıcılar çalmaz, yeniden kurulur.
    pub max_lateness_ms: i64,
    /// En uzun uyku (saat değişikliği/uyku modu sonrası düzeltme süresi).
    pub max_sleep: Duration,
    /// Bir turda en fazla işlenecek hatırlatıcı.
    pub batch: u32,
}

impl Default for ReminderDaemonConfig {
    fn default() -> Self {
        Self { max_lateness_ms: 12 * 60 * MINUTE, max_sleep: Duration::from_secs(60), batch: 100 }
    }
}

/// Bir turun sonucu.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReminderRun {
    /// Çalan (olay yayınlanan) hatırlatıcılar.
    pub fired: u64,
    /// Çok gecikmiş olduğu için sessizce yeniden kurulanlar.
    pub skipped_late: u64,
}

/// Arka plan hatırlatıcı daemon'u.
pub struct ReminderDaemon {
    storage: Arc<Storage>,
    clock: Arc<dyn Clock>,
    events: broadcast::Sender<SystemEvent>,
    config: ReminderDaemonConfig,
}

impl std::fmt::Debug for ReminderDaemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReminderDaemon").field("config", &self.config).finish_non_exhaustive()
    }
}

impl ReminderDaemon {
    /// Yeni daemon; çalan hatırlatıcılar `events` üzerinden
    /// [`SystemEvent::ReminderFired`] olarak yayınlanır.
    #[must_use]
    pub fn new(
        storage: Arc<Storage>,
        clock: Arc<dyn Clock>,
        events: broadcast::Sender<SystemEvent>,
        config: ReminderDaemonConfig,
    ) -> Self {
        Self { storage, clock, events, config }
    }

    /// Zamanı gelmiş hatırlatıcıları çalar ve sıradakini kurar.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn run_due(&self) -> DomainResult<ReminderRun> {
        let now = self.clock.now_ms();
        let mut run = ReminderRun::default();
        for reminder in store::due_reminders(&self.storage, now, self.config.batch).await? {
            let fire_at = reminder.next_fire_at.unwrap_or(now);
            let occurrence = match reminder.trigger {
                ReminderTrigger::BeforeStart { minutes } => Some(fire_at + minutes.saturating_mul(MINUTE)),
                ReminderTrigger::At(_) => None,
            };
            if now - fire_at > self.config.max_lateness_ms {
                run.skipped_late += 1;
            } else {
                run.fired += 1;
                // Alıcı yoksa (arayüz kapalı) olay kaybolur; hatırlatıcı yine de ilerler.
                let _ = self.events.send(SystemEvent::ReminderFired {
                    reminder_id: reminder.id,
                    target: reminder.target,
                    occurrence_start: occurrence,
                });
            }
            let after = occurrence.unwrap_or(fire_at).max(now);
            let next = match reminder.target {
                ReminderTarget::Event(_) => next_fire(&self.storage, &reminder, after).await?.map(|(at, _)| at),
                ReminderTarget::Task(_) => None,
            };
            let state = if next.is_some() { ReminderState::Active } else { ReminderState::Fired };
            self.storage.writer().update_reminder(reminder.id, next, None, state).await?;
        }
        Ok(run)
    }

    /// İptal edilene kadar çalışır. `wake` olay akışındaki
    /// [`SystemEvent::RemindersChanged`] daemon'u erken uyandırır.
    pub async fn run(self, mut wake: broadcast::Receiver<SystemEvent>, cancel: CancellationToken) {
        loop {
            if let Err(e) = self.run_due().await {
                tracing::warn!(error = %e, "hatırlatıcı turu başarısız");
            }
            let sleep = match store::next_reminder_at(&self.storage).await {
                Ok(Some(at)) => {
                    let wait = u64::try_from((at - self.clock.now_ms()).max(0)).unwrap_or(0);
                    Duration::from_millis(wait).min(self.config.max_sleep)
                }
                Ok(None) => self.config.max_sleep,
                Err(e) => {
                    tracing::warn!(error = %e, "sıradaki hatırlatıcı okunamadı");
                    self.config.max_sleep
                }
            };
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(sleep) => {}
                event = wake.recv() => match event {
                    Ok(SystemEvent::RemindersChanged) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            }
        }
    }
}
