//! RFC 8252 geri döngü yönlendirmesi: `127.0.0.1` üzerinde rastgele bir portta
//! tek bir isteği bekler, `code` ve `state` değerlerini alır.

use outlook_core::{DomainError, DomainResult};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const MAX_REQUEST: usize = 16 * 1024;
const CALLBACK_PATH: &str = "/callback";

const DONE_PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><title>outlookrust</title>\
<p>Oturum açma tamamlandı. Bu pencereyi kapatabilirsiniz.</p>";
const FAIL_PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><title>outlookrust</title>\
<p>Oturum açma tamamlanamadı. Uygulamaya dönüp yeniden deneyin.</p>";

/// Yönlendirme dinleyicisi.
#[derive(Debug)]
pub struct LoopbackRedirect {
    listener: TcpListener,
    redirect_uri: String,
}

impl LoopbackRedirect {
    /// `127.0.0.1:0` üzerinde dinlemeye başlar.
    ///
    /// # Errors
    /// Soket açılamazsa.
    pub async fn bind() -> DomainResult<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| DomainError::io("OAuth2 yönlendirme dinleyicisi", &e))?;
        let port = listener
            .local_addr()
            .map_err(|e| DomainError::io("OAuth2 yönlendirme dinleyicisi", &e))?
            .port();
        Ok(Self {
            listener,
            redirect_uri: format!("http://127.0.0.1:{port}{CALLBACK_PATH}"),
        })
    }

    /// Sağlayıcıya verilecek yönlendirme adresi.
    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Yönlendirmeyi bekler ve yetkilendirme kodunu döndürür. `state` eşleşmezse
    /// (CSRF) veya sağlayıcı hata döndürürse istek reddedilir.
    ///
    /// # Errors
    /// Zaman aşımı, `state` uyuşmazlığı, sağlayıcı hatası.
    pub async fn wait_for_code(self, expected_state: &str, timeout: Duration) -> DomainResult<String> {
        tokio::time::timeout(timeout, self.accept_loop(expected_state))
            .await
            .map_err(|_| DomainError::AuthRequired("tarayıcıda oturum açma zaman aşımına uğradı".into()))?
    }

    async fn accept_loop(self, expected_state: &str) -> DomainResult<String> {
        loop {
            let (mut socket, _) = self
                .listener
                .accept()
                .await
                .map_err(|e| DomainError::io("OAuth2 yönlendirme", &e))?;
            let mut buf = Vec::with_capacity(1024);
            let mut chunk = [0_u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < MAX_REQUEST {
                let n = socket
                    .read(&mut chunk)
                    .await
                    .map_err(|e| DomainError::io("OAuth2 yönlendirme okuma", &e))?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
            }
            let outcome = parse_callback(&buf, expected_state);
            match outcome {
                // Tarayıcının favicon gibi ilgisiz istekleri: 404 ve beklemeye devam.
                None => {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
                Some(result) => {
                    let page = if result.is_ok() { DONE_PAGE } else { FAIL_PAGE };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
                         Cache-Control: no-store\r\nConnection: close\r\n\r\n{page}",
                        page.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    return result;
                }
            }
        }
    }
}

/// İstek satırını çözer. Geri arama yolu değilse `None`.
fn parse_callback(request: &[u8], expected_state: &str) -> Option<DomainResult<String>> {
    let line = request.split(|&b| b == b'\n').next()?;
    let line = std::str::from_utf8(line).ok()?.trim_end();
    let mut parts = line.split(' ');
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if url.path() != CALLBACK_PATH {
        return None;
    }
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = Some(value.into_owned()),
            "state" => state = Some(value.into_owned()),
            "error" => error = Some(value.into_owned()),
            _ => {}
        }
    }
    let state_ok = state.as_deref().is_some_and(|s| constant_time_eq(s.as_bytes(), expected_state.as_bytes()));
    Some(match (error, code) {
        (Some(error), _) => Err(DomainError::AuthRequired(format!("sağlayıcı oturum açmayı reddetti: {error}"))),
        (None, _) if !state_ok => Err(DomainError::AuthRequired("OAuth2 state değeri eşleşmedi (olası CSRF)".into())),
        (None, Some(code)) if !code.is_empty() => Ok(code),
        (None, _) => Err(DomainError::AuthRequired("yönlendirmede yetkilendirme kodu yok".into())),
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    async fn send(uri: &str, path: &str) -> String {
        let authority = uri.trim_start_matches("http://").split('/').next().unwrap_or_default().to_owned();
        let mut stream = TcpStream::connect(authority).await.unwrap_or_else(|e| panic!("{e}"));
        let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.ok();
        response
    }

    #[tokio::test]
    async fn receives_code_and_ignores_unrelated_requests() -> DomainResult<()> {
        let redirect = LoopbackRedirect::bind().await?;
        let uri = redirect.redirect_uri().to_owned();
        assert!(uri.starts_with("http://127.0.0.1:"));
        let waiter = tokio::spawn(redirect.wait_for_code("st4te", Duration::from_secs(5)));
        let favicon = send(&uri, "/favicon.ico").await;
        assert!(favicon.starts_with("HTTP/1.1 404"));
        let page = send(&uri, "/callback?code=abc%2F123&state=st4te").await;
        assert!(page.contains("tamamlandı"));
        let code = waiter.await.map_err(|e| DomainError::Network(e.to_string()))??;
        assert_eq!(code, "abc/123");
        Ok(())
    }

    #[test]
    fn state_mismatch_and_provider_error_are_rejected() {
        let wrong = parse_callback(b"GET /callback?code=x&state=evil HTTP/1.1\r\n\r\n", "good");
        assert!(matches!(wrong, Some(Err(DomainError::AuthRequired(_)))));
        let denied = parse_callback(b"GET /callback?error=access_denied&state=good HTTP/1.1\r\n\r\n", "good");
        assert!(matches!(denied, Some(Err(DomainError::AuthRequired(m))) if m.contains("access_denied")));
        assert!(parse_callback(b"POST /callback HTTP/1.1\r\n\r\n", "good").is_none());
    }
}
