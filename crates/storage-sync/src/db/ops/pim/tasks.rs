//! Görev listesi ve görev işlemleri.

use super::{dirty, link_categories, required};
use crate::db::ops::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::{AccountId, TaskId, TaskListId};
use rustlook_core::model::{NewTaskList, TaskRecord, TaskStatus};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

async fn list_account(conn: &mut SqliteConnection, id: TaskListId) -> DomainResult<AccountId> {
    let account: Option<uuid::Uuid> = sqlx::query_scalar("SELECT account_id FROM task_lists WHERE id = ?")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("görev listesi hesabı"))?;
    account
        .map(AccountId::from_uuid)
        .ok_or_else(|| DomainError::NotFound { entity: "task_list", id: id.to_string() })
}

pub(in crate::db::ops) async fn upsert_task_list(
    conn: &mut SqliteConnection,
    list: &NewTaskList,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let name = required(&list.name, "görev listesi adı")?;
    let result = sqlx::query(
        "INSERT INTO task_lists (id, account_id, remote_id, name, is_default, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6) \
         ON CONFLICT (id) DO UPDATE SET remote_id = excluded.remote_id, name = excluded.name, \
             is_default = excluded.is_default, revision = task_lists.revision + 1, updated_at = excluded.updated_at \
         WHERE task_lists.account_id = excluded.account_id",
    )
    .bind(list.id.as_uuid())
    .bind(list.account_id.as_uuid())
    .bind(list.remote_id.as_deref())
    .bind(name)
    .bind(list.is_default)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("görev listesi kaydetme"))?;
    if result.rows_affected() == 0 {
        return Err(DomainError::Validation("görev listesi başka bir hesaba ait".into()));
    }
    Ok(Applied::new(WriteOutcome::Done, vec![SystemEvent::TasksChanged { task_list_id: list.id }]))
}

pub(in crate::db::ops) async fn save_task(conn: &mut SqliteConnection, task: &TaskRecord, ctx: &OpContext) -> DomainResult<Applied> {
    let title = required(&task.title, "görev başlığı")?;
    if (task.status == TaskStatus::Completed) != task.completed_at.is_some() {
        return Err(DomainError::Validation("tamamlanma zamanı yalnız tamamlanmış görevde dolu olmalı".into()));
    }
    let account = list_account(conn, task.task_list_id).await?;
    let id = task.id.as_uuid();
    if let Some(parent) = task.parent_task_id {
        // Üst görev aynı listede olmalı ve atalarından biri bu görev olmamalı.
        let cycle = sqlx::query(
            "WITH RECURSIVE ancestors(id, depth) AS ( \
                 SELECT ?1, 0 UNION ALL SELECT t.parent_task_id, a.depth + 1 FROM tasks t JOIN ancestors a ON t.id = a.id \
                 WHERE t.parent_task_id IS NOT NULL AND a.depth < 64) \
             SELECT 1 FROM ancestors WHERE id = ?2 LIMIT 1",
        )
        .bind(parent.as_uuid())
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("görev döngü denetimi"))?;
        if cycle.is_some() {
            return Err(DomainError::Validation("alt görev ağacında döngü oluşur".into()));
        }
        let parent_list: Option<uuid::Uuid> = sqlx::query_scalar("SELECT task_list_id FROM tasks WHERE id = ?")
            .bind(parent.as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err("üst görev"))?;
        if parent_list != Some(task.task_list_id.as_uuid()) {
            return Err(DomainError::Validation("üst görev aynı listede olmalı".into()));
        }
    }
    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO tasks (id, task_list_id, parent_task_id, remote_id, title, body, status, priority, start_at, \
             due_at, due_tz, completed_at, rrule, source_message_id, sort_order, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16) \
         ON CONFLICT (id) DO UPDATE SET task_list_id = excluded.task_list_id, \
             parent_task_id = excluded.parent_task_id, remote_id = excluded.remote_id, title = excluded.title, \
             body = excluded.body, status = excluded.status, priority = excluded.priority, \
             start_at = excluded.start_at, due_at = excluded.due_at, due_tz = excluded.due_tz, \
             completed_at = excluded.completed_at, rrule = excluded.rrule, \
             source_message_id = COALESCE(excluded.source_message_id, tasks.source_message_id), \
             sort_order = excluded.sort_order, revision = tasks.revision + 1, updated_at = excluded.updated_at \
         RETURNING revision",
    )
    .bind(id)
    .bind(task.task_list_id.as_uuid())
    .bind(task.parent_task_id.map(|p| p.as_uuid()))
    .bind(task.remote_id.as_deref())
    .bind(title)
    .bind(task.body.as_deref())
    .bind(task.status.as_str())
    .bind(task.priority.as_str())
    .bind(task.start_at)
    .bind(task.due_at)
    .bind(task.due_tz.as_deref())
    .bind(task.completed_at)
    .bind(task.rrule.as_deref())
    .bind(task.source_message_id.map(|m| m.as_uuid()))
    .bind(task.sort_order)
    .bind(ctx.now)
    .fetch_one(&mut *conn)
    .await
    .map_err(db_err("görev kaydetme"))?;
    sqlx::query("DELETE FROM task_categories WHERE task_id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(db_err("görev kategorileri"))?;
    link_categories(
        conn,
        "INSERT INTO task_categories (task_id, category_id) SELECT ?1, id FROM categories \
         WHERE id = ?2 AND account_id = ?3 ON CONFLICT DO NOTHING",
        id,
        account,
        &task.categories,
    )
    .await?;
    Ok(Applied::new(
        WriteOutcome::Count(u64::try_from(revision).unwrap_or(0)),
        vec![SystemEvent::TasksChanged { task_list_id: task.task_list_id }, dirty(Some(account))],
    ))
}

pub(in crate::db::ops) async fn delete_task(conn: &mut SqliteConnection, id: TaskId) -> DomainResult<Applied> {
    let list: Option<uuid::Uuid> = sqlx::query_scalar("DELETE FROM tasks WHERE id = ? RETURNING task_list_id")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("görev silme"))?;
    let Some(list) = list.map(TaskListId::from_uuid) else {
        return Ok(Applied::new(WriteOutcome::Count(0), Vec::new()));
    };
    let account = list_account(conn, list).await?;
    Ok(Applied::new(WriteOutcome::Count(1), vec![SystemEvent::TasksChanged { task_list_id: list }, dirty(Some(account))]))
}
