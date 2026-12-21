//! UI ve uygulama katmanı için hesap, klasör ağacı ve ileti zarfı okumaları.

use super::codec::{get, get_enum};
use super::read_pool::ReadPool;
use crate::error::db_err;
use rustlook_core::DomainResult;
use rustlook_core::ids::{AccountId, FolderId, MessageId};
use rustlook_core::model::{AccountKind, AuthKind, BlobHash, FolderRole};
use serde::{Deserialize, Serialize};

/// Klasör kaydı (komutlar için).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRecord {
    /// Kimlik.
    pub id: FolderId,
    /// Hesap.
    pub account_id: AccountId,
    /// Üst klasör.
    pub parent_id: Option<FolderId>,
    /// Sunucudaki ad (IMAP kodlu tam yol; yerel klasörde yok).
    pub remote_id: Option<String>,
    /// Görünen ad.
    pub name: String,
    /// Rol.
    pub role: FolderRole,
}

/// Hesap özeti (kimlik bilgisi içermez).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSummary {
    /// Kimlik.
    pub id: AccountId,
    /// Tür.
    pub kind: AccountKind,
    /// Görünen ad.
    pub display_name: String,
    /// Adres.
    pub email_address: String,
}

/// İşçileri kurmak için hesap kaydı (gizli bilgi içermez; parola kasada,
/// `credential_ref` anahtarıyla durur).
#[derive(Debug, Clone, PartialEq)]
pub struct AccountRecord {
    /// Özet.
    pub summary: AccountSummary,
    /// Kimlik doğrulama yöntemi.
    pub auth_kind: AuthKind,
    /// Kasa anahtarı.
    pub credential_ref: String,
    /// Sunucu ayarları (JSON).
    pub config: serde_json::Value,
    /// Etkin mi.
    pub enabled: bool,
}

/// Klasör ağacı düğümü.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderView {
    /// Kimlik.
    pub id: FolderId,
    /// Hesap.
    pub account_id: AccountId,
    /// Üst klasör.
    pub parent_id: Option<FolderId>,
    /// Ad.
    pub name: String,
    /// Rol.
    pub role: FolderRole,
    /// Okunmamış sayısı.
    pub unread: u32,
    /// Toplam e-posta.
    pub total: u32,
    /// Sunucuda var mı (`false`: yerel klasör, ör. PST aktarımı).
    pub is_remote: bool,
}

/// Yanıt/iletme için iletinin başlık özeti ve blob'ları.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageEnvelope {
    /// İleti.
    pub id: MessageId,
    /// Hesap.
    pub account_id: AccountId,
    /// Klasör.
    pub folder_id: FolderId,
    /// Konu.
    pub subject: String,
    /// Gönderen adı.
    pub from_name: Option<String>,
    /// Gönderen adresi.
    pub from_address: Option<String>,
    /// `Message-ID` (köşeli parantezsiz).
    pub message_id_header: Option<String>,
    /// `In-Reply-To`.
    pub in_reply_to: Option<String>,
    /// Gönderilme zamanı.
    pub sent_at: Option<i64>,
    /// Ham ileti (gövde indirilmediyse `None`).
    pub raw_blob: Option<BlobHash>,
    /// Ham boyut.
    pub size_bytes: u64,
    /// Düz metin gövde.
    pub body_text_blob: Option<BlobHash>,
    /// HTML gövde (temizlenmemiş).
    pub body_html_blob: Option<BlobHash>,
}

fn count(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl ReadPool {
    /// Tüm hesaplar (ada göre).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn accounts(&self) -> DomainResult<Vec<AccountSummary>> {
        let rows = sqlx::query("SELECT id, kind, display_name, email_address FROM accounts ORDER BY display_name, id")
            .fetch_all(self.pool())
            .await
            .map_err(db_err("hesaplar"))?;
        rows.iter()
            .map(|row| {
                Ok(AccountSummary {
                    id: AccountId::from_uuid(get(row, "id")?),
                    kind: get_enum(row, "kind")?,
                    display_name: get(row, "display_name")?,
                    email_address: get(row, "email_address")?,
                })
            })
            .collect()
    }

    /// Tek hesap.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn account(&self, id: AccountId) -> DomainResult<Option<AccountSummary>> {
        Ok(self.accounts().await?.into_iter().find(|a| a.id == id))
    }

    /// Hesap kaydı (ayarlarıyla).
    ///
    /// # Errors
    /// Depolama hatası veya bozuk ayar JSON'u.
    pub async fn account_record(&self, id: AccountId) -> DomainResult<Option<AccountRecord>> {
        let row = sqlx::query(
            "SELECT id, kind, display_name, email_address, auth_kind, credential_ref, config_json, is_enabled FROM accounts WHERE id = ?",
        )
        .bind(id.as_uuid())
        .fetch_optional(self.pool())
        .await
        .map_err(db_err("hesap kaydı"))?;
        let Some(row) = row else { return Ok(None) };
        let config: String = get(&row, "config_json")?;
        let enabled: i64 = get(&row, "is_enabled")?;
        Ok(Some(AccountRecord {
            summary: AccountSummary {
                id: AccountId::from_uuid(get(&row, "id")?),
                kind: get_enum(&row, "kind")?,
                display_name: get(&row, "display_name")?,
                email_address: get(&row, "email_address")?,
            },
            auth_kind: get_enum(&row, "auth_kind")?,
            credential_ref: get(&row, "credential_ref")?,
            config: serde_json::from_str(&config)
                .map_err(|e| rustlook_core::DomainError::Integrity(format!("hesap ayarı bozuk: {e}")))?,
            enabled: enabled != 0,
        }))
    }

    /// Hesabın klasörleri, sayaçlarıyla (sıra: `sort_order`, ad).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn folder_tree(&self, account_id: AccountId) -> DomainResult<Vec<FolderView>> {
        let rows = sqlx::query(
            "SELECT f.id, f.account_id, f.parent_id, f.name, f.role, f.remote_id IS NOT NULL AS is_remote, \
                    (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id AND m.is_read = 0) AS unread, \
                    (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id) AS total \
               FROM folders f WHERE f.account_id = ? ORDER BY f.sort_order, f.name",
        )
        .bind(account_id.as_uuid())
        .fetch_all(self.pool())
        .await
        .map_err(db_err("klasör ağacı"))?;
        rows.iter()
            .map(|row| {
                Ok(FolderView {
                    id: FolderId::from_uuid(get(row, "id")?),
                    account_id: AccountId::from_uuid(get(row, "account_id")?),
                    parent_id: get::<Option<uuid::Uuid>>(row, "parent_id")?.map(FolderId::from_uuid),
                    name: get(row, "name")?,
                    role: get_enum(row, "role")?,
                    unread: count(get(row, "unread")?),
                    total: count(get(row, "total")?),
                    is_remote: get::<i64>(row, "is_remote")? != 0,
                })
            })
            .collect()
    }

    /// İletinin zarfı.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn message_envelope(&self, id: MessageId) -> DomainResult<Option<MessageEnvelope>> {
        let row = sqlx::query(
            "SELECT account_id, folder_id, subject, from_name, from_address, message_id_header, in_reply_to, sent_at, \
                    raw_blob_hash, size_bytes, body_text_blob_hash, body_html_blob_hash FROM messages WHERE id = ?",
        )
        .bind(id.as_uuid())
        .fetch_optional(self.pool())
        .await
        .map_err(db_err("ileti zarfı"))?;
        let Some(row) = row else { return Ok(None) };
        let hash = |column: &'static str| -> DomainResult<Option<BlobHash>> {
            get::<Option<Vec<u8>>>(&row, column)?.map(|b| BlobHash::from_slice(&b)).transpose()
        };
        Ok(Some(MessageEnvelope {
            id,
            account_id: AccountId::from_uuid(get(&row, "account_id")?),
            folder_id: FolderId::from_uuid(get(&row, "folder_id")?),
            subject: get(&row, "subject")?,
            from_name: get(&row, "from_name")?,
            from_address: get(&row, "from_address")?,
            message_id_header: get(&row, "message_id_header")?,
            in_reply_to: get(&row, "in_reply_to")?,
            sent_at: get(&row, "sent_at")?,
            raw_blob: hash("raw_blob_hash")?,
            size_bytes: u64::try_from(get::<i64>(&row, "size_bytes")?).unwrap_or(0),
            body_text_blob: hash("body_text_blob_hash")?,
            body_html_blob: hash("body_html_blob_hash")?,
        }))
    }
}

/// İletinin eki.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    /// Kimlik.
    pub id: rustlook_core::ids::AttachmentId,
    /// Dosya adı.
    pub filename: Option<String>,
    /// İçerik türü.
    pub content_type: String,
    /// `cid:` kimliği (gövdedeki satır içi görseller).
    pub content_id: Option<String>,
    /// Satır içi mi.
    pub inline: bool,
    /// Boyut.
    pub size_bytes: u64,
    /// İçerik (henüz indirilmediyse yok).
    #[serde(skip)]
    pub blob: Option<BlobHash>,
}

impl ReadPool {
    /// Tek klasörün kaydı.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn folder_record(&self, id: FolderId) -> DomainResult<Option<FolderRecord>> {
        let row = sqlx::query("SELECT id, account_id, parent_id, remote_id, name, role FROM folders WHERE id = ?")
            .bind(id.as_uuid())
            .fetch_optional(self.pool())
            .await
            .map_err(db_err("klasör"))?;
        row.map(|row| {
            Ok(FolderRecord {
                id: FolderId::from_uuid(get(&row, "id")?),
                account_id: AccountId::from_uuid(get(&row, "account_id")?),
                parent_id: get::<Option<uuid::Uuid>>(&row, "parent_id")?.map(FolderId::from_uuid),
                remote_id: get(&row, "remote_id")?,
                name: get(&row, "name")?,
                role: get_enum(&row, "role")?,
            })
        })
        .transpose()
    }

    /// Klasör ve tüm alt klasörleri (önce klasörün kendisi, sonra derinlik sırasıyla).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn folder_subtree(&self, id: FolderId) -> DomainResult<Vec<FolderRecord>> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "WITH RECURSIVE sub(id, depth) AS (SELECT ?1, 0 UNION ALL                  SELECT f.id, s.depth + 1 FROM folders f JOIN sub s ON f.parent_id = s.id WHERE s.depth < 64)              SELECT id FROM sub ORDER BY depth",
        )
        .bind(id.as_uuid())
        .fetch_all(self.pool())
        .await
        .map_err(db_err("alt klasörler"))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(record) = self.folder_record(FolderId::from_uuid(id)).await? {
                out.push(record);
            }
        }
        Ok(out)
    }

    /// Klasördeki tüm iletiler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn messages_in_folder(&self, folder_id: FolderId) -> DomainResult<Vec<MessageId>> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM messages WHERE folder_id = ?")
            .bind(folder_id.as_uuid())
            .fetch_all(self.pool())
            .await
            .map_err(db_err("klasör iletileri"))?;
        Ok(ids.into_iter().map(MessageId::from_uuid).collect())
    }

    /// Klasördeki okunmamış iletiler ("tümünü okundu işaretle" için).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn unread_in_folder(&self, folder_id: FolderId) -> DomainResult<Vec<MessageId>> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM messages WHERE folder_id = ? AND is_read = 0")
            .bind(folder_id.as_uuid())
            .fetch_all(self.pool())
            .await
            .map_err(db_err("okunmamış iletiler"))?;
        Ok(ids.into_iter().map(MessageId::from_uuid).collect())
    }

    /// Önizlemesinde U+FFFD ("�") bulunan ve ham iletisi saklı iletiler
    /// (kimliğe göre, `after`'dan sonra). Karakter seti onarımı için.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn messages_with_broken_snippet(
        &self,
        after: Option<MessageId>,
        limit: u32,
    ) -> DomainResult<Vec<(MessageId, rustlook_core::model::BlobHash)>> {
        let rows: Vec<(uuid::Uuid, Vec<u8>)> = sqlx::query_as(
            "SELECT id, raw_blob_hash FROM messages WHERE raw_blob_hash IS NOT NULL \
             AND instr(snippet, char(65533)) > 0 AND id > ? ORDER BY id LIMIT ?",
        )
        .bind(after.map_or(uuid::Uuid::nil(), |id| id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(self.pool())
        .await
        .map_err(db_err("bozuk önizlemeli iletiler"))?;
        rows.into_iter()
            .map(|(id, hash)| Ok((MessageId::from_uuid(id), rustlook_core::model::BlobHash::from_slice(&hash)?)))
            .collect()
    }

    /// İletinin ekleri (MIME sırasıyla).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn attachments(&self, message_id: MessageId) -> DomainResult<Vec<AttachmentInfo>> {
        let rows = sqlx::query(
            "SELECT id, filename, content_type, content_id, disposition, size_bytes, blob_hash
             FROM attachments WHERE message_id = ? ORDER BY mime_part_path",
        )
        .bind(message_id.as_uuid())
        .fetch_all(self.pool())
        .await
        .map_err(db_err("ekler"))?;
        rows.iter()
            .map(|row| {
                let disposition: String = get(row, "disposition")?;
                Ok(AttachmentInfo {
                    id: rustlook_core::ids::AttachmentId::from_uuid(get(row, "id")?),
                    filename: get(row, "filename")?,
                    content_type: get(row, "content_type")?,
                    content_id: get(row, "content_id")?,
                    inline: disposition == "inline",
                    size_bytes: u64::try_from(get::<i64>(row, "size_bytes")?).unwrap_or(0),
                    blob: get::<Option<Vec<u8>>>(row, "blob_hash")?.map(|b| BlobHash::from_slice(&b)).transpose()?,
                })
            })
            .collect()
    }
}

/// İletinin adres satırları (yanıtla / tümünü yanıtla için).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecipients {
    /// Gönderen.
    pub from: Vec<rustlook_core::model::EmailAddress>,
    /// Yanıt adresi.
    pub reply_to: Vec<rustlook_core::model::EmailAddress>,
    /// Kime.
    pub to: Vec<rustlook_core::model::EmailAddress>,
    /// Bilgi.
    pub cc: Vec<rustlook_core::model::EmailAddress>,
}

impl ReadPool {
    /// İletinin From / Reply-To / To / Cc satırları.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn message_recipients(&self, message_id: MessageId) -> DomainResult<MessageRecipients> {
        let rows = sqlx::query(
            "SELECT kind, display_name, address FROM message_recipients
             WHERE message_id = ? AND kind IN ('from', 'reply_to', 'to', 'cc') ORDER BY kind, position",
        )
        .bind(message_id.as_uuid())
        .fetch_all(self.pool())
        .await
        .map_err(db_err("ileti alıcıları"))?;
        let mut out = MessageRecipients::default();
        for row in &rows {
            let kind: String = get(row, "kind")?;
            let address = rustlook_core::model::EmailAddress { name: get(row, "display_name")?, address: get(row, "address")? };
            match kind.as_str() {
                "from" => out.from.push(address),
                "reply_to" => out.reply_to.push(address),
                "to" => out.to.push(address),
                _ => out.cc.push(address),
            }
        }
        Ok(out)
    }
}
