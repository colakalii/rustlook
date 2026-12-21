//! Çevrimdışı komut kuyruğu işlemleri: ekleme/birleştirme, kiralama, sonuç işleme, geri alma.

use super::mail::{self, MessageState};
use super::{Applied, OpContext, WriteOutcome, thread};
use crate::db::codec::{get, get_enum};
use crate::error::{db_err, json_err};
use crate::queue::{MoveRollback, SetFlagsRollback, backoff_delay_ms, random_jitter};
use rustlook_core::ids::{AccountId, CommandId, MessageId};
use rustlook_core::model::{CommandResult, CommandState, LeasedCommand, NewCommand, OpKind, TargetKind};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;
use sqlx::sqlite::SqliteRow;

/// Birleştirme anahtarıyla bekleyen komut.
pub(super) struct PendingCommand {
    pub(super) id: CommandId,
    pub(super) payload: serde_json::Value,
    pub(super) rollback: Option<serde_json::Value>,
}

fn parse_json(text: &str, context: &'static str) -> DomainResult<serde_json::Value> {
    serde_json::from_str(text).map_err(json_err(context))
}

fn to_json(value: &serde_json::Value, context: &'static str) -> DomainResult<String> {
    serde_json::to_string(value).map_err(json_err(context))
}

/// Yeni komut satırı ekler.
pub(super) async fn insert_command(conn: &mut SqliteConnection, command: &NewCommand, ctx: &OpContext) -> DomainResult<CommandId> {
    let id = CommandId::new();
    let idempotency_key = command.idempotency_key.clone().unwrap_or_else(|| id.to_string());
    let rollback = command.rollback.as_ref().map(|r| to_json(r, "geri alma verisi")).transpose()?;
    sqlx::query(
        "INSERT INTO sync_queue (id, account_id, op_kind, target_kind, target_id, payload_json, rollback_json, \
         idempotency_key, coalesce_key, depends_on, base_revision, next_attempt_at, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?12)",
    )
    .bind(id.as_uuid())
    .bind(command.account_id.as_uuid())
    .bind(command.op_kind.as_str())
    .bind(command.target_kind.as_str())
    .bind(command.target_id)
    .bind(to_json(&command.payload, "komut yükü")?)
    .bind(rollback)
    .bind(idempotency_key)
    .bind(command.coalesce_key.as_deref())
    .bind(command.depends_on.map(|d| d.as_uuid()))
    .bind(command.base_revision)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("komut ekleme"))?;
    Ok(id)
}

/// Aynı birleştirme anahtarlı bekleyen komutu bulur.
pub(super) async fn find_pending(conn: &mut SqliteConnection, coalesce_key: &str) -> DomainResult<Option<PendingCommand>> {
    let row = sqlx::query(
        "SELECT id, payload_json, rollback_json FROM sync_queue WHERE coalesce_key = ? AND state = 'pending'",
    )
    .bind(coalesce_key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err("bekleyen komut arama"))?;
    let Some(row) = row else { return Ok(None) };
    let id: uuid::Uuid = get(&row, "id")?;
    let payload: String = get(&row, "payload_json")?;
    let rollback: Option<String> = get(&row, "rollback_json")?;
    Ok(Some(PendingCommand {
        id: CommandId::from_uuid(id),
        payload: parse_json(&payload, "komut yükü")?,
        rollback: rollback.map(|r| parse_json(&r, "geri alma verisi")).transpose()?,
    }))
}

/// Bekleyen komutun yükünü günceller.
pub(super) async fn update_payload(
    conn: &mut SqliteConnection,
    id: CommandId,
    payload: &serde_json::Value,
    ctx: &OpContext,
) -> DomainResult<()> {
    sqlx::query("UPDATE sync_queue SET payload_json = ?, updated_at = ? WHERE id = ? AND state = 'pending'")
        .bind(to_json(payload, "komut yükü")?)
        .bind(ctx.now)
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("komut birleştirme"))?;
    Ok(())
}

/// Bekleyen komutu iptal eder (ör. ardışık işlemler birbirini sıfırladı).
pub(super) async fn cancel(conn: &mut SqliteConnection, id: CommandId, ctx: &OpContext) -> DomainResult<()> {
    sqlx::query(
        "UPDATE sync_queue SET state = 'cancelled', completed_at = ?1, updated_at = ?1 WHERE id = ?2 AND state = 'pending'",
    )
    .bind(ctx.now)
    .bind(id.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("komut iptali"))?;
    Ok(())
}

pub(super) async fn enqueue(conn: &mut SqliteConnection, command: NewCommand, ctx: &OpContext) -> DomainResult<Applied> {
    let id = match command.coalesce_key.as_deref() {
        Some(key) => match find_pending(conn, key).await? {
            Some(pending) => {
                update_payload(conn, pending.id, &command.payload, ctx).await?;
                pending.id
            }
            None => insert_command(conn, &command, ctx).await?,
        },
        None => insert_command(conn, &command, ctx).await?,
    };
    Ok(Applied::new(
        WriteOutcome::Command(id),
        vec![SystemEvent::OutboxChanged {
            account_id: command.account_id,
        }],
    ))
}

fn leased_from_row(row: &SqliteRow, lease_expires_at: i64) -> DomainResult<LeasedCommand> {
    let id: uuid::Uuid = get(row, "id")?;
    let account: uuid::Uuid = get(row, "account_id")?;
    let payload: String = get(row, "payload_json")?;
    let attempts: i64 = get(row, "attempt_count")?;
    Ok(LeasedCommand {
        id: CommandId::from_uuid(id),
        account_id: AccountId::from_uuid(account),
        op_kind: get_enum(row, "op_kind")?,
        target_kind: get_enum(row, "target_kind")?,
        target_id: get(row, "target_id")?,
        payload: parse_json(&payload, "komut yükü")?,
        idempotency_key: get(row, "idempotency_key")?,
        attempt: u32::try_from(attempts + 1).unwrap_or(u32::MAX),
        lease_expires_at,
    })
}

/// Hazır komutları kiralar.
///
/// Hazır olmak için: süresi gelmiş, bağımlı olduğu komut başarıyla bitmiş ve
/// **aynı hedefe ait daha eski, bitmemiş komut yok** (hedef başına FIFO; örn.
/// geri çekilmedeki bir bayrak komutu, ardından gelen taşımayla yer değiştirmez).
pub(super) async fn lease(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    owner: &str,
    limit: u32,
    op_kinds: &[OpKind],
    ctx: &OpContext,
) -> DomainResult<Applied> {
    if owner.is_empty() || limit == 0 {
        return Err(DomainError::Validation("kiralayan adı boş, limit sıfır olamaz".into()));
    }
    let kinds: Vec<&str> = op_kinds.iter().map(|k| k.as_str()).collect();
    let kinds_json = serde_json::to_string(&kinds).map_err(json_err("işlem türleri"))?;
    let rows = sqlx::query(
        "SELECT q.id, q.account_id, q.op_kind, q.target_kind, q.target_id, q.payload_json, \
                q.idempotency_key, q.attempt_count \
         FROM sync_queue q \
         WHERE q.account_id = ?1 AND q.state IN ('pending', 'failed') AND q.next_attempt_at <= ?2 \
           AND (?4 = '[]' OR q.op_kind IN (SELECT value FROM json_each(?4))) \
           AND (q.depends_on IS NULL OR EXISTS ( \
                SELECT 1 FROM sync_queue d WHERE d.id = q.depends_on AND d.state = 'succeeded')) \
           AND NOT EXISTS ( \
                SELECT 1 FROM sync_queue e WHERE e.target_kind = q.target_kind AND e.target_id = q.target_id \
                AND e.id < q.id AND e.state IN ('pending', 'in_flight', 'failed')) \
         ORDER BY q.next_attempt_at, q.id LIMIT ?3",
    )
    .bind(account_id.as_uuid())
    .bind(ctx.now)
    .bind(i64::from(limit))
    .bind(kinds_json)
    .fetch_all(&mut *conn)
    .await
    .map_err(db_err("komut kiralama"))?;

    let lease_expires_at = ctx.now.saturating_add(ctx.lease_ms);
    let mut leased = Vec::with_capacity(rows.len());
    for row in &rows {
        let command = leased_from_row(row, lease_expires_at)?;
        sqlx::query(
            "UPDATE sync_queue SET state = 'in_flight', lease_owner = ?1, lease_expires_at = ?2, \
             attempt_count = attempt_count + 1, updated_at = ?3 WHERE id = ?4",
        )
        .bind(owner)
        .bind(lease_expires_at)
        .bind(ctx.now)
        .bind(command.id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("komut kiralama"))?;
        leased.push(command);
    }
    Ok(Applied::new(WriteOutcome::Leased(leased), Vec::new()))
}

/// Kiralanmış komutun sonucunu uygular.
pub(super) async fn complete(
    conn: &mut SqliteConnection,
    command_id: CommandId,
    owner: &str,
    result: CommandResult,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let row = sqlx::query(
        "SELECT account_id, op_kind, target_kind, target_id, state, lease_owner, payload_json, rollback_json, \
                attempt_count, max_attempts FROM sync_queue WHERE id = ?",
    )
    .bind(command_id.as_uuid())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err("komut okuma"))?
    .ok_or_else(|| DomainError::NotFound {
        entity: "command",
        id: command_id.to_string(),
    })?;
    let state: CommandState = get_enum(&row, "state")?;
    let lease_owner: Option<String> = get(&row, "lease_owner")?;
    if state != CommandState::InFlight || lease_owner.as_deref() != Some(owner) {
        return Err(DomainError::Conflict(format!(
            "komut {command_id} bu işçiye kiralı değil (durum: {state})"
        )));
    }
    let account_id = AccountId::from_uuid(get(&row, "account_id")?);
    let op_kind: OpKind = get_enum(&row, "op_kind")?;
    let target_kind: TargetKind = get_enum(&row, "target_kind")?;
    let target_id: uuid::Uuid = get(&row, "target_id")?;
    let rollback: Option<String> = get(&row, "rollback_json")?;
    let attempts: i64 = get(&row, "attempt_count")?;
    let max_attempts: i64 = get(&row, "max_attempts")?;

    let mut events = Vec::new();
    let (new_state, error, rolled_back) = match result {
        CommandResult::Succeeded {
            new_remote_uid,
            new_remote_id,
        } => {
            if target_kind == TargetKind::Message && (new_remote_uid.is_some() || new_remote_id.is_some()) {
                sqlx::query(
                    "UPDATE messages SET remote_uid = COALESCE(?1, remote_uid), \
                     remote_id = COALESCE(?2, remote_id), updated_at = ?3 WHERE id = ?4",
                )
                .bind(new_remote_uid)
                .bind(new_remote_id)
                .bind(ctx.now)
                .bind(target_id)
                .execute(&mut *conn)
                .await
                .map_err(db_err("sunucu kimliği güncelleme"))?;
            }
            if op_kind == OpKind::Send && target_kind == TargetKind::Message {
                let payload: String = get(&row, "payload_json")?;
                let message_id = MessageId::from_uuid(target_id);
                super::sent::file_sent(conn, account_id, message_id, &payload, ctx, &mut events).await?;
            }
            (CommandState::Succeeded, None, false)
        }
        CommandResult::TransientFailure { error } if attempts < max_attempts => {
            let attempt = u32::try_from(attempts).unwrap_or(u32::MAX);
            let next = ctx.now.saturating_add(backoff_delay_ms(attempt, random_jitter()));
            sqlx::query(
                "UPDATE sync_queue SET state = 'failed', lease_owner = NULL, lease_expires_at = NULL, \
                 next_attempt_at = ?1, last_error = ?2, updated_at = ?3 WHERE id = ?4",
            )
            .bind(next)
            .bind(&error)
            .bind(ctx.now)
            .bind(command_id.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err("komut yeniden planlama"))?;
            events.push(SystemEvent::CommandUpdated {
                command_id,
                account_id,
                state: CommandState::Failed,
                rolled_back: false,
            });
            return Ok(Applied::new(WriteOutcome::CommandState(CommandState::Failed), events));
        }
        CommandResult::TransientFailure { error } | CommandResult::PermanentFailure { error } => {
            let applied = apply_rollback(conn, op_kind, target_id, rollback.as_deref(), ctx, &mut events).await?;
            (CommandState::Dead, Some(error), applied)
        }
        CommandResult::Conflict { error } => {
            let applied = apply_rollback(conn, op_kind, target_id, rollback.as_deref(), ctx, &mut events).await?;
            (CommandState::Conflict, Some(error), applied)
        }
    };

    sqlx::query(
        "UPDATE sync_queue SET state = ?1, lease_owner = NULL, lease_expires_at = NULL, last_error = ?2, \
         completed_at = ?3, updated_at = ?3 WHERE id = ?4",
    )
    .bind(new_state.as_str())
    .bind(error)
    .bind(ctx.now)
    .bind(command_id.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("komut tamamlama"))?;

    if new_state != CommandState::Succeeded {
        // Başarısız komuta (dolaylı da olsa) bağımlı olanlar artık çalıştırılamaz.
        sqlx::query(
            "WITH RECURSIVE dependents(id) AS ( \
                 SELECT id FROM sync_queue WHERE depends_on = ?1 \
                 UNION SELECT q.id FROM sync_queue q JOIN dependents d ON q.depends_on = d.id) \
             UPDATE sync_queue SET state = 'cancelled', completed_at = ?2, updated_at = ?2 \
             WHERE id IN (SELECT id FROM dependents) AND state IN ('pending', 'failed')",
        )
        .bind(command_id.as_uuid())
        .bind(ctx.now)
        .execute(&mut *conn)
        .await
        .map_err(db_err("bağımlı komut iptali"))?;
    }

    events.push(SystemEvent::CommandUpdated {
        command_id,
        account_id,
        state: new_state,
        rolled_back,
    });
    events.push(SystemEvent::OutboxChanged { account_id });
    Ok(Applied::new(WriteOutcome::CommandState(new_state), events))
}

/// Kalıcı hatada yerel değişikliği geri alır. Uygulandıysa `true`.
async fn apply_rollback(
    conn: &mut SqliteConnection,
    op_kind: OpKind,
    target_id: uuid::Uuid,
    rollback: Option<&str>,
    ctx: &OpContext,
    events: &mut Vec<SystemEvent>,
) -> DomainResult<bool> {
    let Some(rollback) = rollback else { return Ok(false) };
    let message_id = MessageId::from_uuid(target_id);
    let Some(state) = mail::load_state(conn, message_id).await? else {
        // Hedef artık yok: geri alınacak bir şey kalmadı.
        return Ok(false);
    };
    match op_kind {
        OpKind::SetFlags => {
            let data: SetFlagsRollback = serde_json::from_str(rollback).map_err(json_err("bayrak geri alma"))?;
            mail::write_flags(conn, message_id, data.previous, ctx).await?;
            refresh(conn, &state, events).await?;
            events.push(SystemEvent::FolderChanged {
                folder_id: state.folder_id,
                inserted: Vec::new(),
                updated: vec![message_id],
                removed: Vec::new(),
            });
            Ok(true)
        }
        OpKind::Move => {
            let data: MoveRollback = serde_json::from_str(rollback).map_err(json_err("taşıma geri alma"))?;
            mail::write_location(conn, message_id, data.folder_id, data.remote_uid, ctx).await?;
            refresh(conn, &state, events).await?;
            events.push(SystemEvent::FolderChanged {
                folder_id: state.folder_id,
                inserted: Vec::new(),
                updated: Vec::new(),
                removed: vec![message_id],
            });
            events.push(SystemEvent::FolderChanged {
                folder_id: data.folder_id,
                inserted: vec![message_id],
                updated: Vec::new(),
                removed: Vec::new(),
            });
            Ok(true)
        }
        // Diğer işlemlerin geri alma kuralları ilgili fazlarda eklenecek.
        _ => Ok(false),
    }
}

async fn refresh(conn: &mut SqliteConnection, state: &MessageState, events: &mut Vec<SystemEvent>) -> DomainResult<()> {
    if thread::recompute(conn, state.thread_id).await? {
        events.push(SystemEvent::ThreadChanged {
            thread_id: state.thread_id,
        });
    }
    Ok(())
}

/// Süresi dolmuş kiraları (işçi çöktü/takıldı) `pending`'e döndürür.
pub(super) async fn release_expired(conn: &mut SqliteConnection, ctx: &OpContext) -> DomainResult<Applied> {
    let result = sqlx::query(
        "UPDATE sync_queue SET state = 'pending', lease_owner = NULL, lease_expires_at = NULL, updated_at = ?1 \
         WHERE state = 'in_flight' AND lease_expires_at < ?1",
    )
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("kira serbest bırakma"))?;
    Ok(Applied::new(WriteOutcome::Count(result.rows_affected()), Vec::new()))
}
