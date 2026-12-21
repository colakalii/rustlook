//! "Toplantı oluştur": Google Meet (Google Takvim) ve Teams (Microsoft Graph).
//!
//! Toplantı izni posta hesabından ayrı bir OAuth oturumudur; ilk kullanımda
//! tarayıcıda bir kez izin istenir, yenileme token'ı kasada saklanır
//! (`meeting/google`, `meeting/microsoft`). Etkinliği sağlayıcı oluşturur ve
//! katılımcılara davetleri de sağlayıcı gönderir.

use super::{AccountManager, PoisonError, connector, credential_key};
use mail_protocols::auth::{AccessTokenSource, LoopbackRedirect, OAuthFlow, OAuthProvider, OAuthTokenManager};
use mail_protocols::meetings::{self, MeetingCreated, MeetingProvider, MeetingRequest};
use mail_protocols::net::http_client;
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const GOOGLE_MEETING_KEY: &str = "meeting/google";
const MICROSOFT_MEETING_KEY: &str = "meeting/microsoft";
const MICROSOFT_CLIENT_KEY: &str = "microsoft/oauth-client";

/// Microsoft Entra (Azure) uygulama kaydı: "Mobil ve masaüstü" platformu,
/// yönlendirme `http://localhost`, ortak istemci akışı açık.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrosoftClient {
    /// Uygulama (istemci) kimliği (GUID).
    pub client_id: String,
}

/// Derlemeye gömülü Microsoft istemcisi (`RUSTLOOK_MS_CLIENT_ID`).
fn builtin_microsoft_client() -> Option<MicrosoftClient> {
    option_env!("RUSTLOOK_MS_CLIENT_ID").filter(|id| !id.is_empty()).map(|id| MicrosoftClient { client_id: id.to_owned() })
}

/// Bir sağlayıcının durumu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingProviderStatus {
    /// İstemci kimliği var mı (yoksa kullanılamaz).
    pub available: bool,
    /// Daha önce izin verildi mi (tarayıcı açılmadan oluşturulur).
    pub connected: bool,
}

/// Toplantı sağlayıcılarının durumu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingStatus {
    /// Google Meet.
    pub google: MeetingProviderStatus,
    /// Teams.
    pub teams: MeetingProviderStatus,
    /// Kayıtlı/gömülü Microsoft istemci kimliği.
    pub microsoft_client_id: Option<String>,
}

fn is_guid(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    parts.len() == 5
        && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

impl AccountManager {
    /// Kayıtlı Microsoft istemcisi (yoksa derlemeye gömülü olan).
    ///
    /// # Errors
    /// Kasa hatası.
    pub async fn microsoft_client(&self) -> DomainResult<Option<MicrosoftClient>> {
        if let Some(stored) = self.secrets.get(&credential_key(MICROSOFT_CLIENT_KEY)?).await? {
            let client: MicrosoftClient = serde_json::from_slice(stored.expose())
                .map_err(|e| DomainError::Integrity(format!("Microsoft istemci ayarı bozuk: {e}")))?;
            return Ok(Some(client));
        }
        Ok(builtin_microsoft_client())
    }

    /// Microsoft istemci kimliğini kaydeder; boşsa kaydı siler.
    ///
    /// # Errors
    /// Kimlik GUID değilse veya kasa hatası.
    pub async fn save_microsoft_client(&self, client_id: &str) -> DomainResult<()> {
        let key = credential_key(MICROSOFT_CLIENT_KEY)?;
        let client_id = client_id.trim();
        if client_id.is_empty() {
            self.secrets.delete(&key).await?;
            return Ok(());
        }
        if !is_guid(client_id) {
            return Err(DomainError::Validation("uygulama (istemci) kimliği GUID biçiminde olmalı (xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx)".into()));
        }
        let json = serde_json::to_vec(&MicrosoftClient { client_id: client_id.to_owned() })
            .map_err(|e| DomainError::Validation(e.to_string()))?;
        // İstemci değişince eski izin geçersizdir.
        self.secrets.delete(&credential_key(MICROSOFT_MEETING_KEY)?).await?;
        self.secrets.set(&key, &Secret::new(json)).await
    }

    /// Sağlayıcıların durumu.
    ///
    /// # Errors
    /// Kasa hatası.
    pub async fn meeting_status(&self) -> DomainResult<MeetingStatus> {
        let microsoft = self.microsoft_client().await?;
        Ok(MeetingStatus {
            google: MeetingProviderStatus {
                available: self.google_client().await?.is_some(),
                connected: self.secrets.get(&credential_key(GOOGLE_MEETING_KEY)?).await?.is_some(),
            },
            teams: MeetingProviderStatus {
                available: microsoft.is_some(),
                connected: self.secrets.get(&credential_key(MICROSOFT_MEETING_KEY)?).await?.is_some(),
            },
            microsoft_client_id: microsoft.map(|c| c.client_id),
        })
    }

    /// Sağlayıcının kayıtlı iznini siler (başka hesapla oturum açmak için).
    ///
    /// # Errors
    /// Kasa hatası.
    pub async fn disconnect_meeting(&self, provider: MeetingProvider) -> DomainResult<()> {
        self.secrets.delete(&credential_key(meeting_key(provider))?).await?;
        Ok(())
    }

    /// Toplantı veya takvim bağlantısını tarayıcıda açar. Yalnız Meet,
    /// Teams ve takvim adresleri (https) açılır.
    ///
    /// # Errors
    /// Adres izinli değilse veya tarayıcı açılamazsa.
    pub fn open_meeting_url(&self, url: &str) -> DomainResult<()> {
        if !is_meeting_url(url) {
            return Err(DomainError::Validation("bu adres toplantı bağlantısı olarak açılamaz".into()));
        }
        let opener = self.opener.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let opener = opener.ok_or_else(|| DomainError::Validation("tarayıcı açılamıyor".into()))?;
        opener(url)
    }

    async fn meeting_flow(&self, provider: MeetingProvider) -> DomainResult<OAuthFlow> {
        let provider = match provider {
            MeetingProvider::GoogleMeet => {
                let client = self.google_client().await?.ok_or_else(|| {
                    DomainError::Validation("Google Meet için önce Dosya → Hesaplar'da Google istemci kimliğini girin".into())
                })?;
                let mut provider = OAuthProvider::google_calendar(client.client_id);
                provider.client_secret = Some(client.client_secret).filter(|s| !s.is_empty());
                provider
            }
            MeetingProvider::Teams => {
                let client = self.microsoft_client().await?.ok_or_else(|| {
                    DomainError::Validation("Teams için önce Dosya → Hesaplar'da Microsoft uygulama kimliğini girin".into())
                })?;
                OAuthProvider::microsoft_calendar(client.client_id)
            }
        };
        Ok(OAuthFlow::new(provider, http_client(connector().await?.config())?))
    }

    /// Tarayıcıda izin ister ve token'ları kasaya yazar.
    async fn authorize_meeting(&self, provider: MeetingProvider, login_hint: Option<&str>) -> DomainResult<()> {
        let flow = self.meeting_flow(provider).await?;
        let loopback = LoopbackRedirect::bind().await?;
        let request = flow.begin(loopback.redirect_uri(), login_hint)?;
        let opener = self.opener.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let opener = opener.ok_or_else(|| DomainError::Validation("tarayıcı açılamıyor".into()))?;
        opener(request.url.as_str())?;
        let code = loopback.wait_for_code(&request.state, std::time::Duration::from_secs(300)).await?;
        let tokens = flow.exchange_code(request, &code, self.clock.now_ms()).await?;
        self.secrets.set(&credential_key(meeting_key(provider))?, &tokens.to_secret()?).await
    }

    async fn meeting_token(&self, provider: MeetingProvider) -> DomainResult<Secret> {
        let manager = OAuthTokenManager::new(
            self.meeting_flow(provider).await?,
            Arc::clone(&self.secrets),
            credential_key(meeting_key(provider))?,
            Arc::clone(&self.clock),
        );
        manager.access_token().await
    }

    async fn create_with_token(&self, provider: MeetingProvider, request: &MeetingRequest, request_id: &str) -> DomainResult<MeetingCreated> {
        let token = self.meeting_token(provider).await?;
        let http = http_client(connector().await?.config())?;
        let token = std::str::from_utf8(token.expose()).map_err(|_| DomainError::Integrity("erişim token'ı bozuk".into()))?;
        match provider {
            MeetingProvider::GoogleMeet => meetings::create_google_meet(&http, token, request, request_id).await,
            MeetingProvider::Teams => meetings::create_teams_meeting(&http, token, request).await,
        }
    }

    /// Toplantıyı oluşturur. İzin yoksa veya süresi geçmişse tarayıcıda
    /// bir kez oturum açtırır (en çok 5 dakika bekler).
    ///
    /// # Errors
    /// Doğrulama, izin, ağ veya sağlayıcı hatası.
    pub async fn create_meeting(
        &self,
        provider: MeetingProvider,
        request: &MeetingRequest,
        login_hint: Option<&str>,
    ) -> DomainResult<MeetingCreated> {
        let request = request.validated()?;
        // Aynı istek kimliği: yeniden denemede Google ikinci bir Meet açmaz.
        let request_id = uuid::Uuid::now_v7().to_string();
        let key = credential_key(meeting_key(provider))?;
        if self.secrets.get(&key).await?.is_none() {
            self.authorize_meeting(provider, login_hint).await?;
        }
        match self.create_with_token(provider, &request, &request_id).await {
            Err(DomainError::AuthRequired(reason)) => {
                tracing::info!(?provider, %reason, "toplantı izni yenileniyor");
                self.secrets.delete(&key).await?;
                self.authorize_meeting(provider, login_hint).await?;
                self.create_with_token(provider, &request, &request_id).await
            }
            other => other,
        }
    }
}

/// Meet, Teams ve takvim sayfaları (https).
fn is_meeting_url(url: &str) -> bool {
    const HOSTS: [&str; 6] = [
        "meet.google.com",
        "calendar.google.com",
        "teams.microsoft.com",
        "teams.live.com",
        "outlook.office365.com",
        "outlook.office.com",
    ];
    let Ok(parsed) = url::Url::parse(url) else { return false };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else { return false };
    // Google Takvim etkinlik bağlantısı `www.google.com/calendar/event?eid=…` biçimindedir.
    HOSTS.contains(&host.as_str()) || (host == "www.google.com" && parsed.path().starts_with("/calendar"))
}

const fn meeting_key(provider: MeetingProvider) -> &'static str {
    match provider {
        MeetingProvider::GoogleMeet => GOOGLE_MEETING_KEY,
        MeetingProvider::Teams => MICROSOFT_MEETING_KEY,
    }
}

#[cfg(test)]
mod tests {
    use super::{is_guid, is_meeting_url};

    #[test]
    fn meeting_url_check() {
        assert!(is_meeting_url("https://meet.google.com/abc-defg-hij"));
        assert!(is_meeting_url("https://teams.microsoft.com/l/meetup-join/19%3a"));
        assert!(!is_meeting_url("http://meet.google.com/abc"));
        assert!(!is_meeting_url("https://meet.google.com.evil.com/abc"));
        assert!(!is_meeting_url("file:///C:/x.exe"));
        assert!(is_meeting_url("https://www.google.com/calendar/event?eid=abc"));
        assert!(!is_meeting_url("https://www.google.com/search?q=x"));
    }

    #[test]
    fn guid_check() {
        assert!(is_guid("0fc9370f-f73e-4170-9056-169f831fed61"));
        assert!(!is_guid("0fc9370f-f73e-4170-9056"));
        assert!(!is_guid("0fc9370g-f73e-4170-9056-169f831fed61"));
    }
}
