//! Satır ↔ domain tipi dönüşüm yardımcıları.

use crate::error::db_err;
use rustlook_core::model::{EmailAddress, MessageFlags};
use rustlook_core::{DomainError, DomainResult};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;
use std::str::FromStr;

/// Kolonu okur, hatayı bağlamla çevirir.
pub(crate) fn get<'r, T>(row: &'r SqliteRow, column: &'static str) -> DomainResult<T>
where
    T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    row.try_get(column).map_err(db_err(column))
}

/// `TEXT` kolonunu `str_enum` tipine çevirir.
pub(crate) fn get_enum<T>(row: &SqliteRow, column: &'static str) -> DomainResult<T>
where
    T: FromStr<Err = DomainError>,
{
    let text: String = get(row, column)?;
    text.parse()
}

/// `INTEGER` 0/1 → `bool`.
pub(crate) fn get_bool(row: &SqliteRow, column: &'static str) -> DomainResult<bool> {
    let value: i64 = get(row, column)?;
    Ok(value != 0)
}

/// Bayrak kolonlarını okur.
pub(crate) fn get_flags(row: &SqliteRow) -> DomainResult<MessageFlags> {
    Ok(MessageFlags {
        read: get_bool(row, "is_read")?,
        flagged: get_bool(row, "is_flagged")?,
        answered: get_bool(row, "is_answered")?,
        forwarded: get_bool(row, "is_forwarded")?,
        draft: get_bool(row, "is_draft")?,
    })
}

/// `from_name`/`from_address` kolonlarını okur.
pub(crate) fn get_from(row: &SqliteRow) -> DomainResult<Option<EmailAddress>> {
    let address: Option<String> = get(row, "from_address")?;
    let name: Option<String> = get(row, "from_name")?;
    Ok(address.map(|address| EmailAddress { name, address }))
}

/// `u64` → SQLite `INTEGER` (i64), taşma bütünlük hatasıdır.
pub(crate) fn to_i64(value: u64, what: &'static str) -> DomainResult<i64> {
    i64::try_from(value).map_err(|_| DomainError::Validation(format!("{what} i64 aralığını aşıyor")))
}
