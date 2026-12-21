//! Salt okunur bağlantı havuzu ve UI sorguları.
//!
//! Okuyucular WAL sayesinde yazıcıyı beklemez ve yazıcıyı bekletmez. Bağlantılar
//! `SQLITE_OPEN_READONLY` ile açılır: bir okuma sorgusunun yanlışlıkla yazması
//! derleme değil çalışma zamanında, ama kesin olarak reddedilir.
//!
//! Liste sorguları `OFFSET` kullanmaz; `(received_at, id)` imleciyle sayfalanır
//! (sanal kaydırma için O(log n) atlama, araya yeni e-posta girince kayma yok).

use super::codec::{get, get_bool, get_enum, get_flags, get_from};
use crate::error::db_err;
use rustlook_core::config::StorageConfig;
use rustlook_core::secret::Secret;
use rustlook_core::ids::{AccountId, CommandId, FolderId, MessageId, ThreadId};
use rustlook_core::model::{CommandState, FolderRole, MessageSummary};
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqlitePoolOptions, SqliteRow};
use std::path::Path;
use std::time::Duration;

/// Sayfalama imleci: önceki sayfanın son öğesi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageCursor {
    /// Son öğenin alınma zamanı (epoch ms).
    pub received_at: i64,
    /// Son öğenin kimliği (aynı zamanlı öğeleri ayırır).
    pub id: MessageId,
}

/// İmleçli sayfa.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    /// Sayfadaki öğeler.
    pub items: Vec<T>,
    /// Sonraki sayfanın imleci; `None` ise son sayfa.
    pub next: Option<PageCursor>,
}

/// Konuşma özet sayaçları.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadStats {
    /// Konuşmadaki e-posta sayısı.
    pub message_count: u32,
    /// Okunmamış e-posta sayısı.
    pub unread_count: u32,
    /// Son e-postanın zamanı (epoch ms).
    pub last_message_at: i64,
}

/// En büyük sayfa boyutu; daha büyük istekler bu değere kırpılır.
pub const MAX_PAGE_SIZE: u32 = 500;

/// Liste/özet sorgularının ortak `SELECT` başı; `concat!` ile derleme zamanında
/// birleştirilir, böylece SQL metni tamamen statiktir (enjeksiyon yüzeyi yok).
macro_rules! summary_select {
    ($($tail:literal),* $(,)?) => {
        concat!("SELECT m.id, m.account_id, m.folder_id, m.thread_id, m.subject, m.snippet, \
     m.from_name, m.from_address, m.received_at, m.is_read, m.is_flagged, m.is_answered, \
     m.is_forwarded, m.is_draft, m.has_attachments, m.importance, \
     EXISTS (SELECT 1 FROM sync_queue q WHERE q.target_kind = 'message' AND q.target_id = m.id \
             AND q.state IN ('pending', 'in_flight', 'failed')) AS has_pending_changes ", $($tail),*)
    };
}

/// Salt okunur bağlantı havuzu.
#[derive(Debug, Clone)]
pub struct ReadPool {
    pool: SqlitePool,
}

impl ReadPool {
    /// Havuzu açar. Veritabanı ve migrasyonlar yazıcı tarafından önceden hazırlanmış olmalıdır;
    /// `key` yazıcıyla aynı SQLCipher anahtarıdır.
    ///
    /// # Errors
    /// Veritabanı açılamazsa.
    pub async fn connect(db_path: &Path, config: &StorageConfig, key: &Secret) -> DomainResult<Self> {
        let key = super::key_pragma(key)?;
        // journal_mode bilinçli olarak ayarlanmaz: salt okunur bağlantı WAL'e
        // geçiremez; mod yazıcı tarafından kalıcı olarak ayarlanmıştır.
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .pragma("key", key.as_str().to_owned())
            .filename(db_path)
            .read_only(true)
            .foreign_keys(true)
            .busy_timeout(Duration::from_millis(config.busy_timeout_ms))
            .pragma("temp_store", "MEMORY");
        let pool = SqlitePoolOptions::new()
            .max_connections(config.read_pool_size.max(1))
            .acquire_timeout(Duration::from_millis(config.busy_timeout_ms.max(1_000)))
            .connect_with(options)
            .await
            .map_err(db_err("okuma havuzu"))?;
        Ok(Self { pool })
    }

    /// Ham havuz (diğer crate'lerin kendi okuma sorguları için).
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Havuzu kapatır; bekleyen sorguların bitmesini bekler.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Klasördeki e-postaları en yeniden eskiye, imleçle sayfalar.
    /// Yerelde silinmeyi bekleyenler gizlenir.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn list_messages(
        &self,
        folder_id: FolderId,
        after: Option<&PageCursor>,
        limit: u32,
    ) -> DomainResult<Page<MessageSummary>> {
        let limit = limit.clamp(1, MAX_PAGE_SIZE);
        let rows = match after {
            None => {
                sqlx::query(summary_select!(
                    "FROM messages m WHERE m.folder_id = ? AND m.is_pending_delete = 0 \
                     ORDER BY m.received_at DESC, m.id DESC LIMIT ?"
                ))
                    .bind(folder_id.as_uuid())
                    .bind(i64::from(limit) + 1)
                    .fetch_all(&self.pool)
                    .await
            }
            Some(cursor) => {
                sqlx::query(summary_select!(
                    "FROM messages m WHERE m.folder_id = ? AND m.is_pending_delete = 0 \
                       AND (m.received_at, m.id) < (?, ?) \
                     ORDER BY m.received_at DESC, m.id DESC LIMIT ?"
                ))
                    .bind(folder_id.as_uuid())
                    .bind(cursor.received_at)
                    .bind(cursor.id.as_uuid())
                    .bind(i64::from(limit) + 1)
                    .fetch_all(&self.pool)
                    .await
            }
        }
        .map_err(db_err("e-posta listesi"))?;

        let mut items = rows.iter().map(summary_from_row).collect::<DomainResult<Vec<_>>>()?;
        let has_more = items.len() > limit as usize;
        items.truncate(limit as usize);
        let next = if has_more {
            items.last().map(|last| PageCursor {
                received_at: last.received_at,
                id: last.id,
            })
        } else {
            None
        };
        Ok(Page { items, next })
    }

    /// Tek e-postanın özeti.
    ///
    /// # Errors
    /// Yoksa [`DomainError::NotFound`].
    pub async fn message_summary(&self, id: MessageId) -> DomainResult<MessageSummary> {
        let row = sqlx::query(summary_select!("FROM messages m WHERE m.id = ?"))
            .bind(id.as_uuid())
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err("e-posta özeti"))?
            .ok_or_else(|| DomainError::NotFound {
                entity: "message",
                id: id.to_string(),
            })?;
        summary_from_row(&row)
    }

    /// Klasördeki okunmamış (ve silinmeyi beklemeyen) e-posta sayısı.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn unread_count(&self, folder_id: FolderId) -> DomainResult<u64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages WHERE folder_id = ? AND is_read = 0 AND is_pending_delete = 0",
        )
        .bind(folder_id.as_uuid())
        .fetch_one(&self.pool)
        .await
        .map_err(db_err("okunmamış sayısı"))?;
        u64::try_from(count).map_err(|_| DomainError::Integrity("negatif sayı".into()))
    }

    /// Hesabın belirli roldeki klasörü (ör. gelen kutusu).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn folder_by_role(&self, account_id: AccountId, role: FolderRole) -> DomainResult<Option<FolderId>> {
        let id: Option<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM folders WHERE account_id = ? AND role = ?")
            .bind(account_id.as_uuid())
            .bind(role.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err("rol klasörü"))?;
        Ok(id.map(FolderId::from_uuid))
    }

    /// E-postanın bağlı olduğu konuşma.
    ///
    /// # Errors
    /// E-posta yoksa [`DomainError::NotFound`].
    pub async fn thread_of(&self, message_id: MessageId) -> DomainResult<ThreadId> {
        let id: Option<uuid::Uuid> = sqlx::query_scalar("SELECT thread_id FROM messages WHERE id = ?")
            .bind(message_id.as_uuid())
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err("konuşma kimliği"))?;
        id.map(ThreadId::from_uuid).ok_or_else(|| DomainError::NotFound {
            entity: "message",
            id: message_id.to_string(),
        })
    }

    /// Konuşmanın sayaçları.
    ///
    /// # Errors
    /// Konuşma yoksa [`DomainError::NotFound`].
    pub async fn thread_stats(&self, thread_id: ThreadId) -> DomainResult<ThreadStats> {
        let row = sqlx::query("SELECT message_count, unread_count, last_message_at FROM threads WHERE id = ?")
            .bind(thread_id.as_uuid())
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err("konuşma sayaçları"))?
            .ok_or_else(|| DomainError::NotFound {
                entity: "thread",
                id: thread_id.to_string(),
            })?;
        let count = |column: &'static str| -> DomainResult<u32> {
            let value: i64 = get(&row, column)?;
            u32::try_from(value).map_err(|_| DomainError::Integrity(format!("{column} aralık dışı")))
        };
        Ok(ThreadStats {
            message_count: count("message_count")?,
            unread_count: count("unread_count")?,
            last_message_at: get(&row, "last_message_at")?,
        })
    }

    /// Komutun güncel durumu.
    ///
    /// # Errors
    /// Komut yoksa [`DomainError::NotFound`].
    pub async fn command_state(&self, command_id: CommandId) -> DomainResult<CommandState> {
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM sync_queue WHERE id = ?")
            .bind(command_id.as_uuid())
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err("komut durumu"))?;
        state
            .ok_or_else(|| DomainError::NotFound {
                entity: "command",
                id: command_id.to_string(),
            })?
            .parse()
    }
}

fn summary_from_row(row: &SqliteRow) -> DomainResult<MessageSummary> {
    Ok(MessageSummary {
        id: MessageId::from_uuid(get(row, "id")?),
        account_id: AccountId::from_uuid(get(row, "account_id")?),
        folder_id: FolderId::from_uuid(get(row, "folder_id")?),
        thread_id: ThreadId::from_uuid(get(row, "thread_id")?),
        subject: get(row, "subject")?,
        snippet: get(row, "snippet")?,
        from: get_from(row)?,
        received_at: get(row, "received_at")?,
        flags: get_flags(row)?,
        has_attachments: get_bool(row, "has_attachments")?,
        importance: get_enum(row, "importance")?,
        has_pending_changes: get_bool(row, "has_pending_changes")?,
    })
}
