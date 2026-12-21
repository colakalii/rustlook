//! Görevler: kaydetme, e-postadan tek tıkla görev, tekrarlayan görev
//! tamamlama ve `VTODO` içe/dışa aktarım.

use crate::calendar::recurrence::next_start_after;
use crate::ical::{self, IcalTime, ParseOptions};
use crate::reminders;
use crate::store;
use chrono_tz::Tz;
use rustlook_core::ids::{CalendarId, EventId, MessageId, TaskId, TaskListId};
use rustlook_core::model::{
    EventRecord, EventStatus, EventVisibility, MyResponse, ReminderTarget, ShowAs, TaskPriority, TaskRecord, TaskStatus,
};
use rustlook_core::ports::Clock;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::Arc;
use storage_sync::Storage;

/// Tekrarlayan görevde sıradaki oluşumun aranacağı en uzak süre (10 yıl).
const RECURRENCE_HORIZON_MS: i64 = 3_653 * 86_400_000;
/// E-postadan görev oluştururken gövdeye alınacak en fazla metin.
const MAX_SEED_BODY: usize = 64 * 1024;

/// Görev tamamlama sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Completion {
    /// Tamamlanmış olarak kaydedilen görev (tekrarlıda arşiv kopyası).
    pub completed: TaskId,
    /// Tekrarlıda sıradaki son tarihe taşınan asıl görev.
    pub next: Option<TaskId>,
}

/// `VTODO` içe aktarma raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TodoImport {
    /// Kaydedilen görevler.
    pub task_ids: Vec<TaskId>,
    /// Uyarılar.
    pub warnings: Vec<String>,
}

/// Görev hizmeti.
#[derive(Clone)]
pub struct TaskService {
    storage: Arc<Storage>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for TaskService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskService").finish_non_exhaustive()
    }
}

impl TaskService {
    /// Yeni hizmet.
    #[must_use]
    pub fn new(storage: Arc<Storage>, clock: Arc<dyn Clock>) -> Self {
        Self { storage, clock }
    }

    /// Görevi kaydeder ve hatırlatıcılarını yeniden hesaplar. `reminders_before`
    /// verilirse hatırlatıcılar son tarihten bu kadar dakika önceye kurulur.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn save(&self, task: TaskRecord, reminders_before: Option<&[i64]>) -> DomainResult<i64> {
        let id = task.id;
        let revision = self.storage.writer().save_task(task).await?;
        let now = self.clock.now_ms();
        match reminders_before {
            Some(minutes) => reminders::set_reminders(&self.storage, ReminderTarget::Task(id), minutes, now).await?,
            None => {
                reminders::reschedule(&self.storage, ReminderTarget::Task(id), now).await?;
            }
        }
        Ok(revision)
    }

    /// Görevi siler (hatırlatıcıları ve alt görev bağları veritabanında temizlenir).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete(&self, id: TaskId) -> DomainResult<bool> {
        self.storage.writer().delete_task(id).await
    }

    /// E-postadan tek tıkla görev: başlık = konu, gövde = gönderen + metin
    /// gövdenin başı, kaynak e-postaya bağlı. Liste verilmezse hesabın
    /// varsayılan listesi kullanılır.
    ///
    /// # Errors
    /// E-posta veya görev listesi yoksa, depolama hatası.
    pub async fn create_from_message(&self, message: MessageId, due_at: Option<i64>, list: Option<TaskListId>) -> DomainResult<TaskRecord> {
        let seed = store::message_seed(&self.storage, message)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "message", id: message.to_string() })?;
        let list = match list {
            Some(list) => list,
            None => store::default_task_list(&self.storage, seed.account_id)
                .await?
                .ok_or_else(|| DomainError::Validation("hesapta görev listesi yok".into()))?,
        };
        let mut body = String::new();
        if let Some(from) = seed.from_address.as_deref() {
            body.push_str("Gönderen: ");
            body.push_str(from);
            body.push_str("\n\n");
        }
        if let Some(hash) = seed.body_text.as_ref() {
            let (text, truncated) = store::read_blob_text(&self.storage, hash, MAX_SEED_BODY).await?;
            body.push_str(text.trim());
            if truncated {
                body.push_str("\n…");
            }
        }
        let title = seed.subject.trim();
        let task = TaskRecord {
            id: TaskId::new(),
            task_list_id: list,
            parent_task_id: None,
            remote_id: None,
            title: if title.is_empty() { "(konu yok)".to_owned() } else { title.to_owned() },
            body: (!body.is_empty()).then_some(body),
            status: TaskStatus::NotStarted,
            priority: TaskPriority::Normal,
            start_at: None,
            due_at,
            due_tz: due_at.map(|_| "UTC".to_owned()),
            completed_at: None,
            rrule: None,
            source_message_id: Some(message),
            sort_order: self.clock.now_ms(),
            categories: Vec::new(),
        };
        self.save(task.clone(), None).await?;
        Ok(task)
    }

    /// Görevi tamamlar. Tekrarlayan görevde (Outlook davranışı) tamamlanmış
    /// bir kopya arşivlenir ve asıl görev sıradaki son tarihe taşınır;
    /// `COUNT` bir azaltılır, kural biterse asıl görev tamamlanır.
    ///
    /// # Errors
    /// Görev yoksa veya depolama hatası.
    pub async fn complete(&self, id: TaskId) -> DomainResult<Completion> {
        let mut task = store::load_task(&self.storage, id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "task", id: id.to_string() })?;
        let now = self.clock.now_ms();
        if task.status == TaskStatus::Completed {
            return Ok(Completion { completed: id, next: None });
        }
        let next = match (task.rrule.as_deref(), task.due_at.or(task.start_at)) {
            (Some(rule), Some(anchor)) => next_due(&task, rule, anchor)?,
            _ => None,
        };
        let Some((next_anchor, next_rule)) = next else {
            task.status = TaskStatus::Completed;
            task.completed_at = Some(now);
            self.save(task, None).await?;
            return Ok(Completion { completed: id, next: None });
        };
        let archived = TaskRecord {
            id: TaskId::new(),
            status: TaskStatus::Completed,
            completed_at: Some(now),
            rrule: None,
            remote_id: None,
            ..task.clone()
        };
        let archived_id = archived.id;
        self.save(archived, None).await?;
        let anchor = task.due_at.or(task.start_at).unwrap_or(next_anchor);
        let shift = next_anchor - anchor;
        task.due_at = task.due_at.map(|d| d + shift);
        task.start_at = task.start_at.map(|s| s + shift);
        task.rrule = next_rule;
        task.status = TaskStatus::NotStarted;
        task.completed_at = None;
        self.save(task, None).await?;
        Ok(Completion { completed: archived_id, next: Some(id) })
    }

    /// Listedeki görevleri `.ics` (`VTODO`) olarak yazar.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn export_ics(&self, list: TaskListId) -> DomainResult<String> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM tasks WHERE task_list_id = ? ORDER BY sort_order, id")
            .bind(list.as_uuid())
            .fetch_all(self.storage.read().pool())
            .await
            .map_err(store::db("dışa aktarılacak görevler"))?;
        let mut tasks = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(task) = store::load_task(&self.storage, TaskId::from_uuid(id)).await? {
                tasks.push(task);
            }
        }
        Ok(ical::write::write_todos(&tasks, self.clock.now_ms()))
    }

    /// `.ics` içindeki `VTODO`'ları listeye aktarır. UID bu listedeki bir
    /// görevin kimliğiyse (kendi dışa aktarımımız) o görev güncellenir.
    /// Üst görev bağları (`RELATED-TO`) ikinci geçişte kurulur.
    ///
    /// # Errors
    /// Ayrıştırma veya depolama hatası.
    pub async fn import_ics(&self, list: TaskListId, text: &str, options: ParseOptions) -> DomainResult<TodoImport> {
        let parsed = ical::parse_calendar(text, options)?;
        let mut report = TodoImport { warnings: parsed.warnings, ..TodoImport::default() };
        let mut by_uid: HashMap<String, TaskId> = HashMap::new();
        let mut pending_parents: Vec<(TaskRecord, String)> = Vec::new();
        for todo in &parsed.todos {
            let existing = match uuid::Uuid::parse_str(&todo.uid) {
                Ok(uuid) => store::load_task(&self.storage, TaskId::from_uuid(uuid)).await?.filter(|t| t.task_list_id == list),
                Err(_) => None,
            };
            let utc = |t: &IcalTime| t.to_utc_ms(Tz::UTC);
            let status = if todo.completed.is_some() { TaskStatus::Completed } else { todo.status };
            let completed_at = match status {
                TaskStatus::Completed => todo.completed.or(Some(self.clock.now_ms())),
                _ => None,
            };
            let task = TaskRecord {
                id: existing.as_ref().map_or_else(TaskId::new, |t| t.id),
                task_list_id: list,
                parent_task_id: None,
                remote_id: existing.as_ref().and_then(|t| t.remote_id.clone()),
                title: if todo.summary.trim().is_empty() { "(başlıksız)".to_owned() } else { todo.summary.clone() },
                body: todo.description.clone(),
                status,
                priority: todo.priority,
                start_at: todo.start.as_ref().map(utc),
                due_at: todo.due.as_ref().map(utc),
                due_tz: todo.due.as_ref().map(|t| t.tz_name(Tz::UTC)),
                completed_at,
                rrule: todo.rrule.clone(),
                source_message_id: existing.as_ref().and_then(|t| t.source_message_id),
                sort_order: existing.as_ref().map_or_else(|| i64::try_from(report.task_ids.len()).unwrap_or(i64::MAX), |t| t.sort_order),
                categories: existing.as_ref().map(|t| t.categories.clone()).unwrap_or_default(),
            };
            self.save(task.clone(), None).await?;
            by_uid.insert(todo.uid.clone(), task.id);
            report.task_ids.push(task.id);
            if let Some(parent) = todo.parent_uid.clone() {
                pending_parents.push((task, parent));
            }
        }
        for (mut task, parent_uid) in pending_parents {
            let parent = match by_uid.get(&parent_uid) {
                Some(id) => Some(*id),
                None => match uuid::Uuid::parse_str(&parent_uid) {
                    Ok(uuid) => store::load_task(&self.storage, TaskId::from_uuid(uuid))
                        .await?
                        .filter(|t| t.task_list_id == list)
                        .map(|t| t.id),
                    Err(_) => None,
                },
            };
            let Some(parent) = parent.filter(|p| *p != task.id) else {
                report.warnings.push(format!("{}: üst görev bulunamadı", task.title));
                continue;
            };
            task.parent_task_id = Some(parent);
            if let Err(e) = self.save(task.clone(), None).await {
                report.warnings.push(format!("{}: üst görev bağlanamadı ({e})", task.title));
            }
        }
        Ok(report)
    }
}

/// Tekrarlayan görevin sıradaki tarih çapası ve güncellenmiş kural.
fn next_due(task: &TaskRecord, rule: &str, anchor: i64) -> DomainResult<Option<(i64, Option<String>)>> {
    // Sıradaki oluşum özgün kuralla bulunur; çapa ona taşındığı için
    // saklanan kuralda kalan sayı bir azalır.
    let (remaining, exhausted) = decrement_count(rule);
    if exhausted {
        return Ok(None);
    }
    let pseudo = pseudo_event(task, rule, anchor);
    let next = match next_start_after(&pseudo, anchor, RECURRENCE_HORIZON_MS) {
        Ok(next) => next,
        Err(e) => {
            tracing::warn!(task = %task.id, error = %e, "görev tekrar kuralı açılamadı; görev tamamlanıyor");
            None
        }
    };
    Ok(next.map(|n| (n, Some(remaining))))
}

/// `COUNT=n` → `COUNT=n-1`; `n <= 1` ise kural tükenmiştir.
fn decrement_count(rule: &str) -> (String, bool) {
    let mut exhausted = false;
    let parts: Vec<String> = rule
        .split(';')
        .map(|part| match part.split_once('=') {
            Some((key, value)) if key.trim().eq_ignore_ascii_case("COUNT") => {
                let count = value.trim().parse::<u32>().unwrap_or(1);
                if count <= 1 {
                    exhausted = true;
                }
                format!("COUNT={}", count.saturating_sub(1).max(1))
            }
            _ => part.to_owned(),
        })
        .collect();
    (parts.join(";"), exhausted)
}

fn pseudo_event(task: &TaskRecord, rule: &str, anchor: i64) -> EventRecord {
    let tz = task.due_tz.clone().unwrap_or_else(|| "UTC".to_owned());
    EventRecord {
        id: EventId::new(),
        calendar_id: CalendarId::new(),
        series_master_id: None,
        remote_id: None,
        ical_uid: task.id.to_string(),
        recurrence_id: None,
        summary: task.title.clone(),
        description: None,
        location: None,
        start_utc: anchor,
        end_utc: anchor,
        start_tz: tz.clone(),
        end_tz: tz,
        is_all_day: false,
        rrule: Some(rule.to_owned()),
        rdates: Vec::new(),
        exdates: Vec::new(),
        status: EventStatus::Confirmed,
        show_as: ShowAs::Free,
        visibility: EventVisibility::Public,
        organizer: None,
        my_response: MyResponse::None,
        sequence: 0,
        online_meeting_url: None,
        source_message_id: None,
        ics_blob: None,
        etag: None,
        attendees: Vec::new(),
        categories: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_is_decremented() {
        assert_eq!(decrement_count("FREQ=WEEKLY;COUNT=3"), ("FREQ=WEEKLY;COUNT=2".to_owned(), false));
        assert!(decrement_count("FREQ=DAILY;COUNT=1").1);
        assert_eq!(decrement_count("FREQ=DAILY"), ("FREQ=DAILY".to_owned(), false));
    }
}
