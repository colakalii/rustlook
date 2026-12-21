//! tantivy ve görev hatalarının domain hatasına çevrilmesi.

use rustlook_core::DomainError;

/// tantivy hatası → [`DomainError::Storage`].
pub(crate) fn tantivy(context: &'static str, error: &tantivy::TantivyError) -> DomainError {
    DomainError::Storage { context, message: error.to_string(), transient: false }
}

/// `spawn_blocking` birleştirme hatası (panik veya iptal) → [`DomainError::TaskFailed`].
pub(crate) fn join(context: &'static str, error: &tokio::task::JoinError) -> DomainError {
    DomainError::TaskFailed { context, message: error.to_string() }
}
