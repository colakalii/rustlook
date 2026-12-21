//! Erişim token'ı kaynağı: kasadaki token'ı okur, süresi dolmak üzereyse
//! yeniler ve dönen (döndürülmüş) yenileme token'ını kasaya geri yazar.

use super::oauth::{OAuthFlow, TokenSet};
use rustlook_core::ports::Clock;
use rustlook_core::secret::{Secret, SecretKey, SecretStore};
use rustlook_core::{DomainError, DomainResult};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Erişim token'ı bu kadar süre içinde doluyorsa önceden yenilenir.
const REFRESH_MARGIN_MS: i64 = 5 * 60 * 1_000;

/// IMAP/SMTP istemcilerinin token kaynağı.
#[async_trait::async_trait]
pub trait AccessTokenSource: Send + Sync + 'static {
    /// Geçerli bir erişim token'ı.
    async fn access_token(&self) -> DomainResult<Secret>;

    /// Sunucu token'ı reddetti: bir sonraki çağrı mutlaka yenilesin.
    async fn invalidate(&self);
}

/// Kasaya bağlı OAuth2 token yöneticisi. Eşzamanlı çağrılar tek bir yenileme
/// isteğinde birleşir (yenileme token'ı rotasyonunda yarış olmaz).
pub struct OAuthTokenManager {
    flow: OAuthFlow,
    store: Arc<dyn SecretStore>,
    key: SecretKey,
    clock: Arc<dyn Clock>,
    force_refresh: Mutex<bool>,
}

impl std::fmt::Debug for OAuthTokenManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokenManager").field("key", &self.key).finish_non_exhaustive()
    }
}

impl OAuthTokenManager {
    /// Yeni yönetici. `key`, hesabın `credential_ref` değerinden türetilir.
    #[must_use]
    pub fn new(flow: OAuthFlow, store: Arc<dyn SecretStore>, key: SecretKey, clock: Arc<dyn Clock>) -> Self {
        Self {
            flow,
            store,
            key,
            clock,
            force_refresh: Mutex::new(false),
        }
    }

    /// İlk oturum açmadan sonra token'ları kasaya yazar.
    ///
    /// # Errors
    /// Kasa hatası.
    pub async fn save(&self, tokens: &TokenSet) -> DomainResult<()> {
        self.store.set(&self.key, &tokens.to_secret()?).await
    }
}

#[async_trait::async_trait]
impl AccessTokenSource for OAuthTokenManager {
    async fn access_token(&self) -> DomainResult<Secret> {
        // Kilit yenileme boyunca tutulur: aynı anda gelen çağrılar bekler ve
        // ardından yenilenmiş token'ı kasadan okur.
        let mut force = self.force_refresh.lock().await;
        let stored = self
            .store
            .get(&self.key)
            .await?
            .ok_or_else(|| DomainError::AuthRequired("hesap için kayıtlı OAuth2 oturumu yok".into()))?;
        let tokens = TokenSet::from_secret(&stored)?;
        let now = self.clock.now_ms();
        if !*force && !tokens.expires_within(now, REFRESH_MARGIN_MS) {
            return Ok(Secret::from_text(&tokens.access_token));
        }
        let refresh = tokens
            .refresh_token
            .as_deref()
            .ok_or_else(|| DomainError::AuthRequired("yenileme token'ı yok; yeniden oturum açın".into()))?;
        let renewed = self.flow.refresh(refresh, now).await?;
        self.store.set(&self.key, &renewed.to_secret()?).await?;
        *force = false;
        tracing::debug!("OAuth2 erişim token'ı yenilendi");
        Ok(Secret::from_text(&renewed.access_token))
    }

    async fn invalidate(&self) {
        *self.force_refresh.lock().await = true;
    }
}

/// Sabit token (testler ve harici token sağlayıcıları için).
#[derive(Debug)]
pub struct StaticToken(pub Secret);

#[async_trait::async_trait]
impl AccessTokenSource for StaticToken {
    async fn access_token(&self) -> DomainResult<Secret> {
        Ok(self.0.duplicate())
    }

    async fn invalidate(&self) {}
}
