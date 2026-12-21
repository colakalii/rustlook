//! `sqlx` ve G/Ç hatalarının [`DomainError`]'a çevrilmesi.

use rustlook_core::DomainError;

/// `sqlx::Error`'u bağlamıyla birlikte domain hatasına çevirir.
///
/// * `SQLITE_BUSY`/`SQLITE_LOCKED` → geçici depolama hatası (yeniden denenebilir),
/// * eşsizlik ihlali → [`DomainError::Conflict`],
/// * FK/CHECK ihlali → [`DomainError::Integrity`],
/// * `RowNotFound` → [`DomainError::NotFound`].
pub(crate) fn db_err(context: &'static str) -> impl FnOnce(sqlx::Error) -> DomainError {
    move |error| match &error {
        sqlx::Error::RowNotFound => DomainError::NotFound {
            entity: context,
            id: String::new(),
        },
        sqlx::Error::Database(db) => {
            let code: i64 = db.code().and_then(|c| c.parse().ok()).unwrap_or(-1);
            let message = format!("{context}: {}", db.message());
            match (code & 0xff, code) {
                // SQLITE_BUSY (5) / SQLITE_LOCKED (6) ve genişletilmiş kodları.
                (5 | 6, _) => DomainError::Storage {
                    context,
                    message,
                    transient: true,
                },
                // SQLITE_CONSTRAINT_UNIQUE / _PRIMARYKEY.
                (_, 2067 | 1555) => DomainError::Conflict(message),
                // Diğer kısıt ihlalleri: FK, CHECK, NOT NULL, tetikleyici.
                (19, _) => DomainError::Integrity(message),
                _ => DomainError::storage(context, message),
            }
        }
        sqlx::Error::PoolTimedOut => DomainError::Storage {
            context,
            message: error.to_string(),
            transient: true,
        },
        _ => DomainError::storage(context, error.to_string()),
    }
}

/// `serde_json` hatası → bütünlük hatası (kuyruktaki bozuk yük).
pub(crate) fn json_err(context: &'static str) -> impl FnOnce(serde_json::Error) -> DomainError {
    move |error| DomainError::Integrity(format!("{context}: {error}"))
}

/// `spawn_blocking`/`spawn` birleştirme hatası.
pub(crate) fn join_err(context: &'static str) -> impl FnOnce(tokio::task::JoinError) -> DomainError {
    move |error| DomainError::TaskFailed {
        context,
        message: error.to_string(),
    }
}
