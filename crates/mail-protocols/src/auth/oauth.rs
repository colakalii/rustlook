//! OAuth2 yetkilendirme kodu akışı + PKCE (RFC 7636, S256) ve token yenileme.
//!
//! Masaüstü uygulaması "public client"tır: istemci gizlisi yoktur, kodun
//! çalınmasına karşı koruma PKCE ile sağlanır. Yönlendirme, geri döngü
//! adresinde dinleyen [`super::loopback::LoopbackRedirect`]'e yapılır (RFC 8252).

use super::http_client::{OAuthHttpClient, OAuthHttpError};
use oauth2::basic::{BasicClient, BasicErrorResponseType};
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, CsrfToken, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, RefreshToken,
    RequestTokenError, Scope, StandardErrorResponse, TokenResponse, TokenUrl,
};
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use std::fmt;

/// OAuth2 sağlayıcısı (Microsoft kimlik platformu, Google vb.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthProvider {
    /// Uygulamanın kayıtlı istemci kimliği.
    pub client_id: String,
    /// Yetkilendirme uç noktası.
    pub auth_url: String,
    /// Token uç noktası.
    pub token_url: String,
    /// İstenen kapsamlar.
    pub scopes: Vec<String>,
    /// Masaüstü istemci "sırrı" (Google masaüstü istemcileri PKCE ile
    /// birlikte ister; gizli değildir). Microsoft'ta yok.
    #[serde(default)]
    pub client_secret: Option<String>,
}

impl OAuthProvider {
    /// Microsoft 365 / Outlook.com (IMAP, SMTP ve yenileme token'ı).
    #[must_use]
    pub fn microsoft(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            scopes: vec![
                "offline_access".into(),
                "https://outlook.office.com/IMAP.AccessAsUser.All".into(),
                "https://outlook.office.com/SMTP.Send".into(),
            ],
            client_secret: None,
        }
    }

    /// Google (Gmail IMAP/SMTP).
    #[must_use]
    pub fn google(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            scopes: vec!["https://mail.google.com/".into()],
            client_secret: None,
        }
    }

    /// Google Takvim (Meet bağlantılı etkinlik oluşturma). Posta izninden
    /// ayrı bir oturumdur: yalnız etkinlik yazma kapsamı istenir.
    #[must_use]
    pub fn google_calendar(client_id: impl Into<String>) -> Self {
        let mut provider = Self::google(client_id);
        provider.scopes = vec!["https://www.googleapis.com/auth/calendar.events".into()];
        provider
    }

    /// Microsoft Graph takvimi (Teams toplantısı oluşturma).
    #[must_use]
    pub fn microsoft_calendar(client_id: impl Into<String>) -> Self {
        let mut provider = Self::microsoft(client_id);
        provider.scopes = vec!["offline_access".into(), "https://graph.microsoft.com/Calendars.ReadWrite".into()];
        provider
    }

    fn url_err(what: &'static str) -> impl FnOnce(oauth2::url::ParseError) -> DomainError {
        move |e| DomainError::Validation(format!("OAuth2 {what} adresi: {e}"))
    }
}

/// Kullanıcının tarayıcıda açacağı yetkilendirme isteği. `state` ve
/// `verifier` yalnızca bellekte tutulur, kodu alırken kullanılır.
pub struct AuthorizationRequest {
    /// Tarayıcıda açılacak adres.
    pub url: url::Url,
    /// CSRF koruma değeri (yönlendirmede aynen dönmeli).
    pub state: String,
    /// PKCE doğrulayıcısı.
    pub verifier: PkceCodeVerifier,
    /// Kullanılan yönlendirme adresi.
    pub redirect_uri: String,
}

impl fmt::Debug for AuthorizationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Sorgu dizgisi state ve PKCE challenge içerir: yazdırılmaz.
        let mut url = self.url.clone();
        url.set_query(None);
        f.debug_struct("AuthorizationRequest")
            .field("url", &url.as_str())
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

/// Erişim + yenileme token'ları. Yalnızca işletim sistemi kasasında saklanır.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenSet {
    /// Erişim token'ı.
    pub access_token: String,
    /// Yenileme token'ı (sağlayıcı döndürmezse öncekini koru).
    pub refresh_token: Option<String>,
    /// Erişim token'ının sona erme anı (epoch ms).
    pub expires_at_ms: Option<i64>,
}

impl fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSet")
            .field("access_token", &"<gizli>")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<gizli>"))
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

impl Drop for TokenSet {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        if let Some(token) = self.refresh_token.as_mut() {
            token.zeroize();
        }
    }
}

impl TokenSet {
    /// Kasada saklanacak JSON.
    ///
    /// # Errors
    /// Serileştirme hatası (pratikte olmaz).
    pub fn to_secret(&self) -> DomainResult<Secret> {
        serde_json::to_vec(self)
            .map(Secret::new)
            .map_err(|e| DomainError::Integrity(format!("token serileştirme: {e}")))
    }

    /// Kasadaki JSON'dan.
    ///
    /// # Errors
    /// Biçim bozuksa [`DomainError::Integrity`].
    pub fn from_secret(secret: &Secret) -> DomainResult<Self> {
        serde_json::from_slice(secret.expose()).map_err(|e| DomainError::Integrity(format!("token çözme: {e}")))
    }

    /// Erişim token'ı `margin_ms` içinde sona eriyor mu? Süresi bilinmiyorsa hayır.
    #[must_use]
    pub fn expires_within(&self, now_ms: i64, margin_ms: i64) -> bool {
        self.expires_at_ms.is_some_and(|at| at <= now_ms.saturating_add(margin_ms))
    }
}

/// PKCE akışı.
#[derive(Debug, Clone)]
pub struct OAuthFlow {
    provider: OAuthProvider,
    http: OAuthHttpClient,
}

type Client = BasicClient<oauth2::EndpointSet, oauth2::EndpointNotSet, oauth2::EndpointNotSet, oauth2::EndpointNotSet, oauth2::EndpointSet>;

impl OAuthFlow {
    /// Yeni akış; `http` istemcisi [`crate::net::http_client`] ile kurulmalıdır
    /// (proxy, özel CA ve yönlendirme yasağı için).
    #[must_use]
    pub const fn new(provider: OAuthProvider, http: reqwest::Client) -> Self {
        Self {
            provider,
            http: OAuthHttpClient(http),
        }
    }

    /// Sağlayıcı.
    #[must_use]
    pub const fn provider(&self) -> &OAuthProvider {
        &self.provider
    }

    fn client(&self, redirect_uri: Option<&str>) -> DomainResult<Client> {
        let client = BasicClient::new(ClientId::new(self.provider.client_id.clone()))
            .set_auth_uri(AuthUrl::new(self.provider.auth_url.clone()).map_err(OAuthProvider::url_err("yetkilendirme"))?)
            .set_token_uri(TokenUrl::new(self.provider.token_url.clone()).map_err(OAuthProvider::url_err("token"))?);
        let client = match &self.provider.client_secret {
            Some(secret) => client.set_client_secret(oauth2::ClientSecret::new(secret.clone())),
            None => client,
        };
        Ok(match redirect_uri {
            Some(uri) => client.set_redirect_uri(RedirectUrl::new(uri.to_owned()).map_err(OAuthProvider::url_err("yönlendirme"))?),
            None => client,
        })
    }

    /// Yetkilendirme adresini, rastgele `state` ve S256 PKCE ile üretir.
    ///
    /// # Errors
    /// Sağlayıcı adresleri geçersizse.
    pub fn begin(&self, redirect_uri: &str, login_hint: Option<&str>) -> DomainResult<AuthorizationRequest> {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let client = self.client(Some(redirect_uri))?;
        let mut request = client
            .authorize_url(CsrfToken::new_random)
            .add_scopes(self.provider.scopes.iter().cloned().map(Scope::new))
            .set_pkce_challenge(challenge);
        if let Some(hint) = login_hint {
            request = request.add_extra_param("login_hint", hint);
        }
        let (url, state) = request.url();
        Ok(AuthorizationRequest {
            url,
            state: state.secret().clone(),
            verifier,
            redirect_uri: redirect_uri.to_owned(),
        })
    }

    /// Yönlendirmeden gelen kodu token'lara çevirir.
    ///
    /// # Errors
    /// Ağ hatası [`DomainError::Network`]; reddedilen kod [`DomainError::AuthRequired`].
    pub async fn exchange_code(&self, request: AuthorizationRequest, code: &str, now_ms: i64) -> DomainResult<TokenSet> {
        let client = self.client(Some(&request.redirect_uri))?;
        let response = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .set_pkce_verifier(request.verifier)
            .request_async(&self.http)
            .await
            .map_err(token_err)?;
        Ok(token_set(&response, None, now_ms))
    }

    /// Yenileme token'ıyla yeni erişim token'ı alır. Sağlayıcı yeni yenileme
    /// token'ı döndürmezse eskisi korunur (rotasyon desteklenir).
    ///
    /// # Errors
    /// Ağ hatası [`DomainError::Network`]; `invalid_grant` [`DomainError::AuthRequired`].
    pub async fn refresh(&self, refresh_token: &str, now_ms: i64) -> DomainResult<TokenSet> {
        let client = self.client(None)?;
        let token = RefreshToken::new(refresh_token.to_owned());
        let response = client
            .exchange_refresh_token(&token)
            .request_async(&self.http)
            .await
            .map_err(token_err)?;
        Ok(token_set(&response, Some(refresh_token), now_ms))
    }
}

fn token_set(response: &oauth2::basic::BasicTokenResponse, previous_refresh: Option<&str>, now_ms: i64) -> TokenSet {
    let expires_at_ms = response.expires_in().map(|d| {
        let millis = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        now_ms.saturating_add(millis)
    });
    TokenSet {
        access_token: response.access_token().secret().clone(),
        refresh_token: response
            .refresh_token()
            .map(|t| t.secret().clone())
            .or_else(|| previous_refresh.map(str::to_owned)),
        expires_at_ms,
    }
}

fn token_err(
    error: RequestTokenError<OAuthHttpError, StandardErrorResponse<BasicErrorResponseType>>,
) -> DomainError {
    match error {
        RequestTokenError::ServerResponse(response) => match response.error() {
            BasicErrorResponseType::InvalidGrant
            | BasicErrorResponseType::InvalidClient
            | BasicErrorResponseType::UnauthorizedClient => DomainError::AuthRequired(format!(
                "OAuth2 sağlayıcısı reddetti: {}",
                response.error_description().map_or_else(|| response.error().as_ref().to_owned(), Clone::clone)
            )),
            other => DomainError::Validation(format!("OAuth2 hatası: {}", other.as_ref())),
        },
        RequestTokenError::Request(error) => DomainError::Network(format!("OAuth2 token isteği: {error}")),
        RequestTokenError::Parse(error, _) => DomainError::Integrity(format!("OAuth2 yanıtı çözülemedi: {error}")),
        RequestTokenError::Other(message) => DomainError::Network(format!("OAuth2: {message}")),
    }
}
