//! İçe aktarma defteri okumaları (sürdürme ve ilerleme).

use super::codec::{get, get_enum};
use super::read_pool::ReadPool;
use crate::error::db_err;
use rustlook_core::ids::{AccountId, ImportRunId};
use rustlook_core::model::ImportRun;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashSet;

fn count(value: i64, what: &'static str) -> DomainResult<u64> {
    u64::try_from(value).map_err(|_| DomainError::Integrity(format!("{what} negatif: {value}")))
}

impl ReadPool {
    /// İçe aktarma çalıştırması.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn import_run(&self, id: ImportRunId) -> DomainResult<Option<ImportRun>> {
        let row = sqlx::query(
            "SELECT id, account_id, source_kind, source_fingerprint, source_name, state, items_total, items_imported, \
             items_skipped, warnings, last_error FROM import_runs WHERE id = ?",
        )
        .bind(id.as_uuid())
        .fetch_optional(self.pool())
        .await
        .map_err(db_err("içe aktarma çalıştırması"))?;
        row.map(|row| {
            Ok(ImportRun {
                id: ImportRunId::from_uuid(get(&row, "id")?),
                account_id: AccountId::from_uuid(get(&row, "account_id")?),
                source_kind: get_enum(&row, "source_kind")?,
                source_fingerprint: get(&row, "source_fingerprint")?,
                source_name: get(&row, "source_name")?,
                state: get_enum(&row, "state")?,
                items_total: count(get(&row, "items_total")?, "items_total")?,
                items_imported: count(get(&row, "items_imported")?, "items_imported")?,
                items_skipped: count(get(&row, "items_skipped")?, "items_skipped")?,
                warnings: count(get(&row, "warnings")?, "warnings")?,
                last_error: get(&row, "last_error")?,
            })
        })
        .transpose()
    }

    /// Çalıştırmada daha önce aktarılmış (veya atlanmış) kaynak anahtarları.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn imported_keys(&self, run_id: ImportRunId) -> DomainResult<HashSet<String>> {
        let keys: Vec<String> = sqlx::query_scalar("SELECT item_key FROM import_items WHERE run_id = ?")
            .bind(run_id.as_uuid())
            .fetch_all(self.pool())
            .await
            .map_err(db_err("içe aktarılmış anahtarlar"))?;
        Ok(keys.into_iter().collect())
    }
}
