//! Adres defteri ve kişi işlemleri.

use super::{dirty, normalize_address, position, required};
use crate::db::ops::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::{AccountId, AddressBookId, ContactId};
use rustlook_core::model::{ContactRecord, NewAddressBook};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

async fn book_account(conn: &mut SqliteConnection, id: AddressBookId) -> DomainResult<AccountId> {
    let account: Option<uuid::Uuid> = sqlx::query_scalar("SELECT account_id FROM address_books WHERE id = ?")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("adres defteri hesabı"))?;
    account
        .map(AccountId::from_uuid)
        .ok_or_else(|| DomainError::NotFound { entity: "address_book", id: id.to_string() })
}

pub(in crate::db::ops) async fn upsert_address_book(
    conn: &mut SqliteConnection,
    book: &NewAddressBook,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let name = required(&book.name, "adres defteri adı")?;
    let result = sqlx::query(
        "INSERT INTO address_books (id, account_id, remote_id, name, is_default, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6) \
         ON CONFLICT (id) DO UPDATE SET remote_id = excluded.remote_id, name = excluded.name, \
             is_default = excluded.is_default, revision = address_books.revision + 1, updated_at = excluded.updated_at \
         WHERE address_books.account_id = excluded.account_id",
    )
    .bind(book.id.as_uuid())
    .bind(book.account_id.as_uuid())
    .bind(book.remote_id.as_deref())
    .bind(name)
    .bind(book.is_default)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("adres defteri kaydetme"))?;
    if result.rows_affected() == 0 {
        return Err(DomainError::Validation("adres defteri başka bir hesaba ait".into()));
    }
    Ok(Applied::new(WriteOutcome::Done, vec![SystemEvent::ContactsChanged { address_book_id: book.id }]))
}

pub(in crate::db::ops) async fn save_contact(
    conn: &mut SqliteConnection,
    contact: &ContactRecord,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let display_name = required(&contact.display_name, "kişi adı")?;
    let account = book_account(conn, contact.address_book_id).await?;
    let id = contact.id.as_uuid();
    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO contacts (id, address_book_id, remote_id, vcard_uid, display_name, given_name, family_name, \
             company, job_title, birthday, notes, photo_blob_hash, vcard_blob_hash, etag, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15) \
         ON CONFLICT (id) DO UPDATE SET address_book_id = excluded.address_book_id, remote_id = excluded.remote_id, \
             vcard_uid = excluded.vcard_uid, display_name = excluded.display_name, \
             given_name = excluded.given_name, family_name = excluded.family_name, company = excluded.company, \
             job_title = excluded.job_title, birthday = excluded.birthday, notes = excluded.notes, \
             photo_blob_hash = excluded.photo_blob_hash, \
             vcard_blob_hash = COALESCE(excluded.vcard_blob_hash, contacts.vcard_blob_hash), \
             etag = excluded.etag, revision = contacts.revision + 1, updated_at = excluded.updated_at \
         RETURNING revision",
    )
    .bind(id)
    .bind(contact.address_book_id.as_uuid())
    .bind(contact.remote_id.as_deref())
    .bind(contact.vcard_uid.as_deref())
    .bind(display_name)
    .bind(contact.given_name.as_deref())
    .bind(contact.family_name.as_deref())
    .bind(contact.company.as_deref())
    .bind(contact.job_title.as_deref())
    .bind(contact.birthday.as_deref())
    .bind(contact.notes.as_deref())
    .bind(contact.photo_blob.as_ref().map(|h| h.as_bytes().to_vec()))
    .bind(contact.vcard_blob.as_ref().map(|h| h.as_bytes().to_vec()))
    .bind(contact.etag.as_deref())
    .bind(ctx.now)
    .fetch_one(&mut *conn)
    .await
    .map_err(db_err("kişi kaydetme"))?;

    for sql in ["DELETE FROM contact_emails WHERE contact_id = ?", "DELETE FROM contact_phones WHERE contact_id = ?"] {
        sqlx::query(sql).bind(id).execute(&mut *conn).await.map_err(db_err("kişi ayrıntıları silme"))?;
    }
    for email in &contact.emails {
        let normalized = normalize_address(&email.address);
        if normalized.is_empty() {
            continue;
        }
        sqlx::query(
            "INSERT INTO contact_emails (contact_id, address_normalized, address, label, is_primary) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT (contact_id, address_normalized) DO NOTHING",
        )
        .bind(id)
        .bind(normalized)
        .bind(email.address.trim())
        .bind(email.label.as_deref())
        .bind(email.is_primary)
        .execute(&mut *conn)
        .await
        .map_err(db_err("kişi e-postası"))?;
    }
    for (index, phone) in contact.phones.iter().filter(|p| !p.number.trim().is_empty()).enumerate() {
        sqlx::query("INSERT INTO contact_phones (contact_id, position, number, label) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind(position(index))
            .bind(phone.number.trim())
            .bind(phone.label.as_deref())
            .execute(&mut *conn)
            .await
            .map_err(db_err("kişi telefonu"))?;
    }
    Ok(Applied::new(
        WriteOutcome::Count(u64::try_from(revision).unwrap_or(0)),
        vec![SystemEvent::ContactsChanged { address_book_id: contact.address_book_id }, dirty(Some(account))],
    ))
}

pub(in crate::db::ops) async fn delete_contact(conn: &mut SqliteConnection, id: ContactId) -> DomainResult<Applied> {
    let book: Option<uuid::Uuid> = sqlx::query_scalar("DELETE FROM contacts WHERE id = ? RETURNING address_book_id")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("kişi silme"))?;
    let Some(book) = book.map(AddressBookId::from_uuid) else {
        return Ok(Applied::new(WriteOutcome::Count(0), Vec::new()));
    };
    let account = book_account(conn, book).await?;
    Ok(Applied::new(
        WriteOutcome::Count(1),
        vec![SystemEvent::ContactsChanged { address_book_id: book }, dirty(Some(account))],
    ))
}
