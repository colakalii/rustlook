//! Senkronizasyon motorlarının okuma sorguları (klasör durumu, bilinen UID'ler,
//! e-postanın sunucudaki yeri).

use super::codec::{get, get_bool, get_enum};
use super::read_pool::ReadPool;
use crate::error::db_err;
use rustlook_core::ids::{AccountId, FolderId, MessageId};
use rustlook_core::model::{CursorKind, FolderSyncState, Pop3Seen, RemoteLocation, SyncFolder};
use rustlook_core::{DomainError, DomainResult};

fn opt_u32(value: Option<i64>, what: &'static str) -> DomainResult<Option<u32>> {
    value
        .map(|v| u32::try_from(v).map_err(|_| DomainError::Integrity(format!("{what} aralık dışı: {v}"))))
        .transpose()
}

impl ReadPool {
    /// Hesabın klasörleri ve IMAP senkronizasyon durumları (ağaç sırasıyla değil, ada göre).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn sync_folders(&self, account_id: AccountId) -> DomainResult<Vec<SyncFolder>> {
        let rows = sqlx::query(
            "SELECT id, remote_id, name, role, sync_enabled, uid_validity, uid_next, highest_modseq, last_synced_at \
             FROM folders WHERE account_id = ? ORDER BY sort_order, name",
        )
        .bind(account_id.as_uuid())
        .fetch_all(self.pool())
        .await
        .map_err(db_err("senkronizasyon klasörleri"))?;
        rows.iter()
            .map(|row| {
                let modseq: Option<i64> = get(row, "highest_modseq")?;
                Ok(SyncFolder {
                    id: FolderId::from_uuid(get(row, "id")?),
                    remote_id: get(row, "remote_id")?,
                    name: get(row, "name")?,
                    role: get_enum(row, "role")?,
                    sync_enabled: get_bool(row, "sync_enabled")?,
                    state: FolderSyncState {
                        uid_validity: opt_u32(get(row, "uid_validity")?, "uid_validity")?,
                        uid_next: opt_u32(get(row, "uid_next")?, "uid_next")?,
                        highest_modseq: modseq
                            .map(|m| u64::try_from(m).map_err(|_| DomainError::Integrity("negatif modseq".into())))
                            .transpose()?,
                        last_synced_at: get(row, "last_synced_at")?,
                    },
                })
            })
            .collect()
    }

    /// Klasörde UID'si bilinen e-postaların UID'leri (artan).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn known_uids(&self, folder_id: FolderId) -> DomainResult<Vec<u32>> {
        let uids: Vec<i64> = sqlx::query_scalar(
            "SELECT remote_uid FROM messages WHERE folder_id = ? AND remote_uid IS NOT NULL ORDER BY remote_uid",
        )
        .bind(folder_id.as_uuid())
        .fetch_all(self.pool())
        .await
        .map_err(db_err("bilinen UID'ler"))?;
        uids.into_iter()
            .map(|u| u32::try_from(u).map_err(|_| DomainError::Integrity(format!("UID aralık dışı: {u}"))))
            .collect()
    }

    /// E-postanın sunucudaki yeri.
    ///
    /// # Errors
    /// E-posta yoksa [`DomainError::NotFound`].
    pub async fn remote_location(&self, message_id: MessageId) -> DomainResult<RemoteLocation> {
        let row = sqlx::query(
            "SELECT m.account_id, m.folder_id, m.remote_uid, m.remote_id, f.remote_id AS folder_remote_id \
             FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = ?",
        )
        .bind(message_id.as_uuid())
        .fetch_optional(self.pool())
        .await
        .map_err(db_err("e-posta konumu"))?
        .ok_or_else(|| DomainError::NotFound {
            entity: "message",
            id: message_id.to_string(),
        })?;
        Ok(RemoteLocation {
            message_id,
            account_id: AccountId::from_uuid(get(&row, "account_id")?),
            folder_id: FolderId::from_uuid(get(&row, "folder_id")?),
            folder_remote_id: get(&row, "folder_remote_id")?,
            remote_uid: opt_u32(get(&row, "remote_uid")?, "remote_uid")?,
            remote_id: get(&row, "remote_id")?,
        })
    }

    /// POP3 UIDL defteri.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn pop3_ledger(&self, account_id: AccountId) -> DomainResult<Vec<Pop3Seen>> {
        let rows = sqlx::query(
            "SELECT u.uidl, u.first_seen_at, (u.message_id IS NOT NULL) AS present \
             FROM pop3_uidls u WHERE u.account_id = ?",
        )
        .bind(account_id.as_uuid())
        .fetch_all(self.pool())
        .await
        .map_err(db_err("UIDL defteri"))?;
        rows.iter()
            .map(|row| {
                Ok(Pop3Seen {
                    uidl: get(row, "uidl")?,
                    first_seen_at: get(row, "first_seen_at")?,
                    message_present: get::<i64>(row, "present")? != 0,
                })
            })
            .collect()
    }

    /// Opak senkronizasyon imleci.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn sync_cursor(
        &self,
        account_id: AccountId,
        kind: CursorKind,
        resource: uuid::Uuid,
    ) -> DomainResult<Option<String>> {
        sqlx::query_scalar(
            "SELECT cursor FROM sync_cursors WHERE account_id = ? AND resource_kind = ? AND resource_id = ?",
        )
        .bind(account_id.as_uuid())
        .bind(kind.as_str())
        .bind(resource)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err("senkronizasyon imleci"))
    }
}
