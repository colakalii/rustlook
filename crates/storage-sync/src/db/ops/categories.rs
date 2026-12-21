//! Kategori işlemleri (içe aktarma ve uygulama katmanı için).

use super::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::{AccountId, CategoryId, MessageId};
use rustlook_core::{DomainError, DomainResult};
use sqlx::SqliteConnection;

/// Adı verilen kategorileri hesapta bulur, yoksa verilen renkle oluşturur;
/// kimlikleri girdi sırasıyla döndürür. Ad karşılaştırması büyük/küçük harfe duyarlıdır
/// (Outlook gibi), baştaki/sondaki boşluk atılır.
pub(super) async fn ensure(conn: &mut SqliteConnection, account: AccountId, names: &[(String, String)], _ctx: &OpContext) -> DomainResult<Applied> {
    let mut ids = Vec::with_capacity(names.len());
    for (name, color) in names {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 255 {
            return Err(DomainError::Validation("kategori adı 1–255 karakter olmalı".into()));
        }
        let id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO categories (id, account_id, name, color) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (account_id, name) DO UPDATE SET name = excluded.name RETURNING id",
        )
        .bind(CategoryId::new().as_uuid())
        .bind(account.as_uuid())
        .bind(name)
        .bind(color)
        .fetch_one(&mut *conn)
        .await
        .map_err(db_err("kategori"))?;
        ids.push(id);
    }
    Ok(Applied::new(WriteOutcome::Ids(ids), Vec::new()))
}

/// İletilere kategori ekler (var olanlar korunur); eklenen bağ sayısını döndürür.
/// Kategori iletinin hesabına ait değilse atlanır.
pub(super) async fn add_to_messages(conn: &mut SqliteConnection, messages: &[MessageId], categories: &[CategoryId]) -> DomainResult<Applied> {
    let mut added = 0_u64;
    for message in messages {
        for category in categories {
            let result = sqlx::query(
                "INSERT OR IGNORE INTO message_categories (message_id, category_id) \
                 SELECT m.id, c.id FROM messages m JOIN categories c ON c.account_id = m.account_id \
                 WHERE m.id = ?1 AND c.id = ?2",
            )
            .bind(message.as_uuid())
            .bind(category.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err("ileti kategorisi"))?;
            added += result.rows_affected();
        }
    }
    Ok(Applied::new(WriteOutcome::Count(added), Vec::new()))
}
