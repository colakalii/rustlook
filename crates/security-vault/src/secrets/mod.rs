//! [`SecretStore`](rustlook_core::secret::SecretStore) uygulamaları.

mod keyring;
mod memory;

pub use keyring::KeyringSecretStore;
pub use memory::MemorySecretStore;

/// Uygulamanın kasadaki varsayılan servis adı (eski çalışma adından kaldı; mevcut kurulumların
/// anahtarları bu adla saklandığı için değiştirilmez).
pub const DEFAULT_SERVICE: &str = "outlookrust";
