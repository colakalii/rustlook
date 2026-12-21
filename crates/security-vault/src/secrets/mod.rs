//! [`SecretStore`](outlook_core::secret::SecretStore) uygulamaları.

mod keyring;
mod memory;

pub use keyring::KeyringSecretStore;
pub use memory::MemorySecretStore;

/// Uygulamanın kasadaki varsayılan servis adı.
pub const DEFAULT_SERVICE: &str = "outlookrust";
