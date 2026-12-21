//! Kural planlarının uygulanması.
//!
//! Tek işlemde (savepoint): `rule_applications` kayıtları, posta kutusu
//! eylemleri (okundu/bayrak/taşıma/silme → kuyruğa da eklenir, kategori, önem)
//! ve otomatik yanıt geçmişi. Böylece çökme sonrası yeniden işleme aynı
//! eylemleri ikinci kez yapmaz.
//!
//! İletme, otomatik yanıt gönderimi, masaüstü bildirimi ve klasöre kopyalama
//! burada yapılmaz: plan çağırana döner ve uygulama katmanı yürütür
//! (otomatik yanıt geçmişi burada yazıldığı için en fazla bir kez gönderilir).

use super::{Applied, OpContext, WriteOutcome, mail};
use crate::error::db_err;
use rustlook_core::ids::FolderId;
use rustlook_core::model::FlagChange;
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use rules_engine::{ActionPlan, RuleAction};
use sqlx::SqliteConnection;

pub(super) async fn apply_plan(conn: &mut SqliteConnection, plan: &ActionPlan, ctx: &OpContext) -> DomainResult<Applied> {
    let id = plan.message_id;
    let state = mail::load_state(conn, id)
        .await?
        .ok_or_else(|| DomainError::NotFound { entity: "message", id: id.to_string() })?;

    for applied in plan.evaluated.iter().filter(|a| !a.replayed) {
        // Kural bu arada silinmişse kayıt atlanır (FK ihlali yerine).
        sqlx::query(
            "INSERT INTO rule_applications (rule_id, message_id, rule_version, applied_at, outcome) \
             SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS (SELECT 1 FROM rules WHERE id = ?1) \
             ON CONFLICT (rule_id, message_id, rule_version) DO NOTHING",
        )
        .bind(applied.rule_id.as_uuid())
        .bind(id.as_uuid())
        .bind(applied.version)
        .bind(ctx.now)
        .bind(applied.outcome.as_str())
        .execute(&mut *conn)
        .await
        .map_err(db_err("kural uygulama kaydı"))?;
    }

    let mut change = FlagChange::default();
    let mut location: Option<FolderId> = None;
    let mut touched = false;
    for planned in &plan.actions {
        match &planned.action {
            RuleAction::MarkRead => change.read = Some(true),
            RuleAction::Flag => change.flagged = Some(true),
            RuleAction::MoveToFolder(Some(folder)) => location = Some(*folder),
            RuleAction::Delete => {
                let trash: Option<uuid::Uuid> =
                    sqlx::query_scalar("SELECT id FROM folders WHERE account_id = ? AND role = 'trash' LIMIT 1")
                        .bind(state.account_id.as_uuid())
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(db_err("çöp klasörü"))?;
                match trash {
                    Some(trash) => location = Some(FolderId::from_uuid(trash)),
                    None => tracing::warn!(message = %id, "kural silme eylemi: hesapta Silinmiş Öğeler klasörü yok"),
                }
            }
            RuleAction::SetCategory(Some(category)) => {
                let result = sqlx::query(
                    "INSERT INTO message_categories (message_id, category_id) \
                     SELECT ?1, id FROM categories WHERE id = ?2 AND account_id = ?3 \
                     ON CONFLICT (message_id, category_id) DO NOTHING",
                )
                .bind(id.as_uuid())
                .bind(category.as_uuid())
                .bind(state.account_id.as_uuid())
                .execute(&mut *conn)
                .await
                .map_err(db_err("kural kategori eylemi"))?;
                touched |= result.rows_affected() > 0;
            }
            RuleAction::SetImportance(importance) => {
                let result = sqlx::query(
                    "UPDATE messages SET importance = ?, revision = revision + 1, updated_at = ? \
                      WHERE id = ? AND importance <> ?",
                )
                .bind(importance.as_str())
                .bind(ctx.now)
                .bind(id.as_uuid())
                .bind(importance.as_str())
                .execute(&mut *conn)
                .await
                .map_err(db_err("kural önem eylemi"))?;
                touched |= result.rows_affected() > 0;
            }
            RuleAction::AutoReply { .. } => {
                if let Some(recipient) = &planned.recipient {
                    sqlx::query(
                        "INSERT INTO rule_auto_replies (rule_id, sender, message_id, replied_at) \
                         SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM rules WHERE id = ?1) \
                         ON CONFLICT (rule_id, sender) DO NOTHING",
                    )
                    .bind(planned.rule_id.as_uuid())
                    .bind(recipient.normalized())
                    .bind(id.as_uuid())
                    .bind(ctx.now)
                    .execute(&mut *conn)
                    .await
                    .map_err(db_err("otomatik yanıt geçmişi"))?;
                }
            }
            // Uygulama katmanının eylemleri (bkz. modül belgesi) ve derleyicinin
            // zaten elediği hedefsiz eylemler.
            RuleAction::CopyToFolder(_)
            | RuleAction::ForwardTo(_)
            | RuleAction::Notify(_)
            | RuleAction::MoveToFolder(None)
            | RuleAction::SetCategory(None) => {}
        }
    }

    let mut events = Vec::new();
    if touched {
        events.push(SystemEvent::FolderChanged {
            folder_id: state.folder_id,
            inserted: Vec::new(),
            updated: vec![id],
            removed: Vec::new(),
        });
    }
    let unchanged_flags = state.flags.apply(&change) == state.flags;
    if !change.is_empty() && !unchanged_flags {
        events.extend(mail::set_flags(conn, &[id], change, ctx).await?.events);
    }
    if let Some(target) = location.filter(|t| *t != state.folder_id) {
        events.extend(mail::move_messages(conn, &[id], target, ctx).await?.events);
    }
    Ok(Applied::new(WriteOutcome::Done, events))
}

/// Kuralı ekler veya günceller. Güncellemede `rule_version` artar: önceki
/// sürümün `rule_applications` kayıtları yeni sürümü engellemez.
pub(super) async fn save_rule(conn: &mut SqliteConnection, rule: &rules_engine::Rule, ctx: &OpContext) -> DomainResult<Applied> {
    let id = rule.id.as_uuid();
    let version: i64 = sqlx::query_scalar(
        "INSERT INTO rules (id, account_id, name, direction, match_mode, priority, is_enabled, stop_processing, \
                            rule_version, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?9) \
         ON CONFLICT (id) DO UPDATE SET account_id = excluded.account_id, name = excluded.name, \
             direction = excluded.direction, match_mode = excluded.match_mode, priority = excluded.priority, \
             is_enabled = excluded.is_enabled, stop_processing = excluded.stop_processing, \
             rule_version = rules.rule_version + 1, updated_at = excluded.updated_at \
         RETURNING rule_version",
    )
    .bind(id)
    .bind(rule.account_id.map(|a| a.as_uuid()))
    .bind(&rule.name)
    .bind(rule.direction.as_str())
    .bind(rule.match_mode.as_str())
    .bind(rule.priority)
    .bind(rule.enabled)
    .bind(rule.stop_processing)
    .bind(ctx.now)
    .fetch_one(&mut *conn)
    .await
    .map_err(db_err("kural kaydetme"))?;

    for table in ["DELETE FROM rule_conditions WHERE rule_id = ?", "DELETE FROM rule_actions WHERE rule_id = ?"] {
        sqlx::query(table).bind(id).execute(&mut *conn).await.map_err(db_err("kural ayrıntıları silme"))?;
    }
    for (position, c) in rule.conditions.iter().enumerate() {
        sqlx::query(
            "INSERT INTO rule_conditions (rule_id, position, field, operator, header_name, value, negate) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(i64::try_from(position).unwrap_or(i64::MAX))
        .bind(c.field.as_str())
        .bind(c.operator.as_str())
        .bind(c.header_name.as_deref())
        .bind(c.value.as_deref())
        .bind(c.negate)
        .execute(&mut *conn)
        .await
        .map_err(db_err("kural koşulu"))?;
    }
    for (position, a) in rule.actions.iter().enumerate() {
        let (folder, category) = match a {
            RuleAction::MoveToFolder(f) | RuleAction::CopyToFolder(f) => (f.map(|f| f.as_uuid()), None),
            RuleAction::SetCategory(c) => (None, c.map(|c| c.as_uuid())),
            _ => (None, None),
        };
        sqlx::query(
            "INSERT INTO rule_actions (rule_id, position, action, target_folder_id, target_category_id, argument) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(i64::try_from(position).unwrap_or(i64::MAX))
        .bind(a.kind().as_str())
        .bind(folder)
        .bind(category)
        .bind(a.argument())
        .execute(&mut *conn)
        .await
        .map_err(db_err("kural eylemi"))?;
    }
    Ok(Applied::new(WriteOutcome::Count(u64::try_from(version).unwrap_or(0)), Vec::new()))
}

/// Kuralı siler (koşullar, eylemler ve geçmiş CASCADE ile gider).
pub(super) async fn delete_rule(conn: &mut SqliteConnection, id: rustlook_core::ids::RuleId) -> DomainResult<Applied> {
    let result = sqlx::query("DELETE FROM rules WHERE id = ?")
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("kural silme"))?;
    Ok(Applied::new(WriteOutcome::Count(result.rows_affected()), Vec::new()))
}
