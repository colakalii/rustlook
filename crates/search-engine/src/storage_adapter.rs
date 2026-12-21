//! `storage-sync` üzerinde üretim uygulamaları: [`SearchSource`],
//! [`MessageStateSource`] ve [`ExtractionStore`] doğrudan [`Storage`] için
//! uygulanır. Okumalar okuma havuzundan, yazmalar tek yazıcı aktörden geçer.

use crate::document::{DocKind, ItemDocument, MessageDocument};
use crate::extract::{ExtractionResult, ExtractionStore, PendingExtraction};
use crate::ports::{BodySource, DocRef, IndexMark, LoadedMessage, PendingDoc, SearchSource};
use crate::state::{MessageState, MessageStateSource};
use rustlook_core::ids::{AccountId, AttachmentId, FolderId, MessageId};
use rustlook_core::model::BlobHash;
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;
use std::collections::HashMap;
use std::sync::Arc;
use storage_sync::Storage;
use storage_sync::db::ops::{SearchIndexMark, TextExtraction};
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

/// `IN (...)` sorgularında parti boyutu (SQLite parametre sınırının altında).
const IN_CHUNK: usize = 500;

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> DomainError {
    move |e| DomainError::Storage { context, message: e.to_string(), transient: false }
}

fn col<'r, T>(row: &'r SqliteRow, name: &'static str) -> DomainResult<T>
where
    T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    row.try_get(name).map_err(db(name))
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

fn kind_of(text: &str) -> Option<DocKind> {
    DocKind::parse(text)
}

async fn open(storage: &Storage, hash: &[u8]) -> DomainResult<BoxedAsyncRead> {
    let reader = storage.blobs().open_reader(&BlobHash::from_slice(hash)?).await?;
    Ok(Box::pin(reader))
}

#[async_trait::async_trait]
impl SearchSource for Storage {
    async fn accounts_with_work(&self) -> DomainResult<Vec<AccountId>> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT COALESCE(account_id, ?) FROM search_documents \
              WHERE state IN ('pending', 'deleted') ORDER BY 1",
        )
        .bind(uuid::Uuid::nil())
        .fetch_all(self.read().pool())
        .await
        .map_err(db("arama işi olan hesaplar"))?;
        Ok(ids.into_iter().map(AccountId::from_uuid).collect())
    }

    async fn pending(&self, account_id: AccountId, limit: u32) -> DomainResult<Vec<PendingDoc>> {
        let rows = sqlx::query(
            "SELECT doc_kind, entity_id, source_rev, state FROM search_documents \
              WHERE (account_id = ?1 OR (account_id IS NULL AND ?1 = ?3)) AND state IN ('pending', 'deleted') \
              ORDER BY updated_at LIMIT ?2",
        )
        .bind(account_id.as_uuid())
        .bind(i64::from(limit))
        .bind(uuid::Uuid::nil())
        .fetch_all(self.read().pool())
        .await
        .map_err(db("bekleyen arama satırları"))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(kind) = kind_of(&col::<String>(&row, "doc_kind")?) else { continue };
            out.push(PendingDoc {
                doc: DocRef { kind, id: col(&row, "entity_id")? },
                source_rev: col(&row, "source_rev")?,
                deleted: col::<String>(&row, "state")? == "deleted",
            });
        }
        Ok(out)
    }

    async fn load_message(&self, doc: DocRef) -> DomainResult<Option<LoadedMessage>> {
        let pool = self.read().pool();
        let message_uuid: uuid::Uuid = match doc.kind {
            DocKind::Message => doc.id,
            DocKind::Event | DocKind::Contact | DocKind::Task | DocKind::Note => return Ok(None),
            DocKind::Attachment => {
                let parent: Option<uuid::Uuid> = sqlx::query_scalar("SELECT message_id FROM attachments WHERE id = ?")
                    .bind(doc.id)
                    .fetch_optional(pool)
                    .await
                    .map_err(db("ekin e-postası"))?;
                match parent {
                    Some(id) => id,
                    None => return Ok(None),
                }
            }
        };
        let Some(row) = sqlx::query(
            "SELECT subject, from_name, from_address, received_at, size_bytes, has_attachments, \
                    body_text_blob_hash, body_html_blob_hash FROM messages WHERE id = ?",
        )
        .bind(message_uuid)
        .fetch_optional(pool)
        .await
        .map_err(db("arama için e-posta"))?
        else {
            return Ok(None);
        };

        let named = |name: Option<String>, address: String| match name.filter(|n| !n.trim().is_empty()) {
            Some(name) => format!("{name} <{address}>"),
            None => address,
        };
        let mut fields = MessageDocument {
            subject: col(&row, "subject")?,
            date_ms: col(&row, "received_at")?,
            size_bytes: u64::try_from(col::<i64>(&row, "size_bytes")?).unwrap_or(0),
            has_attachments: col::<i64>(&row, "has_attachments")? != 0,
            ..MessageDocument::default()
        };
        if let Some(address) = col::<Option<String>>(&row, "from_address")? {
            fields.from = named(col(&row, "from_name")?, address);
        }
        let recipients = sqlx::query(
            "SELECT kind, display_name, address FROM message_recipients \
              WHERE message_id = ? AND kind IN ('to', 'cc', 'bcc') ORDER BY kind, position",
        )
        .bind(message_uuid)
        .fetch_all(pool)
        .await
        .map_err(db("arama için alıcılar"))?;
        for r in recipients {
            let text = named(col(&r, "display_name")?, col(&r, "address")?);
            if col::<String>(&r, "kind")? == "to" {
                fields.to.push(text);
            } else {
                fields.cc.push(text);
            }
        }

        let attachments = sqlx::query(
            "SELECT filename, text_blob_hash, text_extract_state FROM attachments \
              WHERE message_id = ? ORDER BY mime_part_path",
        )
        .bind(message_uuid)
        .fetch_all(pool)
        .await
        .map_err(db("arama için ekler"))?;
        let mut attachment_texts = Vec::new();
        for a in attachments {
            if let Some(name) = col::<Option<String>>(&a, "filename")? {
                fields.attachment_names.push(name);
            }
            let text: Option<Vec<u8>> = col(&a, "text_blob_hash")?;
            if let (Some(hash), "done") = (text, col::<String>(&a, "text_extract_state")?.as_str()) {
                attachment_texts.push(open(self, &hash).await?);
            }
        }

        let text: Option<Vec<u8>> = col(&row, "body_text_blob_hash")?;
        let html: Option<Vec<u8>> = col(&row, "body_html_blob_hash")?;
        let body = match (text, html) {
            (Some(hash), _) => BodySource::Text(open(self, &hash).await?),
            (None, Some(hash)) => BodySource::Html(open(self, &hash).await?),
            (None, None) => BodySource::None,
        };
        Ok(Some(LoadedMessage { message_id: MessageId::from_uuid(message_uuid), fields, body, attachment_texts }))
    }

    async fn load_item(&self, doc: DocRef) -> DomainResult<Option<ItemDocument>> {
        crate::item_loader::load(self, doc).await
    }

    async fn mark_indexed(&self, marks: Vec<IndexMark>) -> DomainResult<()> {
        let marks = marks
            .into_iter()
            .map(|m| SearchIndexMark {
                doc_kind: m.doc.kind.as_str().to_owned(),
                entity_id: m.doc.id,
                source_rev: m.source_rev,
                opstamp: m.opstamp,
                removed: m.removed,
            })
            .collect();
        self.writer().mark_search_indexed(marks).await.map(|_| ())
    }

    async fn mark_failed(&self, doc: DocRef, _error: String) -> DomainResult<()> {
        self.writer().mark_search_failed(doc.kind.as_str().to_owned(), doc.id).await.map(|_| ())
    }

    async fn reset_account(&self, account_id: AccountId) -> DomainResult<()> {
        self.writer().reset_search_account(account_id).await.map(|_| ())
    }
}

#[async_trait::async_trait]
impl MessageStateSource for Storage {
    async fn states(&self, ids: &[MessageId]) -> DomainResult<HashMap<MessageId, MessageState>> {
        let pool = self.read().pool();
        let mut out = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(IN_CHUNK) {
            let sql = format!(
                "SELECT m.id, m.account_id, m.folder_id, f.role, f.name, m.is_read, m.is_flagged, m.is_answered, m.is_draft \
                   FROM messages m JOIN folders f ON f.id = m.folder_id \
                  WHERE m.is_pending_delete = 0 AND m.id IN ({})",
                placeholders(chunk.len())
            );
            // Yalnız `?` yer tutucuları birleştirilir; değerler bağlanır.
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_uuid());
            }
            for row in query.fetch_all(pool).await.map_err(db("arama durumları"))? {
                let role: String = col(&row, "role")?;
                out.insert(
                    MessageId::from_uuid(col(&row, "id")?),
                    MessageState {
                        account_id: AccountId::from_uuid(col(&row, "account_id")?),
                        folder_id: FolderId::from_uuid(col(&row, "folder_id")?),
                        folder_role: (role != "custom").then_some(role),
                        folder_name: col(&row, "name")?,
                        read: col::<i64>(&row, "is_read")? != 0,
                        flagged: col::<i64>(&row, "is_flagged")? != 0,
                        answered: col::<i64>(&row, "is_answered")? != 0,
                        draft: col::<i64>(&row, "is_draft")? != 0,
                        categories: Vec::new(),
                    },
                );
            }
            let sql = format!(
                "SELECT mc.message_id, c.name FROM message_categories mc JOIN categories c ON c.id = mc.category_id \
                  WHERE mc.message_id IN ({})",
                placeholders(chunk.len())
            );
            // Yalnız `?` yer tutucuları birleştirilir; değerler bağlanır.
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_uuid());
            }
            for row in query.fetch_all(pool).await.map_err(db("arama kategorileri"))? {
                if let Some(state) = out.get_mut(&MessageId::from_uuid(col(&row, "message_id")?)) {
                    state.categories.push(col(&row, "name")?);
                }
            }
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ExtractionStore for Storage {
    async fn pending_extractions(&self, limit: u32) -> DomainResult<Vec<PendingExtraction>> {
        let rows = sqlx::query(
            "SELECT id, content_type, filename, blob_hash, size_bytes FROM attachments \
              WHERE text_extract_state IN ('none', 'pending') AND blob_hash IS NOT NULL LIMIT ?",
        )
        .bind(i64::from(limit))
        .fetch_all(self.read().pool())
        .await
        .map_err(db("metni çıkarılacak ekler"))?;
        rows.iter()
            .map(|row| {
                Ok(PendingExtraction {
                    attachment_id: AttachmentId::from_uuid(col(row, "id")?),
                    content_type: col(row, "content_type")?,
                    filename: col(row, "filename")?,
                    blob: BlobHash::from_slice(&col::<Vec<u8>>(row, "blob_hash")?)?,
                    size_bytes: u64::try_from(col::<i64>(row, "size_bytes")?).unwrap_or(0),
                })
            })
            .collect()
    }

    async fn open_blob(&self, hash: BlobHash) -> DomainResult<BoxedAsyncRead> {
        open(self, hash.as_bytes()).await
    }

    async fn store_text(&self, text: String) -> DomainResult<BlobHash> {
        Ok(self.store_blob(std::io::Cursor::new(text.into_bytes())).await?.hash)
    }

    async fn complete_extraction(&self, attachment_id: AttachmentId, result: ExtractionResult) -> DomainResult<()> {
        let result = match result {
            ExtractionResult::Done(hash) => TextExtraction::Done(hash),
            ExtractionResult::Unsupported => TextExtraction::Unsupported,
            ExtractionResult::Failed(_) => TextExtraction::Failed,
        };
        self.writer().complete_text_extraction(attachment_id, result).await
    }
}

/// Depo olaylarını arka plan işçilerinin uyandırma bildirimlerine bağlar:
/// yeni/değişen e-postalar indeksleyiciyi ve çıkarım işçisini uyandırır.
pub async fn wake_on_events(
    mut events: broadcast::Receiver<SystemEvent>,
    indexer: Arc<Notify>,
    extraction: Arc<Notify>,
    cancel: CancellationToken,
) {
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            event = events.recv() => event,
        };
        match event {
            Ok(SystemEvent::MessagesIngested { .. }) => {
                extraction.notify_one();
                indexer.notify_one();
            }
            Ok(SystemEvent::SearchDocumentsDirty { .. } | SystemEvent::FolderChanged { .. }) => indexer.notify_one(),
            Ok(_) => {}
            // Kaçırılan olay veri kaybı değildir: SQLite doğruluk kaynağıdır, bir tur yeter.
            Err(broadcast::error::RecvError::Lagged(_)) => {
                extraction.notify_one();
                indexer.notify_one();
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}
