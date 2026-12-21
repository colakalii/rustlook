//! Hatırlatıcı işlemleri.

use crate::db::ops::{Applied, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::ReminderId;
use rustlook_core::model::{ReminderRecord, ReminderState, ReminderTarget, ReminderTrigger};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

/// Öğe başına en fazla hatırlatıcı.
pub(crate) const MAX_REMINDERS_PER_ITEM: usize = 16;

fn target_ids(target: ReminderTarget) -> (Option<uuid::Uuid>, Option<uuid::Uuid>) {
    match target {
        ReminderTarget::Event(id) => (Some(id.as_uuid()), None),
        ReminderTarget::Task(id) => (None, Some(id.as_uuid())),
    }
}

/// Öğenin tüm hatırlatıcılarını verilen kümeyle değiştirir.
pub(in crate::db::ops) async fn replace_reminders(
    conn: &mut SqliteConnection,
    target: ReminderTarget,
    reminders: &[ReminderRecord],
) -> DomainResult<Applied> {
    if reminders.len() > MAX_REMINDERS_PER_ITEM {
        return Err(DomainError::Validation(format!("öğe başına en fazla {MAX_REMINDERS_PER_ITEM} hatırlatıcı")));
    }
    if reminders.iter().any(|r| r.target != target) {
        return Err(DomainError::Validation("hatırlatıcı başka bir öğeye ait".into()));
    }
    let (event, task) = target_ids(target);
    sqlx::query("DELETE FROM reminders WHERE event_id IS ? AND task_id IS ?")
        .bind(event)
        .bind(task)
        .execute(&mut *conn)
        .await
        .map_err(db_err("hatırlatıcı silme"))?;
    for reminder in reminders {
        let (offset, absolute) = match reminder.trigger {
            ReminderTrigger::BeforeStart { minutes } => (Some(minutes), None),
            ReminderTrigger::At(at) => (None, Some(at)),
        };
        sqlx::query(
            "INSERT INTO reminders (id, event_id, task_id, offset_minutes, absolute_at, next_fire_at, snoozed_until, state) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(reminder.id.as_uuid())
        .bind(event)
        .bind(task)
        .bind(offset)
        .bind(absolute)
        .bind(reminder.next_fire_at)
        .bind(reminder.snoozed_until)
        .bind(reminder.state.as_str())
        .execute(&mut *conn)
        .await
        .map_err(db_err("hatırlatıcı"))?;
    }
    Ok(Applied::new(
        WriteOutcome::Count(u64::try_from(reminders.len()).unwrap_or(0)),
        vec![SystemEvent::RemindersChanged],
    ))
}

/// Hatırlatıcının zamanlama durumunu günceller (daemon ve kullanıcı eylemleri).
pub(in crate::db::ops) async fn update_reminder(
    conn: &mut SqliteConnection,
    id: ReminderId,
    next_fire_at: Option<i64>,
    snoozed_until: Option<i64>,
    state: ReminderState,
) -> DomainResult<Applied> {
    let result = sqlx::query("UPDATE reminders SET next_fire_at = ?, snoozed_until = ?, state = ? WHERE id = ?")
        .bind(next_fire_at)
        .bind(snoozed_until)
        .bind(state.as_str())
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("hatırlatıcı güncelleme"))?;
    let events = if result.rows_affected() > 0 { vec![SystemEvent::RemindersChanged] } else { Vec::new() };
    Ok(Applied::new(WriteOutcome::Count(result.rows_affected()), events))
}
