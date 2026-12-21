//! Hesap yönetimi: sunucu ayarları, bağlantı sınaması ve hesap başına
//! senkronizasyon işçilerinin (IMAP/POP3 + SMTP) yaşam döngüsü.
//!
//! Parola hiçbir zaman veritabanına yazılmaz: işletim sistemi kasasında
//! `credential_ref` anahtarıyla durur. Hesap ayarları (`config_json`) yalnız
//! sunucu adresi, port, güvenlik ve POP3 saklama tercihini içerir.

use crate::bridge::contract::UiEvent;
use crate::runtime::SECRET_SERVICE;
use mail_protocols::auth::{Credentials, LoopbackRedirect, OAuthFlow, OAuthProvider, OAuthTokenManager};
use mail_protocols::net::http_client;
use mail_protocols::imap::{AsyncImapConnector, ImapConnect, ImapSynchronizer, ImapWorker, SyncOptions, WorkerSettings, WorkerStatus};
use mail_protocols::net::tls::{TlsSettings, client_config};
use mail_protocols::net::{Connector, Endpoint, NetConfig, Security};
use mail_protocols::pop3::{Pop3Connect, Pop3Connector, Pop3Options, Pop3Retention, Pop3Synchronizer, Pop3Worker, Pop3WorkerSettings};
use mail_protocols::smtp::{OutboxWorker, SmtpConnection, SmtpSender};
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{AccountKind, AuthKind, FolderRole, NewAccount, NewFolder};
use storage_sync::db::account_reads::FolderRecord;
use rustlook_core::ports::{Clock, MailSyncStore};
use rustlook_core::secret::{Secret, SecretKey, SecretStore};
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use storage_sync::Storage;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::outbox::Outbox;

pub mod meetings;

/// POP3 saklama tercihi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pop3Policy {
    /// Kopyayı sunucuda bırak.
    pub leave_on_server: bool,
    /// Sunucuda bırakılan kopyayı bu kadar gün sonra sil.
    pub delete_after_days: Option<u32>,
}

impl Default for Pop3Policy {
    fn default() -> Self {
        Self { leave_on_server: true, delete_after_days: None }
    }
}

/// `accounts.config_json` içeriği.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailServerSettings {
    /// Gelen posta sunucusu (yerel klasör hesabında yok).
    #[serde(default)]
    pub incoming: Option<Endpoint>,
    /// Giden posta sunucusu.
    #[serde(default)]
    pub smtp: Option<Endpoint>,
    /// Oturum açma adı.
    #[serde(default)]
    pub username: String,
    /// POP3 saklama.
    #[serde(default)]
    pub pop3: Pop3Policy,
    /// Yalnız yerel klasörler (PST arşivi); sunucuya bağlanılmaz.
    #[serde(default)]
    pub local_only: bool,
    /// OAuth2 sağlayıcısı (`"google"`); yoksa parola.
    #[serde(default)]
    pub oauth: Option<String>,
    /// POP3: bu tarihten (epoch ms) eski iletiler indirilmez.
    #[serde(default)]
    pub pop3_since: Option<i64>,
}

/// Google OAuth2 masaüstü istemcisi (Google Cloud Console'da oluşturulur).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleClient {
    /// İstemci kimliği (`…apps.googleusercontent.com`).
    pub client_id: String,
    /// Masaüstü istemci "sırrı" (Google'a göre gizli sayılmaz).
    pub client_secret: String,
}

/// Derlemeye gömülü varsayılan istemci (`RUSTLOOK_GOOGLE_CLIENT_ID` /
/// `RUSTLOOK_GOOGLE_CLIENT_SECRET` ortam değişkenleriyle derlenirse).
fn builtin_google_client() -> Option<GoogleClient> {
    match (option_env!("RUSTLOOK_GOOGLE_CLIENT_ID"), option_env!("RUSTLOOK_GOOGLE_CLIENT_SECRET")) {
        (Some(id), Some(secret)) if !id.is_empty() => Some(GoogleClient { client_id: id.to_owned(), client_secret: secret.to_owned() }),
        _ => None,
    }
}

const GOOGLE_CLIENT_KEY: &str = "google/oauth-client";

/// Tarayıcıda adres açan işlev (kabuk sağlar).
pub type UrlOpener = Arc<dyn Fn(&str) -> DomainResult<()> + Send + Sync>;

/// Hesap ekleme isteği.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDraft {
    /// `imap_smtp` veya `pop3_smtp`.
    pub kind: AccountKind,
    /// Görünen ad.
    pub display_name: String,
    /// E-posta adresi.
    pub email_address: String,
    /// Oturum açma adı (boşsa e-posta adresi).
    pub username: String,
    /// Gelen sunucu.
    pub incoming: Endpoint,
    /// Giden sunucu.
    pub smtp: Endpoint,
    /// POP3 saklama.
    #[serde(default)]
    pub pop3: Pop3Policy,
    /// POP3: bu tarihten (epoch ms) eski iletiler indirilmez.
    #[serde(default)]
    pub pop3_since: Option<i64>,
}

/// UI'da gösterilen hesap durumu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    /// Bağlanıyor.
    Connecting,
    /// Senkronize ediliyor.
    Syncing,
    /// Güncel.
    Idle,
    /// Ağ yok.
    Offline,
    /// Parola reddedildi.
    AuthRequired,
    /// Yalnız yerel klasörler.
    Local,
    /// Bu sürümde desteklenmeyen hesap türü.
    Unsupported,
    /// Durduruldu.
    Stopped,
}

/// Eşitleme ilerlemesi (Gönder/Al paneli).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncProgressView {
    /// Hesap.
    pub account_id: AccountId,
    /// Klasör.
    pub folder: String,
    /// Bu turda indirilen.
    pub done: u64,
    /// Bu turda indirilecek.
    pub total: u64,
    /// Sonraki turlara kalan eski ileti.
    pub remaining: u64,
}

/// Hesap durumu ve ayrıntısı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStatus {
    /// Hesap.
    pub account_id: AccountId,
    /// Durum.
    pub state: AccountState,
    /// İnsan okunur ayrıntı (hata metni).
    pub detail: Option<String>,
}

fn map_status(account_id: AccountId, status: &WorkerStatus) -> AccountStatus {
    let (state, detail) = match status {
        WorkerStatus::Connecting => (AccountState::Connecting, None),
        WorkerStatus::Syncing => (AccountState::Syncing, None),
        WorkerStatus::Idle => (AccountState::Idle, None),
        WorkerStatus::Offline(reason) => (AccountState::Offline, reason.clone()),
        WorkerStatus::AuthRequired(text) => (AccountState::AuthRequired, Some(text.clone())),
        WorkerStatus::Stopped => (AccountState::Stopped, None),
    };
    AccountStatus { account_id, state, detail }
}

struct Running {
    cancel: CancellationToken,
    wakers: Vec<Arc<Notify>>,
    tasks: JoinSet<()>,
}

/// Hesap işçilerinin sahibi.
pub struct AccountManager {
    storage: Arc<Storage>,
    clock: Arc<dyn Clock>,
    secrets: Arc<dyn SecretStore>,
    outbox: Arc<Outbox>,
    ui: broadcast::Sender<UiEvent>,
    running: tokio::sync::Mutex<HashMap<AccountId, Running>>,
    statuses: Arc<Mutex<HashMap<AccountId, AccountStatus>>>,
    cancel: CancellationToken,
    opener: Mutex<Option<UrlOpener>>,
    schedule: mail_protocols::schedule::SyncScheduleControl,
}

impl std::fmt::Debug for AccountManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountManager").finish_non_exhaustive()
    }
}

/// Varsayılan otomatik Gönder/Al aralığı (Outlook'taki gibi).
const DEFAULT_SYNC_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Gmail/Workspace POP: eski iletiler de RETR ile "indirilmiş" sayılmalı, yoksa
/// sunucu sonraki partiyi hiç göstermez.
fn is_gmail_pop(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    host.ends_with("gmail.com") || host.ends_with("googlemail.com")
}

fn folder_name(name: &str) -> DomainResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(DomainError::Validation("klasör adı boş olamaz".into()));
    }
    if name.chars().any(|c| matches!(c, '/' | '\\' | '"') || c.is_control()) || name.chars().count() > 120 {
        return Err(DomainError::Validation("klasör adında / \\ \" kullanılamaz (en çok 120 karakter)".into()));
    }
    Ok(name.to_owned())
}

async fn delimiter_of(session: &mut dyn mail_protocols::imap::ImapSession) -> DomainResult<String> {
    let boxes = session.list_mailboxes().await?;
    Ok(boxes.iter().find_map(|b| b.delimiter.clone()).unwrap_or_else(|| "/".to_owned()))
}

fn credential_key(credential_ref: &str) -> DomainResult<SecretKey> {
    SecretKey::new(SECRET_SERVICE, credential_ref)
}

async fn connector() -> DomainResult<Connector> {
    Ok(Connector::new(NetConfig::new(client_config(&TlsSettings::default()).await?)))
}

fn validate_endpoint(what: &str, endpoint: &Endpoint) -> DomainResult<()> {
    if endpoint.host.trim().is_empty() || endpoint.port == 0 {
        return Err(DomainError::Validation(format!("{what} sunucusu ve portu gerekli")));
    }
    endpoint.validate()
}

impl AccountManager {
    /// Yeni yönetici; işçiler [`Self::start_all`] ile başlar.
    #[must_use]
    pub fn new(
        storage: Arc<Storage>,
        clock: Arc<dyn Clock>,
        secrets: Arc<dyn SecretStore>,
        outbox: Arc<Outbox>,
        ui: broadcast::Sender<UiEvent>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            storage,
            clock,
            secrets,
            outbox,
            ui,
            running: tokio::sync::Mutex::new(HashMap::new()),
            statuses: Arc::new(Mutex::new(HashMap::new())),
            cancel,
            opener: Mutex::new(None),
            schedule: mail_protocols::schedule::channel(Some(DEFAULT_SYNC_INTERVAL)).0,
        }
    }

    /// Otomatik Gönder/Al aralığı (dakika; `None` = yalnız elle). Çalışan
    /// işçiler yeni değeri hemen kullanır.
    pub fn set_sync_interval(&self, minutes: Option<u32>) {
        self.schedule.set(minutes.filter(|m| *m > 0).map(|m| std::time::Duration::from_secs(u64::from(m) * 60)));
    }

    /// Güncel otomatik Gönder/Al aralığı (dakika).
    #[must_use]
    pub fn sync_interval(&self) -> Option<u32> {
        self.schedule.current().map(|d| u32::try_from(d.as_secs() / 60).unwrap_or(u32::MAX))
    }

    /// Tarayıcıda oturum açma için adres açıcıyı kaydeder.
    pub fn set_url_opener(&self, opener: UrlOpener) {
        *self.opener.lock().unwrap_or_else(PoisonError::into_inner) = Some(opener);
    }

    /// Kayıtlı Google istemcisi (yoksa derlemeye gömülü olan).
    ///
    /// # Errors
    /// Kasa hatası.
    pub async fn google_client(&self) -> DomainResult<Option<GoogleClient>> {
        if let Some(stored) = self.secrets.get(&credential_key(GOOGLE_CLIENT_KEY)?).await? {
            let client: GoogleClient = serde_json::from_slice(stored.expose()).map_err(|e| DomainError::Integrity(format!("Google istemci ayarı bozuk: {e}")))?;
            return Ok(Some(client));
        }
        Ok(builtin_google_client())
    }

    /// Google istemcisini kaydeder.
    ///
    /// # Errors
    /// Boş kimlik veya kasa hatası.
    pub async fn save_google_client(&self, client: GoogleClient) -> DomainResult<()> {
        if !client.client_id.trim().ends_with(".apps.googleusercontent.com") {
            return Err(DomainError::Validation("istemci kimliği “….apps.googleusercontent.com” ile bitmeli".into()));
        }
        let json = serde_json::to_vec(&GoogleClient { client_id: client.client_id.trim().into(), client_secret: client.client_secret.trim().into() })
            .map_err(|e| DomainError::Validation(e.to_string()))?;
        self.secrets.set(&credential_key(GOOGLE_CLIENT_KEY)?, &Secret::new(json)).await
    }

    async fn google_flow(&self) -> DomainResult<OAuthFlow> {
        let client = self
            .google_client()
            .await?
            .ok_or_else(|| DomainError::Validation("Google ile oturum açma için önce Ayarlar → Hesaplar'da Google istemci kimliğini girin".into()))?;
        let mut provider = OAuthProvider::google(client.client_id);
        provider.client_secret = Some(client.client_secret).filter(|s| !s.is_empty());
        Ok(OAuthFlow::new(provider, http_client(connector().await?.config())?))
    }

    /// Google hesabını tarayıcıda oturum açarak ekler (IMAP + SMTP, XOAUTH2).
    /// Kullanıcı tarayıcıda izin verene kadar (en çok 5 dakika) bekler.
    ///
    /// # Errors
    /// İstemci ayarı yok, tarayıcı açılamadı, izin verilmedi veya zaman aşımı.
    pub async fn add_google(&self, display_name: String, email: String) -> DomainResult<AccountId> {
        let email = email.trim().to_owned();
        if !email.contains('@') {
            return Err(DomainError::Validation("geçerli bir e-posta adresi girin".into()));
        }
        let flow = self.google_flow().await?;
        let loopback = LoopbackRedirect::bind().await?;
        let request = flow.begin(loopback.redirect_uri(), Some(&email))?;
        let opener = self.opener.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let opener = opener.ok_or_else(|| DomainError::Validation("tarayıcı açılamıyor".into()))?;
        opener(request.url.as_str())?;
        let code = loopback.wait_for_code(&request.state, std::time::Duration::from_secs(300)).await?;
        let tokens = flow.exchange_code(request, &code, self.clock.now_ms()).await?;
        if tokens.refresh_token.is_none() {
            return Err(DomainError::AuthRequired("Google yenileme izni vermedi; yeniden deneyin".into()));
        }
        let id = AccountId::new();
        let credential_ref = format!("account:{id}");
        self.secrets.set(&credential_key(&credential_ref)?, &tokens.to_secret()?).await?;
        let settings = MailServerSettings {
            incoming: Some(Endpoint { host: "imap.gmail.com".into(), port: 993, security: Security::Tls }),
            smtp: Some(Endpoint { host: "smtp.gmail.com".into(), port: 465, security: Security::Tls }),
            username: email.clone(),
            pop3: Pop3Policy::default(),
            local_only: false,
            oauth: Some("google".into()),
            pop3_since: None,
        };
        let saved = self
            .storage
            .writer()
            .upsert_account(NewAccount {
                id,
                kind: AccountKind::ImapSmtp,
                display_name: if display_name.trim().is_empty() { email.clone() } else { display_name.trim().to_owned() },
                email_address: email,
                auth_kind: AuthKind::XOAuth2,
                credential_ref: credential_ref.clone(),
                config: serde_json::to_value(&settings).map_err(|e| DomainError::Validation(e.to_string()))?,
            })
            .await;
        if let Err(error) = saved {
            let _ = self.secrets.delete(&credential_key(&credential_ref)?).await;
            return Err(error);
        }
        self.start(id).await?;
        Ok(id)
    }

    fn progress_for(&self, account_id: AccountId) -> Option<mail_protocols::progress::ProgressSink> {
        let ui = self.ui.clone();
        Some(Arc::new(move |p: mail_protocols::progress::SyncProgress| {
            let _ = ui.send(UiEvent::SyncProgress(SyncProgressView { account_id, folder: p.folder, done: p.done, total: p.total, remaining: p.remaining }));
        }))
    }

    fn publish(statuses: &Mutex<HashMap<AccountId, AccountStatus>>, ui: &broadcast::Sender<UiEvent>, status: AccountStatus) {
        statuses.lock().unwrap_or_else(PoisonError::into_inner).insert(status.account_id, status.clone());
        let _ = ui.send(UiEvent::AccountStatus(status));
    }

    /// Tüm hesapların güncel durumu.
    #[must_use]
    pub fn statuses(&self) -> Vec<AccountStatus> {
        self.statuses.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect()
    }

    /// Kayıtlı tüm hesapların işçilerini başlatır. Tek bir hesabın hatası
    /// diğerlerini engellemez; durumuna yazılır.
    ///
    /// # Errors
    /// Hesap listesi okunamazsa.
    pub async fn start_all(&self) -> DomainResult<()> {
        for account in self.storage.read().accounts().await? {
            if let Err(error) = self.start(account.id).await {
                tracing::warn!(account = %account.id, %error, "hesap işçisi başlatılamadı");
                Self::publish(
                    &self.statuses,
                    &self.ui,
                    AccountStatus { account_id: account.id, state: AccountState::Stopped, detail: Some(error.to_string()) },
                );
            }
        }
        Ok(())
    }

    /// Hesabın işçilerini (yeniden) başlatır.
    ///
    /// # Errors
    /// Hesap yoksa, ayar bozuksa veya parola kasada yoksa.
    pub async fn start(&self, account_id: AccountId) -> DomainResult<()> {
        self.stop(account_id).await;
        let record = self
            .storage
            .read()
            .account_record(account_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "account", id: account_id.to_string() })?;
        let settings: MailServerSettings = serde_json::from_value(record.config.clone())
            .map_err(|e| DomainError::Validation(format!("hesap ayarı okunamadı: {e}")))?;
        let status = |state| AccountStatus { account_id, state, detail: None };
        if settings.local_only {
            Self::publish(&self.statuses, &self.ui, status(AccountState::Local));
            return Ok(());
        }
        if !record.enabled {
            Self::publish(&self.statuses, &self.ui, status(AccountState::Stopped));
            return Ok(());
        }
        let oauth_google = record.auth_kind == AuthKind::XOAuth2 && settings.oauth.as_deref() == Some("google");
        if !matches!(record.summary.kind, AccountKind::ImapSmtp | AccountKind::Pop3Smtp) || !(record.auth_kind == AuthKind::Password || oauth_google) {
            Self::publish(&self.statuses, &self.ui, status(AccountState::Unsupported));
            return Ok(());
        }
        let credentials = self.credentials(&record.credential_ref, &settings.username, oauth_google).await?;
        let net = connector().await?;
        let store: Arc<dyn MailSyncStore> = self.storage.clone();
        let cancel = self.cancel.child_token();
        let mut tasks = JoinSet::new();
        let mut wakers = Vec::new();

        let incoming = settings
            .incoming
            .clone()
            .ok_or_else(|| DomainError::Validation("gelen posta sunucusu tanımlı değil".into()))?;
        let status_rx = match record.summary.kind {
            AccountKind::Pop3Smtp => {
                let retention = if settings.pop3.leave_on_server {
                    Pop3Retention::LeaveOnServer { delete_after_days: settings.pop3.delete_after_days, delete_when_removed_locally: false }
                } else {
                    Pop3Retention::DeleteAfterDownload
                };
                let mut sync = Pop3Synchronizer::new(
                    Arc::clone(&store),
                    Arc::clone(&self.clock),
                    account_id,
                    Pop3Options { retention, since_ms: settings.pop3_since, retrieve_skipped: is_gmail_pop(&incoming.host), ..Pop3Options::default() },
                );
                if let Some(progress) = self.progress_for(account_id) {
                    sync = sync.with_progress(progress);
                }
                let connect: Arc<dyn Pop3Connect> = Arc::new(Pop3Connector::new(net.clone(), incoming, credentials.clone()));
                let worker = Pop3Worker::new(connect, sync, Arc::clone(&store), account_id, Pop3WorkerSettings::default(), None).with_schedule(self.schedule.subscribe());
                wakers.push(worker.waker());
                let rx = worker.status();
                let token = cancel.clone();
                tasks.spawn(async move {
                    if let Err(error) = worker.run(token).await {
                        tracing::warn!(account = %account_id, %error, "POP3 işçisi durdu");
                    }
                });
                rx
            }
            _ => {
                let mut sync = ImapSynchronizer::new(Arc::clone(&store), Arc::clone(&self.clock), account_id, SyncOptions::default());
                if let Some(progress) = self.progress_for(account_id) {
                    sync = sync.with_progress(progress);
                }
                let connect: Arc<dyn ImapConnect> = Arc::new(AsyncImapConnector::new(net.clone(), incoming, credentials.clone()));
                let worker = ImapWorker::new(connect, sync, WorkerSettings::default(), None).with_schedule(self.schedule.subscribe());
                wakers.push(worker.waker());
                let rx = worker.status();
                let token = cancel.clone();
                tasks.spawn(async move {
                    if let Err(error) = worker.run(token).await {
                        tracing::warn!(account = %account_id, %error, "IMAP işçisi durdu");
                    }
                });
                rx
            }
        };
        tasks.spawn(watch_status(account_id, status_rx, Arc::clone(&self.statuses), self.ui.clone(), cancel.clone()));

        if let Some(smtp) = settings.smtp.clone() {
            let transport = Arc::new(SmtpSender::new(net, smtp, credentials, None));
            let worker = OutboxWorker::new(Arc::clone(&store), transport, account_id, None);
            let waker = worker.waker();
            self.outbox.register_waker(account_id, Arc::clone(&waker));
            wakers.push(waker);
            let token = cancel.clone();
            tasks.spawn(async move {
                if let Err(error) = worker.run(token).await {
                    tracing::warn!(account = %account_id, %error, "SMTP işçisi durdu");
                }
            });
        }
        self.running.lock().await.insert(account_id, Running { cancel, wakers, tasks });
        Ok(())
    }

    async fn credentials(&self, credential_ref: &str, username: &str, oauth_google: bool) -> DomainResult<Credentials> {
        let key = credential_key(credential_ref)?;
        Ok(if oauth_google {
            let tokens = OAuthTokenManager::new(self.google_flow().await?, Arc::clone(&self.secrets), key, Arc::clone(&self.clock));
            Credentials::OAuth2 { username: username.to_owned(), tokens: Arc::new(tokens) }
        } else {
            let password = self.secrets.get(&key).await?.ok_or_else(|| DomainError::AuthRequired("parola kasada bulunamadı".into()))?;
            Credentials::Password { username: username.to_owned(), password }
        })
    }

    /// IMAP hesabı için anlık bağlantı kurucu (POP3/yerel hesapta `None`).
    async fn imap_connect(&self, account_id: AccountId) -> DomainResult<Option<Arc<dyn ImapConnect>>> {
        let record = self
            .storage
            .read()
            .account_record(account_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "account", id: account_id.to_string() })?;
        if record.summary.kind != AccountKind::ImapSmtp {
            return Ok(None);
        }
        let settings: MailServerSettings = serde_json::from_value(record.config.clone())
            .map_err(|e| DomainError::Validation(format!("hesap ayarı okunamadı: {e}")))?;
        let Some(incoming) = settings.incoming.clone().filter(|_| !settings.local_only) else { return Ok(None) };
        let oauth_google = record.auth_kind == AuthKind::XOAuth2 && settings.oauth.as_deref() == Some("google");
        let credentials = self.credentials(&record.credential_ref, &settings.username, oauth_google).await?;
        Ok(Some(Arc::new(AsyncImapConnector::new(connector().await?, incoming, credentials))))
    }

    /// Yeni klasör. IMAP hesabında ve üst klasör sunucudaysa sunucuda da
    /// oluşturulur; POP3/yerel hesapta yalnız bu bilgisayardadır.
    ///
    /// # Errors
    /// Boş/geçersiz ad, sunucu reddi veya depolama hatası.
    pub async fn create_folder(&self, account_id: AccountId, parent: Option<FolderId>, name: &str) -> DomainResult<FolderId> {
        let name = folder_name(name)?;
        let parent_record = match parent {
            Some(id) => Some(self.folder(id).await?),
            None => None,
        };
        if parent_record.as_ref().is_some_and(|p| p.account_id != account_id) {
            return Err(DomainError::Validation("üst klasör başka bir hesaba ait".into()));
        }
        let parent_remote = parent_record.as_ref().map(|p| p.remote_id.clone());
        let mut remote_id = None;
        // Yerel (sunucuda olmayan) bir klasörün altı da yerel kalır.
        if !matches!(parent_remote, Some(None))
            && let Some(connect) = self.imap_connect(account_id).await?
        {
            let mut session = connect.connect().await?;
            let delimiter = delimiter_of(session.as_mut()).await?;
            let path = match parent_remote.flatten() {
                Some(parent) => format!("{parent}{delimiter}{}", mail_protocols::imap::utf7::encode(&name)),
                None => mail_protocols::imap::utf7::encode(&name),
            };
            session.create_mailbox(&path).await?;
            let _ = session.logout().await;
            remote_id = Some(path);
        }
        let id = FolderId::new();
        self.storage
            .writer()
            .upsert_folder(NewFolder { id, account_id, parent_id: parent, remote_id, name, role: FolderRole::Custom })
            .await?;
        self.sync_now(Some(account_id)).await;
        Ok(id)
    }

    /// Klasörü yeniden adlandırır (yalnız kullanıcı klasörleri).
    ///
    /// # Errors
    /// Sistem klasörü, boş ad, sunucu reddi veya depolama hatası.
    pub async fn rename_folder(&self, id: FolderId, name: &str) -> DomainResult<()> {
        let name = folder_name(name)?;
        let folder = self.folder(id).await?;
        if folder.role != FolderRole::Custom {
            return Err(DomainError::Validation("sistem klasörleri yeniden adlandırılamaz".into()));
        }
        let mut renamed: Vec<(FolderRecord, Option<String>)> = Vec::new();
        if let Some(old_path) = folder.remote_id.clone()
            && let Some(connect) = self.imap_connect(folder.account_id).await?
        {
            let mut session = connect.connect().await?;
            let delimiter = delimiter_of(session.as_mut()).await?;
            let new_path = match old_path.rfind(delimiter.as_str()) {
                Some(cut) if !delimiter.is_empty() => format!("{}{delimiter}{}", old_path.get(..cut).unwrap_or_default(), mail_protocols::imap::utf7::encode(&name)),
                _ => mail_protocols::imap::utf7::encode(&name),
            };
            session.rename_mailbox(&old_path, &new_path).await?;
            let _ = session.logout().await;
            // Alt klasörlerin sunucu yolları da değişir.
            for child in self.storage.read().folder_subtree(id).await?.into_iter().skip(1) {
                let path = child.remote_id.as_deref().and_then(|p| p.strip_prefix(old_path.as_str())).map(|rest| format!("{new_path}{rest}"));
                renamed.push((child, path));
            }
            renamed.insert(0, (FolderRecord { name: name.clone(), ..folder.clone() }, Some(new_path)));
        } else {
            renamed.push((FolderRecord { name: name.clone(), ..folder.clone() }, folder.remote_id.clone()));
        }
        for (record, remote_id) in renamed {
            self.storage
                .writer()
                .upsert_folder(NewFolder { id: record.id, account_id: record.account_id, parent_id: record.parent_id, remote_id, name: record.name, role: record.role })
                .await?;
        }
        Ok(())
    }

    /// Klasörü alt klasörleriyle siler. Bu bilgisayardaki klasörlerin
    /// iletileri Silinmiş Öğeler'e taşınır; sunucudaki (IMAP) klasör sunucudan
    /// da silinir.
    ///
    /// # Errors
    /// Sistem klasörü, sunucu reddi veya depolama hatası.
    pub async fn delete_folder(&self, id: FolderId) -> DomainResult<()> {
        let folder = self.folder(id).await?;
        if folder.role != FolderRole::Custom {
            return Err(DomainError::Validation("sistem klasörleri silinemez".into()));
        }
        let subtree = self.storage.read().folder_subtree(id).await?;
        // Gmail'in sistem klasörleri ([Gmail]/Tüm Postalar, Çöp Kutusu …) özel
        // rol taşımasa da silinmez: silmek Gmail'de iletileri etkileyebilir.
        if subtree.iter().filter_map(|f| f.remote_id.as_deref()).any(is_gmail_system_path) {
            return Err(DomainError::Validation("Gmail sistem klasörleri silinemez".into()));
        }
        let remote: Vec<&FolderRecord> = subtree.iter().filter(|f| f.remote_id.is_some()).collect();
        if !remote.is_empty()
            && let Some(connect) = self.imap_connect(folder.account_id).await?
        {
            let mut session = connect.connect().await?;
            // Önce en derindekiler.
            for f in remote.iter().rev() {
                if let Some(path) = f.remote_id.as_deref() {
                    session.delete_mailbox(path).await?;
                }
            }
            let _ = session.logout().await;
        }
        let trash = self
            .storage
            .read()
            .folder_tree(folder.account_id)
            .await?
            .into_iter()
            .find(|f| f.role == FolderRole::Trash)
            .map(|f| f.id);
        if let Some(trash) = trash {
            for local in subtree.iter().filter(|f| f.remote_id.is_none()) {
                let ids = self.storage.read().messages_in_folder(local.id).await?;
                for chunk in ids.chunks(500) {
                    self.storage.writer().move_messages(chunk.to_vec(), trash).await?;
                }
            }
        }
        self.storage.writer().delete_folder(id).await
    }

    async fn folder(&self, id: FolderId) -> DomainResult<FolderRecord> {
        self.storage
            .read()
            .folder_record(id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "folder", id: id.to_string() })
    }

    /// Hesabın işçilerini durdurur ve bitmelerini bekler.
    pub async fn stop(&self, account_id: AccountId) {
        let running = self.running.lock().await.remove(&account_id);
        if let Some(mut running) = running {
            running.cancel.cancel();
            while running.tasks.join_next().await.is_some() {}
        }
    }

    /// Tüm işçileri durdurur.
    pub async fn stop_all(&self) {
        let all: Vec<_> = self.running.lock().await.drain().collect();
        for (_, mut running) in all {
            running.cancel.cancel();
            while running.tasks.join_next().await.is_some() {}
        }
    }

    /// "Gönder/Al": hesabın (ya da hepsinin) işçilerini uyandırır.
    pub async fn sync_now(&self, account_id: Option<AccountId>) {
        for (id, running) in self.running.lock().await.iter() {
            if account_id.is_none_or(|wanted| wanted == *id) {
                running.wakers.iter().for_each(|w| w.notify_one());
            }
        }
    }

    /// Sunucu ayarlarını sınar: gelen sunucuda oturum açar, SMTP'de kimlik
    /// doğrular. Hiçbir şey kaydetmez.
    ///
    /// # Errors
    /// Ayar eksikse, bağlantı veya oturum açma başarısızsa (anlaşılır metinle).
    pub async fn test(&self, draft: &AccountDraft, password: &Secret) -> DomainResult<()> {
        validate_endpoint("Gelen posta", &draft.incoming)?;
        validate_endpoint("Giden posta", &draft.smtp)?;
        let username = if draft.username.trim().is_empty() { draft.email_address.trim().to_owned() } else { draft.username.trim().to_owned() };
        let credentials = Credentials::Password { username, password: password.duplicate() };
        let net = connector().await?;
        match draft.kind {
            AccountKind::Pop3Smtp => {
                let mut session = Pop3Connector::new(net.clone(), draft.incoming.clone(), credentials.clone()).connect().await?;
                let _ = session.quit().await;
            }
            AccountKind::ImapSmtp => {
                let mut session = AsyncImapConnector::new(net.clone(), draft.incoming.clone(), credentials.clone()).connect().await?;
                let _ = session.logout().await;
            }
            other => return Err(DomainError::Validation(format!("bu sürümde desteklenmeyen hesap türü: {other}"))),
        }
        let smtp = SmtpConnection::open(&net, &draft.smtp, &credentials).await?;
        smtp.quit().await;
        Ok(())
    }

    /// Hesabı sınar, kaydeder, parolayı kasaya yazar ve işçileri başlatır.
    ///
    /// # Errors
    /// Sınama veya kayıt hatası; sınama başarısızsa hiçbir şey kaydedilmez.
    pub async fn add(&self, draft: AccountDraft, password: Secret) -> DomainResult<AccountId> {
        if draft.email_address.trim().is_empty() || !draft.email_address.contains('@') {
            return Err(DomainError::Validation("geçerli bir e-posta adresi girin".into()));
        }
        self.test(&draft, &password).await?;
        let id = AccountId::new();
        let credential_ref = format!("account:{id}");
        self.secrets.set(&credential_key(&credential_ref)?, &password).await?;
        let username = if draft.username.trim().is_empty() { draft.email_address.trim().to_owned() } else { draft.username.trim().to_owned() };
        let settings = MailServerSettings {
            incoming: Some(draft.incoming),
            smtp: Some(draft.smtp),
            username,
            pop3: draft.pop3,
            local_only: false,
            oauth: None,
            pop3_since: draft.pop3_since,
        };
        let saved = self
            .storage
            .writer()
            .upsert_account(NewAccount {
                id,
                kind: draft.kind,
                display_name: if draft.display_name.trim().is_empty() { draft.email_address.trim().to_owned() } else { draft.display_name.trim().to_owned() },
                email_address: draft.email_address.trim().to_owned(),
                auth_kind: AuthKind::Password,
                credential_ref: credential_ref.clone(),
                config: serde_json::to_value(&settings).map_err(|e| DomainError::Validation(e.to_string()))?,
            })
            .await;
        if let Err(error) = saved {
            let _ = self.secrets.delete(&credential_key(&credential_ref)?).await;
            return Err(error);
        }
        self.start(id).await?;
        Ok(id)
    }

    /// Sunucuya bağlanmayan "Yerel Klasörler" hesabını döndürür (yoksa
    /// oluşturur). PST arşivleri hesap seçilmeden buraya aktarılır.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn local_account(&self) -> DomainResult<AccountId> {
        for account in self.storage.read().accounts().await? {
            if let Some(record) = self.storage.read().account_record(account.id).await?
                && record.config.get("local_only").and_then(serde_json::Value::as_bool) == Some(true)
            {
                return Ok(account.id);
            }
        }
        let id = AccountId::new();
        let settings = MailServerSettings {
            incoming: None,
            smtp: None,
            username: String::new(),
            pop3: Pop3Policy::default(),
            local_only: true,
            oauth: None,
            pop3_since: None,
        };
        self.storage
            .writer()
            .upsert_account(NewAccount {
                id,
                kind: AccountKind::Pop3Smtp,
                display_name: "Yerel Klasörler".into(),
                email_address: "local@rustlook.local".into(),
                auth_kind: AuthKind::Password,
                credential_ref: format!("local:{id}"),
                config: serde_json::to_value(&settings).map_err(|e| DomainError::Validation(e.to_string()))?,
            })
            .await?;
        Self::publish(&self.statuses, &self.ui, AccountStatus { account_id: id, state: AccountState::Local, detail: None });
        Ok(id)
    }

    /// Hesabı ve yerel verisini siler, parolasını kasadan kaldırır.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn remove(&self, account_id: AccountId) -> DomainResult<()> {
        self.stop(account_id).await;
        let record = self.storage.read().account_record(account_id).await?;
        self.storage.writer().delete_account(account_id).await?;
        if let Some(record) = record {
            let _ = self.secrets.delete(&credential_key(&record.credential_ref)?).await;
        }
        self.statuses.lock().unwrap_or_else(PoisonError::into_inner).remove(&account_id);
        Ok(())
    }

    /// Kayıtlı hesabın sunucu ayarları (parolasız).
    ///
    /// # Errors
    /// Depolama hatası veya bozuk ayar.
    pub async fn settings(&self, account_id: AccountId) -> DomainResult<Option<MailServerSettings>> {
        let Some(record) = self.storage.read().account_record(account_id).await? else { return Ok(None) };
        serde_json::from_value(record.config).map(Some).map_err(|e| DomainError::Validation(e.to_string()))
    }
}

/// Varsayılan bağlantı güvenliği için yardımcı (UI dışı çağıranlar).
#[must_use]
pub const fn default_security(port: u16) -> Security {
    match port {
        993 | 995 | 465 => Security::Tls,
        _ => Security::StartTls,
    }
}

async fn watch_status(
    account_id: AccountId,
    mut rx: watch::Receiver<WorkerStatus>,
    statuses: Arc<Mutex<HashMap<AccountId, AccountStatus>>>,
    ui: broadcast::Sender<UiEvent>,
    cancel: CancellationToken,
) {
    loop {
        let status = map_status(account_id, &rx.borrow_and_update());
        AccountManager::publish(&statuses, &ui, status);
        tokio::select! {
            () = cancel.cancelled() => break,
            changed = rx.changed() => if changed.is_err() { break },
        }
    }
}

/// Gmail'in kendi klasör ağacı (`[Gmail]/…`, eski adıyla `[Google Mail]/…`).
fn is_gmail_system_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    ["[gmail]", "[google mail]"].iter().any(|root| lower == *root || lower.starts_with(&format!("{root}/")))
}
