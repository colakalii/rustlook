//! OAuth2 PKCE akışı ve token yöneticisinin sahte token uç noktasına
//! (wiremock) karşı testleri.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::oauth::{OAuthFlow, OAuthProvider, TokenSet};
use super::token::{AccessTokenSource, OAuthTokenManager};
use crate::net::http_client;
use crate::test_support::{T0, connector_with_roots};
use outlook_core::ports::ManualClock;
use outlook_core::secret::{Secret, SecretKey, SecretStore};
use outlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Default)]
struct MemoryStore(Mutex<HashMap<(String, String), Vec<u8>>>);

#[async_trait::async_trait]
impl SecretStore for MemoryStore {
    async fn get(&self, key: &SecretKey) -> DomainResult<Option<Secret>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&(key.service().to_owned(), key.name().to_owned()))
            .map(|v| Secret::new(v.clone())))
    }

    async fn set(&self, key: &SecretKey, secret: &Secret) -> DomainResult<()> {
        self.0
            .lock()
            .unwrap()
            .insert((key.service().to_owned(), key.name().to_owned()), secret.expose().to_vec());
        Ok(())
    }

    async fn delete(&self, key: &SecretKey) -> DomainResult<bool> {
        Ok(self.0.lock().unwrap().remove(&(key.service().to_owned(), key.name().to_owned())).is_some())
    }
}

fn provider(server: &MockServer) -> OAuthProvider {
    OAuthProvider {
        client_id: "istemci-123".into(),
        auth_url: format!("{}/authorize", server.uri()),
        token_url: format!("{}/token", server.uri()),
        scopes: vec!["offline_access".into(), "mail".into()],
        client_secret: None,
    }
}

fn flow(server: &MockServer) -> OAuthFlow {
    let http = http_client(connector_with_roots(Vec::new()).config()).unwrap();
    OAuthFlow::new(provider(server), http)
}

fn token_json(access: &str, refresh: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({"access_token": access, "token_type": "Bearer", "expires_in": 3600});
    if let Some(refresh) = refresh {
        body["refresh_token"] = refresh.into();
    }
    body
}

#[tokio::test]
async fn authorization_url_uses_s256_pkce_and_state() -> DomainResult<()> {
    let server = MockServer::start().await;
    let request = flow(&server).begin("http://127.0.0.1:5555/callback", Some("deniz@example.com"))?;
    let query: HashMap<String, String> = request.url.query_pairs().into_owned().collect();
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["client_id"], "istemci-123");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["code_challenge"].len(), 43, "SHA-256 base64url");
    assert_eq!(query["state"], request.state);
    assert_eq!(query["scope"], "offline_access mail");
    assert_eq!(query["redirect_uri"], "http://127.0.0.1:5555/callback");
    assert_eq!(query["login_hint"], "deniz@example.com");
    assert!(!format!("{request:?}").contains(&request.state), "Debug çıktısı state sızdırmamalı");
    Ok(())
}

#[tokio::test]
async fn exchanges_code_with_verifier() -> DomainResult<()> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code=kod-1"))
        .and(body_string_contains("code_verifier="))
        .and(body_string_contains("client_id=istemci-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_json("erisim-1", Some("yenileme-1"))))
        .expect(1)
        .mount(&server)
        .await;
    let flow = flow(&server);
    let request = flow.begin("http://127.0.0.1:5555/callback", None)?;
    let tokens = flow.exchange_code(request, "kod-1", T0).await?;
    assert_eq!(tokens.access_token, "erisim-1");
    assert_eq!(tokens.refresh_token.as_deref(), Some("yenileme-1"));
    assert_eq!(tokens.expires_at_ms, Some(T0 + 3_600_000));
    assert!(!format!("{tokens:?}").contains("erisim-1"));
    Ok(())
}

#[tokio::test]
async fn refresh_keeps_old_refresh_token_and_maps_invalid_grant() -> DomainResult<()> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=iptal"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": "invalid_grant", "error_description": "token iptal edildi"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_json("erisim-2", None)))
        .mount(&server)
        .await;
    let flow = flow(&server);
    let tokens = flow.refresh("eski-yenileme", T0).await?;
    assert_eq!(tokens.access_token, "erisim-2");
    assert_eq!(tokens.refresh_token.as_deref(), Some("eski-yenileme"));

    let denied = flow.refresh("iptal", T0).await;
    assert!(matches!(denied, Err(DomainError::AuthRequired(m)) if m.contains("iptal edildi")));
    Ok(())
}

#[tokio::test]
async fn manager_refreshes_once_for_concurrent_callers_and_rotates() -> DomainResult<()> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(token_json("yeni-erisim", Some("yeni-yenileme")))
                .set_delay(std::time::Duration::from_millis(50)),
        )
        .expect(1)
        .mount(&server)
        .await;
    let store = Arc::new(MemoryStore::default());
    let key = SecretKey::new("outlookrust", "oauth/test")?;
    let clock = Arc::new(ManualClock::new(T0));
    let manager = Arc::new(OAuthTokenManager::new(flow(&server), store.clone(), key.clone(), clock.clone()));
    // Süresi 1 dakika içinde dolacak token: önceden yenilenmeli.
    manager
        .save(&TokenSet {
            access_token: "eski-erisim".into(),
            refresh_token: Some("eski-yenileme".into()),
            expires_at_ms: Some(T0 + 60_000),
        })
        .await?;

    let calls = (0..5).map(|_| {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.access_token().await })
    });
    for call in calls {
        assert_eq!(call.await.unwrap()?.expose_text()?, "yeni-erisim");
    }
    let stored = TokenSet::from_secret(&store.get(&key).await?.unwrap())?;
    assert_eq!(stored.refresh_token.as_deref(), Some("yeni-yenileme"), "döndürülen yenileme token'ı kaydedilmeli");
    Ok(())
}

#[tokio::test]
async fn manager_uses_cached_token_until_invalidated() -> DomainResult<()> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_json("zorla-yenilendi", None)))
        .expect(1)
        .mount(&server)
        .await;
    let store = Arc::new(MemoryStore::default());
    let key = SecretKey::new("outlookrust", "oauth/test2")?;
    let manager = OAuthTokenManager::new(flow(&server), store.clone(), key, Arc::new(ManualClock::new(T0)));

    assert!(matches!(manager.access_token().await, Err(DomainError::AuthRequired(_))), "oturum yok");
    manager
        .save(&TokenSet {
            access_token: "gecerli".into(),
            refresh_token: Some("r".into()),
            expires_at_ms: Some(T0 + 3_600_000),
        })
        .await?;
    assert_eq!(manager.access_token().await?.expose_text()?, "gecerli");
    manager.invalidate().await;
    assert_eq!(manager.access_token().await?.expose_text()?, "zorla-yenilendi");
    Ok(())
}
