//! Kişi grubu (dağıtım listesi) işlemleri.

use super::{normalize_address, position, required};
use crate::db::ops::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::{AddressBookId, ContactGroupId};
use rustlook_core::model::ContactGroup;
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

/// Bir gruptaki en fazla üye.
const MAX_MEMBERS: usize = 5_000;

pub(in crate::db::ops) async fn save_group(conn: &mut SqliteConnection, group: &ContactGroup, ctx: &OpContext) -> DomainResult<Applied> {
    let name = required(&group.name, "grup adı")?;
    if group.members.len() > MAX_MEMBERS {
        return Err(DomainError::Validation(format!("grupta en fazla {MAX_MEMBERS} üye olabilir")));
    }
    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO contact_groups (id, address_book_id, remote_id, name, notes, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6) \
         ON CONFLICT (id) DO UPDATE SET address_book_id = excluded.address_book_id, remote_id = excluded.remote_id, \
             name = excluded.name, notes = excluded.notes, revision = contact_groups.revision + 1, \
             updated_at = excluded.updated_at \
         RETURNING revision",
    )
    .bind(group.id.as_uuid())
    .bind(group.address_book_id.as_uuid())
    .bind(group.remote_id.as_deref())
    .bind(name)
    .bind(group.notes.as_deref())
    .bind(ctx.now)
    .fetch_one(&mut *conn)
    .await
    .map_err(db_err("grup kaydetme"))?;
    sqlx::query("DELETE FROM contact_group_members WHERE group_id = ?")
        .bind(group.id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("grup üyeleri"))?;
    for (index, member) in group.members.iter().enumerate() {
        let address = member.address.trim();
        if address.is_empty() {
            return Err(DomainError::Validation("grup üyesinin adresi boş".into()));
        }
        sqlx::query(
            "INSERT INTO contact_group_members (group_id, position, contact_id, display_name, address, address_normalized) \
             VALUES (?1, ?2, (SELECT id FROM contacts WHERE id = ?3), ?4, ?5, ?6)",
        )
        .bind(group.id.as_uuid())
        .bind(position(index))
        .bind(member.contact_id.map(|c| c.as_uuid()))
        .bind(member.display_name.as_deref())
        .bind(address)
        .bind(normalize_address(address))
        .execute(&mut *conn)
        .await
        .map_err(db_err("grup üyesi"))?;
    }
    Ok(Applied::new(
        WriteOutcome::Count(u64::try_from(revision).unwrap_or(0)),
        vec![SystemEvent::ContactsChanged { address_book_id: group.address_book_id }],
    ))
}

pub(in crate::db::ops) async fn delete_group(conn: &mut SqliteConnection, id: ContactGroupId) -> DomainResult<Applied> {
    let book: Option<uuid::Uuid> = sqlx::query_scalar("DELETE FROM contact_groups WHERE id = ? RETURNING address_book_id")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("grup silme"))?;
    Ok(match book {
        Some(book) => Applied::new(WriteOutcome::Count(1), vec![SystemEvent::ContactsChanged { address_book_id: AddressBookId::from_uuid(book) }]),
        None => Applied::new(WriteOutcome::Count(0), Vec::new()),
    })
}
