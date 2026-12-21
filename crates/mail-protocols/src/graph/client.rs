//! [`GraphApi`] portunun reqwest üzerindeki uygulaması.
//!
//! - Değişmez kimlikler (`Prefer: IdType="ImmutableId"`): ileti taşınınca kimlik değişmez.
//! - Kısıtlama (429/503): `Retry-After` kısa ise beklenip yeniden denenir.
//! - 401: token geçersiz kılınır ve bir kez yenilenmiş token'la denenir.
//! - Sunucunun verdiği `nextLink`/`deltaLink` yalnızca aynı kökendeyse izlenir
//!   (token başka bir sunucuya sızmaz).
//! - MIME indirme ve gönderim akış halindedir; ileti belleğe alınmaz.

use super::api::{DeltaNext, FolderPage, GraphApi, GraphFolder, GraphItem, MessagePage};
use crate::auth::AccessTokenSource;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::TryStreamExt;
use rustlook_core::model::{FlagChange, FolderRole, MessageFlags};
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::{DomainError, DomainResult};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use url::Url;
use zeroize::Zeroizing;

/// Microsoft Graph v1.0 kökü.
pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0/";

/// `sendMail` MIME isteği 4 MB ile sınırlıdır; base64 4/3 büyüttüğü için ham sınır.
pub const MAX_MIME_SEND: u64 = 3 * 1024 * 1024 - 64 * 1024;

const IMMUTABLE_IDS: &str = "IdType=\"ImmutableId\"";
const MESSAGE_FIELDS: &str = "id,isRead,isDraft,flag,receivedDateTime";
const MAX_ATTEMPTS: u32 = 4;
const ERROR_BODY_LIMIT: usize = 2048;
/// base64 parçası: 3'ün katı olmalı.
const SEND_CHUNK: usize = 48 * 1024;

const WELL_KNOWN: &[(&str, FolderRole)] = &[
    ("inbox", FolderRole::Inbox),
    ("sentitems", FolderRole::Sent),
    ("drafts", FolderRole::Drafts),
    ("deleteditems", FolderRole::Trash),
    ("junkemail", FolderRole::Junk),
    ("archive", FolderRole::Archive),
    ("outbox", FolderRole::Outbox),
];

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Page<T> {
    #[serde(default = "Vec::new")]
    value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    delta_link: Option<String>,
}

#[derive(Deserialize)]
struct FolderJson {
    id: String,
    #[serde(rename = "parentFolderId")]
    parent_id: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    #[serde(rename = "@removed")]
    removed: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct FlagJson {
    #[serde(rename = "flagStatus")]
    status: Option<String>,
}

#[derive(Deserialize)]
struct MessageJson {
    id: String,
    #[serde(rename = "isRead")]
    is_read: Option<bool>,
    #[serde(rename = "isDraft")]
    is_draft: Option<bool>,
    flag: Option<FlagJson>,
    #[serde(rename = "receivedDateTime")]
    received: Option<String>,
    #[serde(rename = "@removed")]
    removed: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct IdJson {
    id: String,
}

fn next_of<T>(page: &Page<T>) -> DomainResult<DeltaNext> {
    match (&page.next_link, &page.delta_link) {
        (Some(next), _) => Ok(DeltaNext::More(next.clone())),
        (None, Some(delta)) => Ok(DeltaNext::Done(delta.clone())),
        (None, None) => Err(DomainError::Integrity("Graph delta yanıtında devam bağlantısı yok".into())),
    }
}

fn network(text: String) -> DomainError {
    DomainError::Network(text)
}

/// Microsoft Graph istemcisi.
pub struct GraphClient {
    http: reqwest::Client,
    base: Url,
    tokens: Arc<dyn AccessTokenSource>,
    page_size: u32,
    max_retry_after: Duration,
}

impl std::fmt::Debug for GraphClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphClient")
            .field("base", &self.base.as_str())
            .field("page_size", &self.page_size)
            .finish_non_exhaustive()
    }
}

impl GraphClient {
    /// Yeni istemci. `base` HTTPS olmalıdır (testler için yalnızca loopback'te HTTP).
    ///
    /// # Errors
    /// Geçersiz veya güvensiz kök adres.
    pub fn new(http: reqwest::Client, base: &str, tokens: Arc<dyn AccessTokenSource>) -> DomainResult<Self> {
        let mut base = Url::parse(base).map_err(|e| DomainError::Validation(format!("Graph adresi: {e}")))?;
        let loopback = matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if base.scheme() != "https" && !(base.scheme() == "http" && loopback) {
            return Err(DomainError::Validation("Graph adresi HTTPS olmalı".into()));
        }
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        Ok(Self {
            http,
            base,
            tokens,
            page_size: 100,
            max_retry_after: Duration::from_secs(30),
        })
    }

    /// Delta sayfa boyutu (`Prefer: odata.maxpagesize`).
    #[must_use]
    pub const fn with_page_size(mut self, page_size: u32) -> Self {
        self.page_size = page_size;
        self
    }

    /// Bu süreden uzun `Retry-After` beklenmez; hata olarak döner ve kuyruk sonra dener.
    #[must_use]
    pub const fn with_max_retry_after(mut self, limit: Duration) -> Self {
        self.max_retry_after = limit;
        self
    }

    pub(super) fn url(&self, segments: &[&str]) -> DomainResult<Url> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| DomainError::Integrity("Graph kök adresi yol alamaz".into()))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    /// Sunucunun verdiği bağlantı yalnızca aynı kök altındaysa izlenir.
    fn check_link(&self, link: &str) -> DomainResult<Url> {
        let url = Url::parse(link).map_err(|e| DomainError::Integrity(format!("Graph bağlantısı: {e}")))?;
        let same_origin = url.origin() == self.base.origin() && url.path().starts_with(self.base.path());
        if same_origin {
            Ok(url)
        } else {
            Err(DomainError::Integrity("Graph başka bir sunucuya yönlendirdi; izlenmedi".into()))
        }
    }

    pub(super) async fn authorization(&self) -> DomainResult<HeaderValue> {
        let token = self.tokens.access_token().await?;
        let text = Zeroizing::new(format!("Bearer {}", token.expose_text()?));
        let mut value =
            HeaderValue::from_str(&text).map_err(|_| DomainError::Validation("erişim token'ı geçersiz karakter içeriyor".into()))?;
        value.set_sensitive(true);
        Ok(value)
    }

    fn retry_after(response: &Response) -> Duration {
        response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(Duration::from_secs(5), Duration::from_secs)
    }

    async fn error_from(context: &str, response: Response) -> DomainError {
        let status = response.status();
        let mut body = response.text().await.unwrap_or_default();
        body.truncate(body.char_indices().nth(ERROR_BODY_LIMIT).map_or(body.len(), |(i, _)| i));
        let text = format!("Graph {context}: HTTP {status}: {body}");
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => DomainError::AuthRequired(text),
            StatusCode::NOT_FOUND => DomainError::NotFound {
                entity: "graph",
                id: context.to_owned(),
            },
            // 410: delta imlecinin süresi doldu; çağıran imleci sıfırlar.
            StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED | StatusCode::GONE => DomainError::Conflict(text),
            s if s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS || s == StatusCode::REQUEST_TIMEOUT => {
                DomainError::Network(text)
            }
            _ => DomainError::Validation(text),
        }
    }

    /// İsteği yeniden denemelerle çalıştırır. `make` her denemede isteği yeniden kurar.
    pub(super) async fn execute<F>(&self, context: &str, make: F) -> DomainResult<Response>
    where
        F: Fn() -> RequestBuilder + Send + Sync,
    {
        let mut refreshed = false;
        for _ in 0..MAX_ATTEMPTS {
            let response = make()
                .header(AUTHORIZATION, self.authorization().await?)
                .send()
                .await
                .map_err(|e| network(format!("Graph {context}: {e}")))?;
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            if status == StatusCode::UNAUTHORIZED && !refreshed {
                self.tokens.invalidate().await;
                refreshed = true;
                continue;
            }
            if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
                let wait = Self::retry_after(&response);
                if wait <= self.max_retry_after {
                    tracing::debug!(?wait, context, "Graph kısıtlaması; bekleniyor");
                    tokio::time::sleep(wait).await;
                    continue;
                }
            }
            if status == StatusCode::UNAUTHORIZED {
                self.tokens.invalidate().await;
            }
            return Err(Self::error_from(context, response).await);
        }
        Err(network(format!("Graph {context}: yeniden deneme sınırı aşıldı")))
    }

    pub(super) fn post(&self, url: Url) -> RequestBuilder {
        self.http.post(url)
    }

    fn get(&self, url: Url, max_page: bool) -> RequestBuilder {
        let prefer = if max_page {
            format!("odata.maxpagesize={}, {IMMUTABLE_IDS}", self.page_size)
        } else {
            IMMUTABLE_IDS.to_owned()
        };
        self.http.get(url).header("Prefer", prefer)
    }

    pub(super) async fn json<T: for<'de> Deserialize<'de>>(context: &str, response: Response) -> DomainResult<T> {
        response
            .json::<T>()
            .await
            .map_err(|e| DomainError::Integrity(format!("Graph {context} yanıtı: {e}")))
    }
}

fn flags_of(message: &MessageJson) -> MessageFlags {
    MessageFlags {
        read: message.is_read.unwrap_or(false),
        flagged: message.flag.as_ref().and_then(|f| f.status.as_deref()) == Some("flagged"),
        draft: message.is_draft.unwrap_or(false),
        ..MessageFlags::default()
    }
}

fn parse_time(text: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text?).ok().map(|d| d.timestamp_millis())
}

/// `reader`'ı base64'e çevirerek akıtan istek gövdesi.
fn base64_body(reader: BoxedAsyncRead) -> reqwest::Body {
    let stream = futures::stream::try_unfold((reader, false), |(mut reader, finished)| async move {
        if finished {
            return Ok::<_, std::io::Error>(None);
        }
        let mut buffer = vec![0_u8; SEND_CHUNK];
        let mut filled = 0;
        while filled < SEND_CHUNK {
            let Some(rest) = buffer.get_mut(filled..) else { break };
            let read = reader.read(rest).await?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled == 0 {
            return Ok(None);
        }
        let encoded = BASE64.encode(buffer.get(..filled).unwrap_or_default());
        Ok(Some((bytes::Bytes::from(encoded), (reader, filled < SEND_CHUNK))))
    });
    reqwest::Body::wrap_stream(stream)
}

#[async_trait::async_trait]
impl GraphApi for GraphClient {
    async fn folder_delta(&self, link: Option<&str>) -> DomainResult<FolderPage> {
        let url = match link {
            Some(link) => self.check_link(link)?,
            None => {
                let mut url = self.url(&["me", "mailFolders", "delta"])?;
                url.query_pairs_mut().append_pair("$select", "id,displayName,parentFolderId");
                url
            }
        };
        let response = self.execute("klasör deltası", || self.get(url.clone(), true)).await?;
        let page: Page<FolderJson> = Self::json("klasör deltası", response).await?;
        let next = next_of(&page)?;
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        for folder in page.value {
            if folder.removed.is_some() {
                removed.push(folder.id);
            } else {
                changed.push(GraphFolder {
                    display_name: folder.display_name.unwrap_or_else(|| folder.id.clone()),
                    id: folder.id,
                    parent_id: folder.parent_id,
                });
            }
        }
        Ok(FolderPage { changed, removed, next })
    }

    async fn well_known_folders(&self) -> DomainResult<Vec<(FolderRole, String)>> {
        let mut out = Vec::new();
        for (name, role) in WELL_KNOWN {
            let mut url = self.url(&["me", "mailFolders", name])?;
            url.query_pairs_mut().append_pair("$select", "id");
            match self.execute("bilinen klasör", || self.get(url.clone(), false)).await {
                Ok(response) => out.push((*role, Self::json::<IdJson>("bilinen klasör", response).await?.id)),
                // Arşiv gibi klasörler her posta kutusunda yoktur.
                Err(DomainError::NotFound { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(out)
    }

    async fn message_delta(&self, folder_id: &str, link: Option<&str>, since: Option<i64>) -> DomainResult<MessagePage> {
        let url = match link {
            Some(link) => self.check_link(link)?,
            None => {
                let mut url = self.url(&["me", "mailFolders", folder_id, "messages", "delta"])?;
                url.query_pairs_mut().append_pair("$select", MESSAGE_FIELDS);
                if let Some(since) = since.and_then(chrono::DateTime::from_timestamp_millis) {
                    let filter = format!("receivedDateTime ge {}", since.format("%Y-%m-%dT%H:%M:%SZ"));
                    url.query_pairs_mut().append_pair("$filter", &filter);
                }
                url
            }
        };
        let response = self.execute("ileti deltası", || self.get(url.clone(), true)).await?;
        let page: Page<MessageJson> = Self::json("ileti deltası", response).await?;
        let next = next_of(&page)?;
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        for message in page.value {
            if message.removed.is_some() {
                removed.push(message.id);
            } else {
                changed.push(GraphItem {
                    flags: flags_of(&message),
                    received_at: parse_time(message.received.as_deref()),
                    id: message.id,
                });
            }
        }
        Ok(MessagePage { changed, removed, next })
    }

    async fn download_mime(&self, message_id: &str) -> DomainResult<BoxedAsyncRead> {
        let url = self.url(&["me", "messages", message_id, "$value"])?;
        let response = self.execute("MIME indirme", || self.get(url.clone(), false)).await?;
        let stream = response.bytes_stream().map_err(std::io::Error::other);
        Ok(Box::pin(tokio_util::io::StreamReader::new(stream)))
    }

    async fn update_flags(&self, message_id: &str, change: &FlagChange) -> DomainResult<()> {
        let mut body = serde_json::Map::new();
        if let Some(read) = change.read {
            body.insert("isRead".into(), serde_json::Value::Bool(read));
        }
        if let Some(flagged) = change.flagged {
            let status = if flagged { "flagged" } else { "notFlagged" };
            body.insert("flag".into(), serde_json::json!({ "flagStatus": status }));
        }
        if body.is_empty() {
            return Ok(());
        }
        let url = self.url(&["me", "messages", message_id])?;
        let body = serde_json::Value::Object(body);
        self.execute("bayrak güncelleme", || {
            self.http.request(Method::PATCH, url.clone()).header("Prefer", IMMUTABLE_IDS).json(&body)
        })
        .await?;
        Ok(())
    }

    async fn move_message(&self, message_id: &str, destination_folder_id: &str) -> DomainResult<String> {
        let url = self.url(&["me", "messages", message_id, "move"])?;
        let body = serde_json::json!({ "destinationId": destination_folder_id });
        let response = self
            .execute("taşıma", || self.http.post(url.clone()).header("Prefer", IMMUTABLE_IDS).json(&body))
            .await?;
        Ok(Self::json::<IdJson>("taşıma", response).await?.id)
    }

    async fn send_mime(&self, message: BoxedAsyncRead, size: u64) -> DomainResult<()> {
        if size > MAX_MIME_SEND {
            return Err(DomainError::Validation(format!(
                "Graph MIME gönderimi ~3 MB ile sınırlı (ileti {size} bayt); bu hesap için SMTP gönderimi kullanılmalı"
            )));
        }
        let url = self.url(&["me", "sendMail"])?;
        // Akış gövdesi yeniden kurulamaz: tek deneme; geçici hatada kuyruk yeniden dener.
        let response = self
            .http
            .post(url)
            .header(AUTHORIZATION, self.authorization().await?)
            .header(CONTENT_TYPE, "text/plain")
            .body(base64_body(message))
            .send()
            .await
            .map_err(|e| network(format!("Graph gönderim: {e}")))?;
        if response.status().is_success() {
            return Ok(());
        }
        if response.status() == StatusCode::UNAUTHORIZED {
            self.tokens.invalidate().await;
            return Err(network("Graph gönderim: token yenilenecek".into()));
        }
        Err(Self::error_from("gönderim", response).await)
    }
}
