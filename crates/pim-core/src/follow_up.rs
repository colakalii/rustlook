//! E-posta takibi (Outlook "Takip için bayrakla" + "Anımsatıcı ekle").
//!
//! Bayraklı bir e-postanın takibi, kaynağı o e-posta olan bir görevle tutulur
//! (Outlook da bayraklı iletiyi Yapılacaklar listesinde gösterir): son tarih
//! görevin `due_at`'i, anımsatıcı ise görevin mutlak zamanlı hatırlatıcısıdır.
//! Böylece anımsatıcı daemon'u ([`crate::reminders`]) takip anımsatıcılarını
//! da çalar; uygulama kapalıyken kaçanlar açılışta bir kez çalar.

use crate::reminders;
use crate::store::{self, col, db};
use crate::tasks::TaskService;
use rustlook_core::ids::{MessageId, ReminderId, TaskId, TaskListId};
use rustlook_core::model::{NewTaskList, ReminderRecord, ReminderState, ReminderTarget, ReminderTrigger, TaskStatus};
use rustlook_core::ports::Clock;
use rustlook_core::{DomainError, DomainResult};
use std::sync::Arc;
use storage_sync::Storage;

/// Bir e-postanın takip durumu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowUp {
    /// Takibi tutan görev.
    pub task_id: TaskId,
    /// Son tarih (UTC ms; `None` = tarihsiz).
    pub due_at: Option<i64>,
    /// Anımsatıcı zamanı (UTC ms).
    pub reminder_at: Option<i64>,
    /// Tamamlandı.
    pub completed: bool,
}

/// Çalan anımsatıcının gösterilecek bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderInfo {
    /// Hatırlatıcı.
    pub reminder_id: ReminderId,
    /// Başlık (görev/etkinlik adı).
    pub title: String,
    /// Son tarih / etkinlik başlangıcı (UTC ms).
    pub due_at: Option<i64>,
    /// Takip edilen e-posta (varsa).
    pub message_id: Option<MessageId>,
    /// Konum (etkinlikte).
    pub location: Option<String>,
}

/// E-posta takip hizmeti.
#[derive(Clone)]
pub struct FollowUpService {
    storage: Arc<Storage>,
    clock: Arc<dyn Clock>,
    tasks: TaskService,
}

impl std::fmt::Debug for FollowUpService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FollowUpService").finish_non_exhaustive()
    }
}

impl FollowUpService {
    /// Yeni hizmet.
    #[must_use]
    pub fn new(storage: Arc<Storage>, clock: Arc<dyn Clock>) -> Self {
        let tasks = TaskService::new(Arc::clone(&storage), Arc::clone(&clock));
        Self { storage, clock, tasks }
    }

    async fn task_of(&self, message: MessageId) -> DomainResult<Option<TaskId>> {
        let id: Option<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE source_message_id = ? ORDER BY (status = 'completed'), updated_at DESC LIMIT 1",
        )
        .bind(message.as_uuid())
        .fetch_optional(self.storage.read().pool())
        .await
        .map_err(db("takip görevi"))?;
        Ok(id.map(TaskId::from_uuid))
    }

    async fn ensure_list(&self, message: MessageId) -> DomainResult<TaskListId> {
        let seed = store::message_seed(&self.storage, message)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "message", id: message.to_string() })?;
        if let Some(list) = store::default_task_list(&self.storage, seed.account_id).await? {
            return Ok(list);
        }
        let id = TaskListId::new();
        self.storage
            .writer()
            .upsert_task_list(NewTaskList { id, account_id: seed.account_id, remote_id: None, name: "Görevler".into(), is_default: true })
            .await?;
        Ok(id)
    }

    /// E-postanın takip durumu (yoksa `None`).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn get(&self, message: MessageId) -> DomainResult<Option<FollowUp>> {
        let Some(task_id) = self.task_of(message).await? else { return Ok(None) };
        let Some(task) = store::load_task(&self.storage, task_id).await? else { return Ok(None) };
        let reminder_at = store::reminders_for(&self.storage, ReminderTarget::Task(task_id))
            .await?
            .into_iter()
            .filter(|r| r.state == ReminderState::Active)
            .filter_map(|r| r.next_fire_at)
            .min();
        Ok(Some(FollowUp { task_id, due_at: task.due_at, reminder_at, completed: task.status == TaskStatus::Completed }))
    }

    /// Takip için bayraklar: son tarih ve isteğe bağlı anımsatıcı (öncekinin
    /// yerine). Anımsatıcı geçmişteyse kurulmaz.
    ///
    /// # Errors
    /// E-posta yoksa veya depolama hatası.
    pub async fn set(&self, message: MessageId, due_at: Option<i64>, reminder_at: Option<i64>) -> DomainResult<FollowUp> {
        let task_id = match self.task_of(message).await? {
            Some(id) => {
                let mut task = store::load_task(&self.storage, id)
                    .await?
                    .ok_or_else(|| DomainError::NotFound { entity: "task", id: id.to_string() })?;
                task.due_at = due_at;
                task.due_tz = due_at.map(|_| "UTC".to_owned());
                task.status = TaskStatus::NotStarted;
                task.completed_at = None;
                self.tasks.save(task, Some(&[])).await?;
                id
            }
            None => {
                let list = self.ensure_list(message).await?;
                let task = self.tasks.create_from_message(message, due_at, Some(list)).await?;
                reminders::set_reminders(&self.storage, ReminderTarget::Task(task.id), &[], self.clock.now_ms()).await?;
                task.id
            }
        };
        let now = self.clock.now_ms();
        let records: Vec<ReminderRecord> = reminder_at
            .filter(|at| *at > now)
            .map(|at| ReminderRecord {
                id: ReminderId::new(),
                target: ReminderTarget::Task(task_id),
                trigger: ReminderTrigger::At(at),
                next_fire_at: Some(at),
                snoozed_until: None,
                state: ReminderState::Active,
            })
            .into_iter()
            .collect();
        self.storage.writer().replace_reminders(ReminderTarget::Task(task_id), records).await?;
        self.get(message)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "task", id: task_id.to_string() })
    }

    /// Takibi tamamlandı olarak işaretler (anımsatıcı susar).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn complete(&self, message: MessageId) -> DomainResult<bool> {
        let Some(task_id) = self.task_of(message).await? else { return Ok(false) };
        let Some(mut task) = store::load_task(&self.storage, task_id).await? else { return Ok(false) };
        if task.status != TaskStatus::Completed {
            task.status = TaskStatus::Completed;
            task.completed_at = Some(self.clock.now_ms());
            task.rrule = None;
            self.tasks.save(task, Some(&[])).await?;
        }
        Ok(true)
    }

    /// Bayrağı kaldırır: takip görevi ve anımsatıcıları silinir.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn clear(&self, message: MessageId) -> DomainResult<bool> {
        let mut removed = false;
        while let Some(task_id) = self.task_of(message).await? {
            if !self.tasks.delete(task_id).await? {
                break;
            }
            removed = true;
        }
        Ok(removed)
    }

    /// Çalan anımsatıcının başlığı ve bağlı öğesi.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn reminder_info(&self, id: ReminderId) -> DomainResult<Option<ReminderInfo>> {
        let Some(reminder) = store::load_reminder(&self.storage, id).await? else { return Ok(None) };
        let info = match reminder.target {
            ReminderTarget::Task(task) => store::load_task(&self.storage, task).await?.map(|t| ReminderInfo {
                reminder_id: id,
                title: t.title,
                due_at: t.due_at,
                message_id: t.source_message_id,
                location: None,
            }),
            ReminderTarget::Event(event) => store::load_event(&self.storage, event).await?.map(|e| ReminderInfo {
                reminder_id: id,
                title: e.summary,
                due_at: Some(e.start_utc),
                message_id: None,
                location: e.location,
            }),
        };
        Ok(info)
    }

    /// Anımsatıcıyı erteler.
    ///
    /// # Errors
    /// Hatırlatıcı yoksa veya depolama hatası.
    pub async fn snooze(&self, id: ReminderId, minutes: i64) -> DomainResult<()> {
        let until = self.clock.now_ms() + minutes.clamp(1, 7 * 24 * 60) * 60_000;
        reminders::snooze(&self.storage, id, until).await
    }

    /// Anımsatıcıyı kapatır.
    ///
    /// # Errors
    /// Hatırlatıcı yoksa veya depolama hatası.
    pub async fn dismiss(&self, id: ReminderId) -> DomainResult<()> {
        reminders::dismiss(&self.storage, id, self.clock.now_ms()).await
    }

    /// Takipteki (tamamlanmamış) e-postalar ve son tarihleri.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn open_items(&self) -> DomainResult<Vec<(MessageId, Option<i64>)>> {
        let rows = sqlx::query(
            "SELECT source_message_id, due_at FROM tasks WHERE source_message_id IS NOT NULL AND status != 'completed' \
             ORDER BY due_at IS NULL, due_at",
        )
        .fetch_all(self.storage.read().pool())
        .await
        .map_err(db("takip listesi"))?;
        rows.iter()
            .map(|row| Ok((MessageId::from_uuid(col(row, "source_message_id")?), col(row, "due_at")?)))
            .collect()
    }
}
