//! POP3 UIDL defteri işlemleri.
//!
//! E-posta ekleme ve UIDL kaydı aynı savepoint'te yapılır: ya ikisi birden
//! kalıcı olur ya hiçbiri. Böylece çökme sonrası ileti ne kaybolur ne de iki
//! kez indirilir.

use super::{Applied, OpContext, WriteOutcome, mail};
use crate::error::{db_err, json_err};
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::NewMessage;
use rustlook_core::{DomainError, DomainResult};
use sqlx::SqliteConnection;

/// RFC 1939: UIDL 1-70 karakter, yazdırılabilir ASCII (0x21-0x7E).
fn validate_uidl(uidl: &str) -> DomainResult<()> {
    let valid = (1..=70).contains(&uidl.len()) && uidl.bytes().all(|b| (0x21..=0x7E).contains(&b));
    if valid {
        Ok(())
    } else {
        Err(DomainError::Validation(format!("geçersiz POP3 UIDL: {uidl:?}")))
    }
}

/// E-postaları uygular ve UIDL'lerini deftere yazar.
pub(super) async fn ingest(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    folder_id: FolderId,
    messages: Vec<(String, NewMessage)>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    for (uidl, _) in &messages {
        validate_uidl(uidl)?;
    }
    let (uidls, messages): (Vec<String>, Vec<NewMessage>) = messages.into_iter().unzip();
    let applied = mail::ingest(conn, account_id, folder_id, messages, ctx).await?;
    let WriteOutcome::Messages(ids) = &applied.outcome else {
        return Err(DomainError::Integrity("e-posta ekleme beklenmeyen sonuç döndürdü".into()));
    };
    for (uidl, id) in uidls.iter().zip(ids) {
        sqlx::query(
            "INSERT INTO pop3_uidls (account_id, uidl, message_id, first_seen_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (account_id, uidl) DO UPDATE SET message_id = excluded.message_id",
        )
        .bind(account_id.as_uuid())
        .bind(uidl)
        .bind(id.as_uuid())
        .bind(ctx.now)
        .execute(&mut *conn)
        .await
        .map_err(db_err("UIDL kaydı"))?;
    }
    Ok(applied)
}

/// Sunucunun artık listelemediği UIDL'leri defterden çıkarır.
pub(super) async fn forget(conn: &mut SqliteConnection, account_id: AccountId, uidls: &[String]) -> DomainResult<Applied> {
    if uidls.is_empty() {
        return Ok(Applied::new(WriteOutcome::Count(0), Vec::new()));
    }
    let json = serde_json::to_string(uidls).map_err(json_err("UIDL listesi"))?;
    let result = sqlx::query("DELETE FROM pop3_uidls WHERE account_id = ? AND uidl IN (SELECT value FROM json_each(?))")
        .bind(account_id.as_uuid())
        .bind(json)
        .execute(&mut *conn)
        .await
        .map_err(db_err("UIDL silme"))?;
    Ok(Applied::new(WriteOutcome::Count(result.rows_affected()), Vec::new()))
}
