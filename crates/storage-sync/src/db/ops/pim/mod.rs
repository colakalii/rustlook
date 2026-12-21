//! Takvim, kişi, görev, not ve hatırlatıcı yazma işlemleri.
//!
//! Her kayıt kimliğiyle “kaydet” (ekle veya değiştir) olarak yazılır; alt
//! tablolar (katılımcılar, tekrar tarihleri, e-postalar, telefonlar,
//! kategoriler) aynı savepoint içinde baştan yazılır. Güncellemeler `revision`
//! sütununu artırır; arama tetikleyicileri buna bakarak belgeyi yeniden
//! indekslemeye işaretler.

pub(super) mod calendar;
pub(super) mod contacts;
pub(super) mod groups;
pub(super) mod notes;
pub(super) mod reminders;
pub(super) mod tasks;

use crate::error::db_err;
use rustlook_core::ids::{AccountId, CategoryId};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

/// Karşılaştırma için e-posta adresi: `mailto:` öneki atılır, küçük harfe çevrilir.
pub(super) fn normalize_address(address: &str) -> String {
    let trimmed = address.trim();
    let bare = match trimmed.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("mailto:") => trimmed.get(7..).unwrap_or_default(),
        _ => trimmed,
    };
    bare.trim().to_lowercase()
}

/// Boş olmayan, kırpılmış metin.
fn required(value: &str, what: &'static str) -> DomainResult<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(DomainError::Validation(format!("{what} boş olamaz")));
    }
    Ok(value.to_owned())
}

/// Kategorileri hesabın kategorileriyle sınırlayarak bağlama tablosuna yazar.
async fn link_categories(
    conn: &mut SqliteConnection,
    table_sql: &'static str,
    owner: uuid::Uuid,
    account: AccountId,
    categories: &[CategoryId],
) -> DomainResult<()> {
    for category in categories {
        sqlx::query(sqlx::AssertSqlSafe(table_sql))
            .bind(owner)
            .bind(category.as_uuid())
            .bind(account.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err("kategori bağlama"))?;
    }
    Ok(())
}

fn dirty(account_id: Option<AccountId>) -> SystemEvent {
    SystemEvent::SearchDocumentsDirty { account_id }
}

fn position(index: usize) -> i64 {
    i64::try_from(index).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::normalize_address;

    #[test]
    fn addresses_are_normalized() {
        assert_eq!(normalize_address(" MAILTO:Deniz@Ornek.COM "), "deniz@ornek.com");
        assert_eq!(normalize_address("ayse@firma.com"), "ayse@firma.com");
        assert_eq!(normalize_address("mailto:"), "");
    }
}
