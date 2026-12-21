//! [`EwsApi`] portunun reqwest üzerindeki uygulaması (SOAP 1.1, Exchange 2013+).
//!
//! Kimlik doğrulama: OAuth2 taşıyıcı token (Hybrid Modern Auth) veya HTTPS
//! üzerinden Basic. NTLM/Kerberos desteklenmez. Uç nokta HTTPS olmalıdır
//! (testler için yalnızca loopback'te HTTP).

use super::api::{EwsApi, EwsFolder, EwsItem, HierarchyPage, ItemsPage};
use super::mime;
use super::soap::{self, Element, envelope, escape};
use crate::auth::AccessTokenSource;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rustlook_core::model::{FlagChange, FolderRole, MessageFlags};
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Response, StatusCode};
use std::sync::Arc;
use tokio::io::AsyncWrite;
use url::Url;
use zeroize::Zeroizing;

const MAX_CHANGES: u32 = 256;
const XML: &str = "text/xml; charset=utf-8";

const DISTINGUISHED: &[(&str, FolderRole)] = &[
    ("inbox", FolderRole::Inbox),
    ("sentitems", FolderRole::Sent),
    ("drafts", FolderRole::Drafts),
    ("deleteditems", FolderRole::Trash),
    ("junkemail", FolderRole::Junk),
    ("outbox", FolderRole::Outbox),
    ("archivemsgfolderroot", FolderRole::Archive),
];

/// EWS kimlik bilgisi.
pub enum EwsAuth {
    /// OAuth2 erişim token'ı.
    Bearer(Arc<dyn AccessTokenSource>),
    /// HTTP Basic (yalnızca HTTPS üzerinde).
    Basic {
        /// Kullanıcı adı (`DOMAIN\kullanıcı` veya UPN).
        username: String,
        /// Parola.
        password: Secret,
    },
}

impl std::fmt::Debug for EwsAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bearer(_) => f.write_str("EwsAuth::Bearer"),
            Self::Basic { username, .. } => f.debug_struct("EwsAuth::Basic").field("username", username).finish_non_exhaustive(),
        }
    }
}

/// EWS istemcisi.
pub struct EwsClient {
    http: reqwest::Client,
    endpoint: Url,
    auth: EwsAuth,
}

impl std::fmt::Debug for EwsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EwsClient")
            .field("endpoint", &self.endpoint.as_str())
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

fn integrity(text: &str) -> DomainError {
    DomainError::Integrity(format!("EWS yanıtı: {text}"))
}

fn parse_time(text: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text?).ok().map(|d| d.timestamp_millis())
}

fn id_attr(element: &Element, child: &str) -> Option<String> {
    element.child(child).and_then(|c| c.attr("Id")).map(str::to_owned)
}

/// `Create`/`Update` değişikliğinin içindeki öğe (Message, MeetingRequest, ...).
fn changed_item(change: &Element) -> Option<EwsItem> {
    let item = change.children.iter().find(|c| c.child("ItemId").is_some())?;
    item_of(item)
}

const ITEM_PROPERTIES: &str = "<t:AdditionalProperties>\
     <t:FieldURI FieldURI=\"message:IsRead\"/><t:FieldURI FieldURI=\"item:Flag\"/>\
     <t:FieldURI FieldURI=\"item:IsDraft\"/><t:FieldURI FieldURI=\"item:DateTimeReceived\"/>\
     </t:AdditionalProperties>";

/// Öğe (`t:Message` vb.) öğesinden durum.
fn item_of(item: &Element) -> Option<EwsItem> {
    Some(EwsItem {
        id: id_attr(item, "ItemId")?,
        flags: MessageFlags {
            read: item.child_text("IsRead") == Some("true"),
            flagged: item.path(&["Flag", "FlagStatus"]).map(|e| e.text.as_str()) == Some("Flagged"),
            draft: item.child_text("IsDraft") == Some("true"),
            ..MessageFlags::default()
        },
        received_at: parse_time(item.child_text("DateTimeReceived")),
    })
}

impl EwsClient {
    /// Yeni istemci; `endpoint` genellikle `https://posta.kurum/EWS/Exchange.asmx`.
    ///
    /// # Errors
    /// Geçersiz veya güvensiz adres.
    pub fn new(http: reqwest::Client, endpoint: &str, auth: EwsAuth) -> DomainResult<Self> {
        let endpoint = Url::parse(endpoint).map_err(|e| DomainError::Validation(format!("EWS adresi: {e}")))?;
        let loopback = matches!(endpoint.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if endpoint.scheme() != "https" && !(endpoint.scheme() == "http" && loopback) {
            return Err(DomainError::Validation("EWS adresi HTTPS olmalı".into()));
        }
        Ok(Self { http, endpoint, auth })
    }

    async fn authorization(&self) -> DomainResult<HeaderValue> {
        let text = match &self.auth {
            EwsAuth::Bearer(tokens) => {
                let token = tokens.access_token().await?;
                Zeroizing::new(format!("Bearer {}", token.expose_text()?))
            }
            EwsAuth::Basic { username, password } => {
                let mut raw = Zeroizing::new(Vec::with_capacity(username.len() + password.len() + 1));
                raw.extend_from_slice(username.as_bytes());
                raw.push(b':');
                raw.extend_from_slice(password.expose());
                Zeroizing::new(format!("Basic {}", BASE64.encode(raw.as_slice())))
            }
        };
        let mut value = HeaderValue::from_str(&text).map_err(|_| DomainError::Validation("kimlik bilgisi geçersiz karakter içeriyor".into()))?;
        value.set_sensitive(true);
        Ok(value)
    }

    async fn invalidate(&self) {
        if let EwsAuth::Bearer(tokens) = &self.auth {
            tokens.invalidate().await;
        }
    }

    async fn status_error(context: &str, response: Response) -> DomainError {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        // SOAP hataları HTTP 500 ile gelir; içindeki ResponseCode daha anlamlıdır.
        if let Ok(root) = soap::parse(&body)
            && let Err(error) = soap::response_message(&root)
        {
            return error;
        }
        let text = format!("EWS {context}: HTTP {status}");
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => DomainError::AuthRequired(text),
            s if s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS => DomainError::Network(text),
            _ => DomainError::Validation(text),
        }
    }

    /// Küçük bir isteği gönderir; 401'de (OAuth) bir kez yenilenmiş token'la dener.
    async fn call(&self, context: &str, body: &str) -> DomainResult<Response> {
        let xml = envelope(body);
        for attempt in 0..2 {
            let response = self
                .http
                .post(self.endpoint.clone())
                .header(CONTENT_TYPE, XML)
                .header(AUTHORIZATION, self.authorization().await?)
                .body(xml.clone())
                .send()
                .await
                .map_err(|e| DomainError::Network(format!("EWS {context}: {e}")))?;
            if response.status().is_success() {
                return Ok(response);
            }
            if response.status() == StatusCode::UNAUTHORIZED {
                self.invalidate().await;
                if attempt == 0 && matches!(self.auth, EwsAuth::Bearer(_)) {
                    continue;
                }
            }
            return Err(Self::status_error(context, response).await);
        }
        Err(DomainError::AuthRequired(format!("EWS {context}: kimlik reddedildi")))
    }

    pub(super) async fn call_dom(&self, context: &str, body: &str) -> DomainResult<Element> {
        let response = self.call(context, body).await?;
        if response.content_length().is_some_and(|n| n > soap::MAX_RESPONSE as u64) {
            return Err(DomainError::Integrity(format!("EWS {context} yanıtı çok büyük")));
        }
        let text = response
            .text()
            .await
            .map_err(|e| DomainError::Network(format!("EWS {context}: {e}")))?;
        soap::parse(&text)
    }
}

#[async_trait::async_trait]
impl EwsApi for EwsClient {
    async fn sync_hierarchy(&self, state: Option<&str>) -> DomainResult<HierarchyPage> {
        let state = state.map(|s| format!("<m:SyncState>{}</m:SyncState>", escape(s))).unwrap_or_default();
        let body = format!(
            "<m:SyncFolderHierarchy><m:FolderShape><t:BaseShape>AllProperties</t:BaseShape></m:FolderShape>{state}</m:SyncFolderHierarchy>"
        );
        let root = self.call_dom("SyncFolderHierarchy", &body).await?;
        let message = soap::response_message(&root)?;
        let mut page = HierarchyPage {
            changed: Vec::new(),
            removed: Vec::new(),
            sync_state: message.child_text("SyncState").ok_or_else(|| integrity("SyncState yok"))?.to_owned(),
            last_page: message.child_text("IncludesLastFolderInRange") != Some("false"),
        };
        for change in message.child("Changes").map(|c| c.children.as_slice()).unwrap_or_default() {
            match change.name.as_str() {
                "Create" | "Update" => {
                    let Some(folder) = change.children.first() else { continue };
                    let Some(id) = id_attr(folder, "FolderId") else { continue };
                    page.changed.push(EwsFolder {
                        id,
                        parent_id: id_attr(folder, "ParentFolderId"),
                        display_name: folder.child_text("DisplayName").unwrap_or_default().to_owned(),
                        folder_class: folder.child_text("FolderClass").map(str::to_owned),
                    });
                }
                "Delete" => {
                    if let Some(id) = change.child("FolderId").and_then(|f| f.attr("Id")) {
                        page.removed.push(id.to_owned());
                    }
                }
                _ => {}
            }
        }
        Ok(page)
    }

    async fn distinguished_folders(&self) -> DomainResult<Vec<(FolderRole, String)>> {
        let ids: String = DISTINGUISHED
            .iter()
            .map(|(name, _)| format!("<t:DistinguishedFolderId Id=\"{name}\"/>"))
            .collect();
        let body = format!(
            "<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds>{ids}</m:FolderIds></m:GetFolder>"
        );
        let root = self.call_dom("GetFolder", &body).await?;
        let messages = root.find("ResponseMessages").ok_or_else(|| integrity("ResponseMessages yok"))?;
        let mut out = Vec::new();
        // Yanıtlar istek sırasıyladır; posta kutusunda olmayan klasör hata döner ve atlanır.
        for ((_, role), message) in DISTINGUISHED.iter().zip(&messages.children) {
            if message.attr("ResponseClass") == Some("Error") {
                continue;
            }
            if let Some(id) = message.find("FolderId").and_then(|f| f.attr("Id")) {
                out.push((*role, id.to_owned()));
            }
        }
        Ok(out)
    }

    async fn sync_items(&self, folder_id: &str, state: Option<&str>) -> DomainResult<ItemsPage> {
        let state = state.map(|s| format!("<m:SyncState>{}</m:SyncState>", escape(s))).unwrap_or_default();
        let body = format!(
            "<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape>{ITEM_PROPERTIES}\
             </m:ItemShape><m:SyncFolderId><t:FolderId Id=\"{}\"/></m:SyncFolderId>{state}\
             <m:MaxChangesReturned>{MAX_CHANGES}</m:MaxChangesReturned></m:SyncFolderItems>",
            escape(folder_id)
        );
        let root = self.call_dom("SyncFolderItems", &body).await?;
        let message = soap::response_message(&root)?;
        let mut page = ItemsPage {
            changed: Vec::new(),
            read_changes: Vec::new(),
            removed: Vec::new(),
            sync_state: message.child_text("SyncState").ok_or_else(|| integrity("SyncState yok"))?.to_owned(),
            last_page: message.child_text("IncludesLastItemInRange") != Some("false"),
        };
        for change in message.child("Changes").map(|c| c.children.as_slice()).unwrap_or_default() {
            match change.name.as_str() {
                "Create" | "Update" => page.changed.extend(changed_item(change)),
                "Delete" => page.removed.extend(id_attr(change, "ItemId")),
                "ReadFlagChange" => {
                    if let Some(id) = id_attr(change, "ItemId") {
                        page.read_changes.push((id, change.child_text("IsRead") == Some("true")));
                    }
                }
                _ => {}
            }
        }
        Ok(page)
    }

    async fn item_states(&self, item_ids: &[String]) -> DomainResult<Vec<EwsItem>> {
        if item_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: String = item_ids.iter().map(|id| format!("<t:ItemId Id=\"{}\"/>", escape(id))).collect();
        let body = format!(
            "<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape>{ITEM_PROPERTIES}</m:ItemShape>\
             <m:ItemIds>{ids}</m:ItemIds></m:GetItem>"
        );
        let root = self.call_dom("GetItem", &body).await?;
        let messages = root.find("ResponseMessages").ok_or_else(|| integrity("ResponseMessages yok"))?;
        let mut out = Vec::with_capacity(item_ids.len());
        for message in &messages.children {
            if message.attr("ResponseClass") == Some("Error") {
                continue;
            }
            let items = message.child("Items").map(|i| i.children.as_slice()).unwrap_or_default();
            out.extend(items.iter().filter_map(item_of));
        }
        Ok(out)
    }

    async fn download_mime(&self, item_id: &str, sink: &mut (dyn AsyncWrite + Send + Unpin)) -> DomainResult<u64> {
        let body = format!(
            "<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent>\
             </m:ItemShape><m:ItemIds><t:ItemId Id=\"{}\"/></m:ItemIds></m:GetItem>",
            escape(item_id)
        );
        let response = self.call("GetItem", &body).await?;
        mime::extract_mime(response.bytes_stream(), sink).await
    }

    async fn update_flags(&self, item_id: &str, change: &FlagChange) -> DomainResult<()> {
        let mut updates = String::new();
        if let Some(read) = change.read {
            updates.push_str(&format!(
                "<t:SetItemField><t:FieldURI FieldURI=\"message:IsRead\"/><t:Message><t:IsRead>{read}</t:IsRead></t:Message></t:SetItemField>"
            ));
        }
        if let Some(flagged) = change.flagged {
            let status = if flagged { "Flagged" } else { "NotFlagged" };
            updates.push_str(&format!(
                "<t:SetItemField><t:FieldURI FieldURI=\"item:Flag\"/><t:Message><t:Flag><t:FlagStatus>{status}</t:FlagStatus></t:Flag></t:Message></t:SetItemField>"
            ));
        }
        if updates.is_empty() {
            return Ok(());
        }
        let body = format!(
            "<m:UpdateItem MessageDisposition=\"SaveOnly\" ConflictResolution=\"AlwaysOverwrite\" SuppressReadReceipts=\"true\">\
             <m:ItemChanges><t:ItemChange><t:ItemId Id=\"{}\"/><t:Updates>{updates}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>",
            escape(item_id)
        );
        let root = self.call_dom("UpdateItem", &body).await?;
        soap::response_message(&root).map(|_| ())
    }

    async fn move_item(&self, item_id: &str, destination_folder_id: &str) -> DomainResult<String> {
        let body = format!(
            "<m:MoveItem ReturnNewItemIds=\"true\"><m:ToFolderId><t:FolderId Id=\"{}\"/></m:ToFolderId>\
             <m:ItemIds><t:ItemId Id=\"{}\"/></m:ItemIds></m:MoveItem>",
            escape(destination_folder_id),
            escape(item_id)
        );
        let root = self.call_dom("MoveItem", &body).await?;
        let message = soap::response_message(&root)?;
        Ok(message
            .find("ItemId")
            .and_then(|e| e.attr("Id"))
            .map_or_else(|| item_id.to_owned(), str::to_owned))
    }

    async fn send_mime(&self, message: BoxedAsyncRead, _size: u64) -> DomainResult<()> {
        let head = format!(
            "{}<m:CreateItem MessageDisposition=\"SendAndSaveCopy\"><m:SavedItemFolderId>\
             <t:DistinguishedFolderId Id=\"sentitems\"/></m:SavedItemFolderId><m:Items><t:Message>\
             <t:MimeContent CharacterSet=\"UTF-8\">",
            soap::envelope_head()
        );
        let tail = format!("</t:MimeContent></t:Message></m:Items></m:CreateItem>{}", soap::envelope_tail());
        // Akış gövdesi yeniden kurulamaz: tek deneme; geçici hatada kuyruk yeniden dener.
        let response = self
            .http
            .post(self.endpoint.clone())
            .header(CONTENT_TYPE, XML)
            .header(AUTHORIZATION, self.authorization().await?)
            .body(mime::streaming_body(head, message, tail))
            .send()
            .await
            .map_err(|e| DomainError::Network(format!("EWS gönderim: {e}")))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.invalidate().await;
            return Err(DomainError::Network("EWS gönderim: token yenilenecek".into()));
        }
        if !response.status().is_success() {
            return Err(Self::status_error("gönderim", response).await);
        }
        let text = response.text().await.map_err(|e| DomainError::Network(format!("EWS gönderim: {e}")))?;
        soap::response_message(&soap::parse(&text)?).map(|_| ())
    }
}
