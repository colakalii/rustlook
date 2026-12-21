//! İçe aktarma (PST göçü) defteri işlemleri.
//!
//! E-posta ekleme ile `import_items` kaydı aynı savepoint'tedir (POP3 UIDL
//! defteriyle aynı desen): yarıda kalan aktarım sürdürüldüğünde hiçbir öğe
//! ne kaybolur ne de iki kez eklenir.

use super::super::codec::to_i64;
use super::{Applied, OpContext, WriteOutcome, mail};
use crate::error::db_err;
use rustlook_core::ids::{AccountId, FolderId, ImportRunId};
use rustlook_core::model::{ImportItemKind, ImportRun, ImportedItem, NewMessage};
use rustlook_core::{DomainError, DomainResult};
use sqlx::SqliteConnection;

fn validate_key(key: &str) -> DomainResult<()> {
    if (1..=200).contains(&key.len()) {
        Ok(())
    } else {
        Err(DomainError::Validation(format!("geçersiz içe aktarma anahtarı: {key:?}")))
    }
}

/// Çalıştırmayı başlatır veya sürdürür (durum `running` olur; sayaçlar korunur).
pub(super) async fn start_run(conn: &mut SqliteConnection, run: &ImportRun, ctx: &OpContext) -> DomainResult<Applied> {
    sqlx::query(
        "INSERT INTO import_runs (id, account_id, source_kind, source_fingerprint, source_name, state, items_total, \
         started_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6, ?7, ?7) \
         ON CONFLICT (id) DO UPDATE SET state = 'running', source_name = excluded.source_name, \
         items_total = MAX(items_total, excluded.items_total), last_error = NULL, finished_at = NULL, \
         updated_at = excluded.updated_at",
    )
    .bind(run.id.as_uuid())
    .bind(run.account_id.as_uuid())
    .bind(run.source_kind.as_str())
    .bind(&run.source_fingerprint)
    .bind(&run.source_name)
    .bind(to_i64(run.items_total, "items_total")?)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("içe aktarma başlatma"))?;
    Ok(Applied::new(WriteOutcome::Done, Vec::new()))
}

async fn record(conn: &mut SqliteConnection, run_id: ImportRunId, items: &[ImportedItem], ctx: &OpContext) -> DomainResult<u64> {
    let mut imported = 0_i64;
    let mut skipped = 0_i64;
    for item in items {
        validate_key(&item.key)?;
        let result = sqlx::query(
            "INSERT INTO import_items (run_id, item_key, target_kind, target_id, imported_at) VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT (run_id, item_key) DO NOTHING",
        )
        .bind(run_id.as_uuid())
        .bind(&item.key)
        .bind(item.kind.as_str())
        .bind(item.target_id)
        .bind(ctx.now)
        .execute(&mut *conn)
        .await
        .map_err(db_err("içe aktarılan öğe kaydı"))?;
        if result.rows_affected() > 0 {
            if item.kind == ImportItemKind::Skipped {
                skipped += 1;
            } else {
                imported += 1;
            }
        }
    }
    let updated = sqlx::query(
        "UPDATE import_runs SET items_imported = items_imported + ?2, items_skipped = items_skipped + ?3, updated_at = ?4 \
         WHERE id = ?1",
    )
    .bind(run_id.as_uuid())
    .bind(imported)
    .bind(skipped)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("içe aktarma sayaçları"))?;
    if updated.rows_affected() == 0 {
        return Err(DomainError::NotFound { entity: "import_run", id: run_id.as_uuid().to_string() });
    }
    Ok(u64::try_from(imported + skipped).unwrap_or(0))
}

/// PIM öğeleri veya atlananlar için defter kaydı.
pub(super) async fn record_items(
    conn: &mut SqliteConnection,
    run_id: ImportRunId,
    items: &[ImportedItem],
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let count = record(conn, run_id, items, ctx).await?;
    Ok(Applied::new(WriteOutcome::Count(count), Vec::new()))
}

/// E-postaları ekler ve anahtarlarını aynı işlemde deftere yazar.
pub(super) async fn ingest(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    folder_id: FolderId,
    run_id: ImportRunId,
    messages: Vec<(String, NewMessage)>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    for (key, _) in &messages {
        validate_key(key)?;
    }
    let (keys, messages): (Vec<String>, Vec<NewMessage>) = messages.into_iter().unzip();
    let applied = mail::ingest(conn, account_id, folder_id, messages, ctx).await?;
    let WriteOutcome::Messages(ids) = &applied.outcome else {
        return Err(DomainError::Integrity("e-posta ekleme beklenmeyen sonuç döndürdü".into()));
    };
    let items: Vec<ImportedItem> = keys
        .into_iter()
        .zip(ids)
        .map(|(key, id)| ImportedItem { key, kind: ImportItemKind::Message, target_id: Some(id.as_uuid()) })
        .collect();
    record(conn, run_id, &items, ctx).await?;
    Ok(applied)
}

/// Çalıştırmayı bitirir.
pub(super) async fn finish_run(
    conn: &mut SqliteConnection,
    run_id: ImportRunId,
    state: rustlook_core::model::ImportRunState,
    warnings: u64,
    error: Option<&str>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let finished = (state != rustlook_core::model::ImportRunState::Running).then_some(ctx.now);
    let result = sqlx::query(
        "UPDATE import_runs SET state = ?2, warnings = warnings + ?3, last_error = ?4, finished_at = ?5, updated_at = ?6 \
         WHERE id = ?1",
    )
    .bind(run_id.as_uuid())
    .bind(state.as_str())
    .bind(to_i64(warnings, "warnings")?)
    .bind(error)
    .bind(finished)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("içe aktarma bitirme"))?;
    if result.rows_affected() == 0 {
        return Err(DomainError::NotFound { entity: "import_run", id: run_id.as_uuid().to_string() });
    }
    Ok(Applied::new(WriteOutcome::Done, Vec::new()))
}
