//! `oauth2` crate'inin HTTP soyutlamasının `reqwest` 0.13 üzerindeki uygulaması.
//! (Crate'in kendi istemcisi eski `reqwest` 0.12'ye bağlı olduğundan kapalıdır.)

use futures::StreamExt;
use oauth2::{AsyncHttpClient, HttpRequest, HttpResponse};
use std::future::Future;
use std::pin::Pin;

/// Token yanıtı için üst sınır: bir token yanıtı birkaç KB'tır; kötü niyetli
/// bir uç noktanın belleği doldurması engellenir.
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// HTTP istemci hatası.
#[derive(Debug, thiserror::Error)]
pub enum OAuthHttpError {
    /// Taşıma hatası.
    #[error("HTTP isteği başarısız: {0}")]
    Transport(#[from] reqwest::Error),
    /// Yanıt oluşturulamadı.
    #[error("HTTP yanıtı geçersiz: {0}")]
    Http(#[from] http::Error),
    /// Yanıt sınırı aşıldı.
    #[error("HTTP yanıtı {MAX_RESPONSE_BYTES} baytı aştı")]
    TooLarge,
}

/// `reqwest::Client` sarmalayıcısı.
#[derive(Debug, Clone)]
pub struct OAuthHttpClient(pub reqwest::Client);

impl<'c> AsyncHttpClient<'c> for OAuthHttpClient {
    type Error = OAuthHttpError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, Self::Error>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let response = self
                .0
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(body)
                .send()
                .await?;
            let mut builder = http::Response::builder().status(response.status()).version(response.version());
            for (name, value) in response.headers() {
                builder = builder.header(name, value);
            }
            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err(OAuthHttpError::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(builder.body(body)?)
        })
    }
}
