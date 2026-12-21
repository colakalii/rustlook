//! Kimlik doğrulama: OAuth2 PKCE akışı, geri döngü yönlendirmesi, token
//! yenileme ve IMAP/SMTP için SASL (`PLAIN`, `XOAUTH2`).

pub mod http_client;
pub mod loopback;
pub mod oauth;
pub mod sasl;
pub mod token;

#[cfg(test)]
mod tests;

pub use loopback::LoopbackRedirect;
pub use oauth::{AuthorizationRequest, OAuthFlow, OAuthProvider, TokenSet};
pub use token::{AccessTokenSource, OAuthTokenManager, StaticToken};

use rustlook_core::secret::Secret;
use std::fmt;
use std::sync::Arc;

/// IMAP/SMTP oturum açma bilgisi.
pub enum Credentials {
    /// Kullanıcı adı + parola (`LOGIN` / `AUTH PLAIN`).
    Password {
        /// Kullanıcı adı.
        username: String,
        /// Parola.
        password: Secret,
    },
    /// OAuth2 erişim token'ı ile `XOAUTH2`.
    OAuth2 {
        /// Kullanıcı adı (e-posta adresi).
        username: String,
        /// Token kaynağı.
        tokens: Arc<dyn AccessTokenSource>,
    },
}

impl Credentials {
    /// Kullanıcı adı.
    #[must_use]
    pub fn username(&self) -> &str {
        match self {
            Self::Password { username, .. } | Self::OAuth2 { username, .. } => username,
        }
    }
}

impl Clone for Credentials {
    fn clone(&self) -> Self {
        match self {
            Self::Password { username, password } => Self::Password {
                username: username.clone(),
                password: password.duplicate(),
            },
            Self::OAuth2 { username, tokens } => Self::OAuth2 {
                username: username.clone(),
                tokens: Arc::clone(tokens),
            },
        }
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password { username, .. } => f.debug_struct("Password").field("username", username).finish_non_exhaustive(),
            Self::OAuth2 { username, .. } => f.debug_struct("OAuth2").field("username", username).finish_non_exhaustive(),
        }
    }
}
