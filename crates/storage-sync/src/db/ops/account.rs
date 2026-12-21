//! Hesap ve klasör işlemleri.

use super::{Applied, OpContext, WriteOutcome};
use crate::error::{db_err, json_err};
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{FolderRole, NewAccount, NewFolder};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::{Row, SqliteConnection};

pub(super) async fn upsert_account(conn: &mut SqliteConnection, account: &NewAccount, ctx: &OpContext) -> DomainResult<Applied> {
    if account.email_address.trim().is_empty() || account.credential_ref.trim().is_empty() {
        return Err(DomainError::Validation("e-posta adresi ve credential_ref boş olamaz".into()));
    }
    let config = serde_json::to_string(&account.config).map_err(json_err("hesap yapılandırması"))?;
    sqlx::query(
        "INSERT INTO accounts (id, kind, display_name, email_address, auth_kind, credential_ref, \
         config_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8) \
         ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, display_name = excluded.display_name, \
         email_address = excluded.email_address, auth_kind = excluded.auth_kind, \
         credential_ref = excluded.credential_ref, config_json = excluded.config_json, \
         revision = revision + 1, updated_at = excluded.updated_at",
    )
    .bind(account.id.as_uuid())
    .bind(account.kind.as_str())
    .bind(&account.display_name)
    .bind(account.email_address.trim())
    .bind(account.auth_kind.as_str())
    .bind(&account.credential_ref)
    .bind(config)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("hesap kaydetme"))?;
    Ok(Applied::new(
        WriteOutcome::Done,
        vec![SystemEvent::AccountChanged {
            account_id: account.id,
            removed: false,
        }],
    ))
}

pub(super) async fn delete_account(conn: &mut SqliteConnection, id: AccountId) -> DomainResult<Applied> {
    let result = sqlx::query("DELETE FROM accounts WHERE id = ?")
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("hesap silme"))?;
    if result.rows_affected() == 0 {
        return Err(DomainError::NotFound {
            entity: "account",
            id: id.to_string(),
        });
    }
    Ok(Applied::new(
        WriteOutcome::Done,
        vec![SystemEvent::AccountChanged {
            account_id: id,
            removed: true,
        }],
    ))
}

/// Klasörün sahibi olan hesabı döndürür.
pub(super) async fn folder_account(conn: &mut SqliteConnection, folder: FolderId) -> DomainResult<AccountId> {
    let row = sqlx::query("SELECT account_id FROM folders WHERE id = ?")
        .bind(folder.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("klasör arama"))?
        .ok_or_else(|| DomainError::NotFound {
            entity: "folder",
            id: folder.to_string(),
        })?;
    let account: uuid::Uuid = row.try_get("account_id").map_err(db_err("account_id"))?;
    Ok(AccountId::from_uuid(account))
}

pub(super) async fn upsert_folder(conn: &mut SqliteConnection, folder: &NewFolder, ctx: &OpContext) -> DomainResult<Applied> {
    if folder.name.trim().is_empty() {
        return Err(DomainError::Validation("klasör adı boş olamaz".into()));
    }
    if let Some(parent) = folder.parent_id {
        if parent == folder.id {
            return Err(DomainError::Validation("klasör kendisinin üstü olamaz".into()));
        }
        if folder_account(conn, parent).await? != folder.account_id {
            return Err(DomainError::Validation("üst klasör başka bir hesaba ait".into()));
        }
        // Döngü denetimi: yeni üst klasörün ataları arasında bu klasör olmamalı.
        let cycle = sqlx::query(
            "WITH RECURSIVE ancestors(id) AS ( \
                 SELECT ?1 UNION SELECT f.parent_id FROM folders f JOIN ancestors a ON f.id = a.id \
                 WHERE f.parent_id IS NOT NULL) \
             SELECT 1 FROM ancestors WHERE id = ?2 LIMIT 1",
        )
        .bind(parent.as_uuid())
        .bind(folder.id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("klasör döngü denetimi"))?;
        if cycle.is_some() {
            return Err(DomainError::Validation("klasör ağacında döngü oluşur".into()));
        }
    }
    sqlx::query(
        "INSERT INTO folders (id, account_id, parent_id, remote_id, name, role, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) \
         ON CONFLICT (id) DO UPDATE SET parent_id = excluded.parent_id, remote_id = excluded.remote_id, \
         name = excluded.name, role = excluded.role, revision = revision + 1, updated_at = excluded.updated_at \
         WHERE folders.account_id = excluded.account_id",
    )
    .bind(folder.id.as_uuid())
    .bind(folder.account_id.as_uuid())
    .bind(folder.parent_id.map(|p| p.as_uuid()))
    .bind(folder.remote_id.as_deref())
    .bind(folder.name.trim())
    .bind(folder.role.as_str())
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("klasör kaydetme"))?;
    Ok(Applied::new(
        WriteOutcome::Done,
        vec![SystemEvent::FolderTreeChanged {
            account_id: folder.account_id,
        }],
    ))
}

pub(super) async fn delete_folder(conn: &mut SqliteConnection, id: FolderId) -> DomainResult<Applied> {
    let row = sqlx::query("SELECT account_id, role FROM folders WHERE id = ?")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("klasör"))?
        .ok_or_else(|| DomainError::NotFound { entity: "folder", id: id.to_string() })?;
    let account: uuid::Uuid = row.try_get("account_id").map_err(db_err("klasör hesabı"))?;
    let role: String = row.try_get("role").map_err(db_err("klasör rolü"))?;
    if role != FolderRole::Custom.as_str() {
        return Err(DomainError::Validation("Gelen Kutusu, Gönderilmiş Öğeler gibi sistem klasörleri silinemez".into()));
    }
    // Alt klasörler ve iletiler ON DELETE CASCADE ile gider.
    sqlx::query("DELETE FROM folders WHERE id = ?")
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("klasör silme"))?;
    Ok(Applied::new(
        WriteOutcome::Done,
        vec![SystemEvent::FolderTreeChanged { account_id: AccountId::from_uuid(account) }],
    ))
}
