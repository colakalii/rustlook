//! Gerçek TCP üzerinde betikli sahte SMTP sunucusu ile istemci, havuz ve
//! giden kutusu işçisi testleri.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::client::{Envelope, SmtpConnection};
use super::outbox::OutboxWorker;
use super::sender::{SmtpSender, SmtpTransport};
use crate::auth::Credentials;
use crate::net::{BoxedIo, Endpoint, Security};
use crate::test_support::{Harness, connector_with_roots, test_pki};
use rustlook_core::model::{CommandState, DsnRequest, NewCommand, OpKind, SendPayload, TargetKind};
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Sahte sunucunun davranışı.
#[derive(Clone)]
struct Script {
    extensions: Vec<&'static str>,
    auth_reply: &'static str,
    reject_rcpt: Vec<(&'static str, &'static str)>,
    data_reply: &'static str,
    tls: Option<Arc<rustls::ServerConfig>>,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            extensions: vec!["SIZE 1000000", "8BITMIME", "DSN", "AUTH PLAIN LOGIN XOAUTH2"],
            auth_reply: "235 2.7.0 Tamam",
            reject_rcpt: Vec::new(),
            data_reply: "250 2.0.0 Kuyrukta: ABC123",
            tls: None,
        }
    }
}

#[derive(Default)]
struct Transcript {
    commands: Vec<String>,
    messages: Vec<Vec<u8>>,
    connections: u32,
}

fn serve_session<'a>(
    stream: BoxedIo,
    script: &'a Script,
    log: &'a Arc<Mutex<Transcript>>,
    greet: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(serve_inner(stream, script, log, greet))
}

async fn serve_inner(stream: BoxedIo, script: &Script, log: &Arc<Mutex<Transcript>>, greet: bool) {
    let mut io = BufReader::new(stream);
    if greet {
        let _ = io.get_mut().write_all(b"220 sahte.smtp ESMTP\r\n").await;
    }
    loop {
        let mut line = String::new();
        if io.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim_end().to_owned();
        log.lock().unwrap().commands.push(line.clone());
        let upper = line.to_ascii_uppercase();
        let reply: String = if upper.starts_with("EHLO") {
            let mut ext = script.extensions.clone();
            if script.tls.is_some() {
                ext.push("STARTTLS");
            }
            let mut out = String::from("250-sahte.smtp\r\n");
            for (i, e) in ext.iter().enumerate() {
                let sep = if i + 1 == ext.len() { ' ' } else { '-' };
                out.push_str(&format!("250{sep}{e}\r\n"));
            }
            out
        } else if upper == "STARTTLS" {
            let _ = io.get_mut().write_all(b"220 2.0.0 Hazir\r\n").await;
            let tls = tokio_rustls::TlsAcceptor::from(script.tls.clone().unwrap());
            let stream = tls.accept(io.into_inner()).await.unwrap();
            let inner = Script { tls: None, ..script.clone() };
            serve_session(Box::new(stream), &inner, log, false).await;
            return;
        } else if upper.starts_with("AUTH LOGIN") {
            "334 VXNlcm5hbWU6\r\n".into()
        } else if upper.starts_with("AUTH") {
            format!("{}\r\n", script.auth_reply)
        } else if upper.starts_with("MAIL FROM") || upper == "RSET" {
            "250 2.1.0 Tamam\r\n".into()
        } else if upper.starts_with("RCPT TO") {
            match script.reject_rcpt.iter().find(|(addr, _)| line.contains(addr)) {
                Some((_, reply)) => format!("{reply}\r\n"),
                None => "250 2.1.5 Tamam\r\n".into(),
            }
        } else if upper == "DATA" {
            let _ = io.get_mut().write_all(b"354 Gonder\r\n").await;
            let mut data = Vec::new();
            loop {
                let mut chunk = Vec::new();
                if io.read_until(b'\n', &mut chunk).await.unwrap_or(0) == 0 {
                    return;
                }
                if chunk == b".\r\n" {
                    break;
                }
                data.extend_from_slice(&chunk);
            }
            log.lock().unwrap().messages.push(data);
            format!("{}\r\n", script.data_reply)
        } else if upper == "QUIT" {
            let _ = io.get_mut().write_all(b"221 Hosca kal\r\n").await;
            return;
        } else if !line.is_empty() && !upper.contains(' ') {
            // AUTH LOGIN adımları (base64 satırları).
            if log.lock().unwrap().commands.iter().filter(|c| !c.contains(' ')).count() == 1 {
                "334 UGFzc3dvcmQ6\r\n".into()
            } else {
                format!("{}\r\n", script.auth_reply)
            }
        } else {
            "502 Bilinmiyor\r\n".into()
        };
        if io.get_mut().write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// Sunucuyu başlatır; uç noktayı ve kaydı döndürür.
async fn start(script: Script) -> (Endpoint, Arc<Mutex<Transcript>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Transcript::default()));
    let server_log = Arc::clone(&log);
    let security = if script.tls.is_some() { Security::StartTls } else { Security::Plain };
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            server_log.lock().unwrap().connections += 1;
            let script = script.clone();
            let log = Arc::clone(&server_log);
            tokio::spawn(async move { serve_session(Box::new(socket), &script, &log, true).await });
        }
    });
    let host = if security == Security::StartTls { "localhost" } else { "127.0.0.1" };
    (
        Endpoint {
            host: host.into(),
            port,
            security,
        },
        log,
    )
}

fn password() -> Credentials {
    Credentials::Password {
        username: "deniz@example.com".into(),
        password: Secret::from_text("parola"),
    }
}

fn envelope(recipients: &[&str]) -> Envelope {
    Envelope {
        from: "deniz@example.com".into(),
        recipients: recipients.iter().map(|r| (*r).to_owned()).collect(),
        dsn: Some(DsnRequest {
            on_success: false,
            on_failure: true,
            on_delay: true,
            return_full: false,
        }),
        envelope_id: Some("kuyruk-1".into()),
    }
}

fn body(text: &[u8]) -> rustlook_core::ports::BoxedAsyncRead {
    Box::pin(std::io::Cursor::new(text.to_vec()))
}

#[tokio::test]
async fn sends_with_auth_dsn_and_dot_stuffing() -> DomainResult<()> {
    let (endpoint, log) = start(Script::default()).await;
    let connector = connector_with_roots(Vec::new());
    let mut conn = SmtpConnection::open(&connector, &endpoint, &password()).await?;
    let raw = b"Subject: Test\r\n\r\n.nokta ile baslayan satir\r\nson";
    let report = conn.send(&envelope(&["veli@example.com"]), raw.len() as u64, body(raw)).await?;
    conn.quit().await;
    assert_eq!(report.accepted, vec!["veli@example.com"]);
    assert!(report.server_reply.contains("ABC123"));

    let log = log.lock().unwrap();
    let commands = log.commands.join("\n");
    assert!(commands.contains("EHLO [127.0.0.1]"), "ana makine adı sızdırılmamalı");
    assert!(commands.contains("AUTH PLAIN AGRlbml6QGV4YW1wbGUuY29tAHBhcm9sYQ=="));
    assert!(commands.contains(&format!("MAIL FROM:<deniz@example.com> SIZE={} BODY=8BITMIME RET=HDRS ENVID=kuyruk-1", raw.len())));
    assert!(commands.contains("RCPT TO:<veli@example.com> NOTIFY=FAILURE,DELAY"));
    assert_eq!(log.messages[0], b"Subject: Test\r\n\r\n..nokta ile baslayan satir\r\nson\r\n");
    Ok(())
}

#[tokio::test]
async fn partial_and_total_recipient_rejection() -> DomainResult<()> {
    let script = Script {
        reject_rcpt: vec![("yok@", "550 5.1.1 Boyle biri yok"), ("dolu@", "452 4.2.2 Kutu dolu")],
        ..Script::default()
    };
    let (endpoint, log) = start(script).await;
    let connector = connector_with_roots(Vec::new());
    let mut conn = SmtpConnection::open(&connector, &endpoint, &password()).await?;

    let partial = conn.send(&envelope(&["veli@example.com", "yok@example.com"]), 5, body(b"hello")).await?;
    assert_eq!(partial.accepted.len(), 1);
    assert_eq!(partial.rejected.len(), 1);

    conn.reset().await?;
    let all = conn.send(&envelope(&["yok@example.com"]), 5, body(b"hello")).await;
    assert!(matches!(all, Err(DomainError::Validation(_))), "{all:?}");

    // Geçici ret varsa ileti hiç gönderilmez (yeniden denemede kopya olmasın).
    let transient = conn.send(&envelope(&["veli@example.com", "dolu@example.com"]), 5, body(b"hello")).await;
    assert!(matches!(transient, Err(DomainError::Network(_))), "{transient:?}");
    assert_eq!(log.lock().unwrap().messages.len(), 1);

    let too_big = conn.send(&envelope(&["veli@example.com"]), 5_000_000, body(b"x")).await;
    assert!(matches!(too_big, Err(DomainError::Validation(m)) if m.contains("sınır")));
    Ok(())
}

#[tokio::test]
async fn auth_failure_and_missing_starttls() {
    let (endpoint, _) = start(Script {
        auth_reply: "535 5.7.8 Kimlik hatali",
        ..Script::default()
    })
    .await;
    let connector = connector_with_roots(Vec::new());
    let result = SmtpConnection::open(&connector, &endpoint, &password()).await;
    assert!(matches!(result, Err(DomainError::AuthRequired(_))));

    let (mut endpoint, _) = start(Script::default()).await;
    endpoint.security = Security::StartTls;
    let result = SmtpConnection::open(&connector, &endpoint, &password()).await;
    assert!(matches!(result, Err(DomainError::Crypto(_))), "STARTTLS yoksa şifresiz devam edilmez");
}

#[tokio::test]
async fn login_mechanism_fallback() -> DomainResult<()> {
    let (endpoint, log) = start(Script {
        extensions: vec!["AUTH LOGIN"],
        ..Script::default()
    })
    .await;
    let connector = connector_with_roots(Vec::new());
    SmtpConnection::open(&connector, &endpoint, &password()).await?.quit().await;
    let commands = log.lock().unwrap().commands.join("\n");
    assert!(commands.contains("AUTH LOGIN"));
    assert!(commands.contains("ZGVuaXpAZXhhbXBsZS5jb20="), "kullanıcı adı base64");
    Ok(())
}

#[tokio::test]
async fn starttls_with_custom_root_ca() -> DomainResult<()> {
    let pki = test_pki();
    let (endpoint, log) = start(Script {
        tls: Some(Arc::clone(&pki.server)),
        ..Script::default()
    })
    .await;
    let roots = crate::net::parse_pem_certificates(&pki.ca_pem)?;
    let connector = connector_with_roots(roots);
    let mut conn = SmtpConnection::open(&connector, &endpoint, &password()).await?;
    assert!(conn.extensions().dsn);
    conn.send(&envelope(&["veli@example.com"]), 2, body(b"hi")).await?;
    conn.quit().await;
    assert_eq!(log.lock().unwrap().messages.len(), 1);

    // Aynı sunucu, CA'yı tanımayan istemci: sertifika hatası, düz metne düşmez.
    let untrusted = connector_with_roots(crate::net::parse_pem_certificates(&test_pki().ca_pem)?);
    let result = SmtpConnection::open(&untrusted, &endpoint, &password()).await;
    assert!(matches!(result, Err(DomainError::Crypto(_))), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn sender_reuses_connection() -> DomainResult<()> {
    let (endpoint, log) = start(Script::default()).await;
    let sender = SmtpSender::new(connector_with_roots(Vec::new()), endpoint, password(), None);
    for _ in 0..3 {
        sender.send(&envelope(&["veli@example.com"]), 2, body(b"hi")).await?;
    }
    let log = log.lock().unwrap();
    assert_eq!(log.connections, 1);
    assert_eq!(log.messages.len(), 3);
    assert_eq!(log.commands.iter().filter(|c| *c == "RSET").count(), 2);
    Ok(())
}

/// Sahte gönderici: davranışı sırayla döndürür.
struct FakeTransport {
    outcomes: Mutex<Vec<DomainResult<()>>>,
    received: Mutex<Vec<(Envelope, Vec<u8>)>>,
}

#[async_trait::async_trait]
impl SmtpTransport for FakeTransport {
    async fn send(&self, envelope: &Envelope, _size: u64, mut message: rustlook_core::ports::BoxedAsyncRead) -> DomainResult<super::SendReport> {
        let mut data = Vec::new();
        message.read_to_end(&mut data).await.unwrap();
        self.received.lock().unwrap().push((envelope.clone(), data));
        let outcome = self.outcomes.lock().unwrap().remove(0);
        outcome.map(|()| super::SendReport {
            accepted: envelope.recipients.clone(),
            ..super::SendReport::default()
        })
    }
}

async fn enqueue_send(h: &Harness, raw: &[u8]) -> rustlook_core::ids::CommandId {
    let blob = h.storage.store_blob(std::io::Cursor::new(raw.to_vec())).await.unwrap();
    let payload = SendPayload {
        raw_blob: blob.hash,
        size_bytes: raw.len() as u64,
        envelope_from: "deniz@example.com".into(),
        recipients: vec!["veli@example.com".into()],
        dsn: None,
        sent_folder: None,
        append_to_server: false,
        bcc: Vec::new(),
    };
    h.storage
        .writer()
        .enqueue_command(NewCommand {
            account_id: h.account,
            op_kind: OpKind::Send,
            target_kind: TargetKind::Message,
            target_id: rustlook_core::ids::MessageId::new().as_uuid(),
            payload: serde_json::to_value(&payload).unwrap(),
            rollback: None,
            idempotency_key: None,
            coalesce_key: None,
            depends_on: None,
            base_revision: None,
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn outbox_maps_results_to_queue_states() {
    let h = Harness::new().await;
    let transport = Arc::new(FakeTransport {
        outcomes: Mutex::new(vec![
            Ok(()),
            Err(DomainError::Validation("550 reddedildi".into())),
            Err(DomainError::Network("421 servis yok".into())),
        ]),
        received: Mutex::new(Vec::new()),
    });
    let worker = OutboxWorker::new(h.store(), transport.clone(), h.account, None);
    let ok = enqueue_send(&h, b"Subject: 1\r\n\r\nbir").await;
    let dead = enqueue_send(&h, b"Subject: 2\r\n\r\niki").await;
    let retry = enqueue_send(&h, b"Subject: 3\r\n\r\nuc").await;
    assert_eq!(worker.drain().await.unwrap(), 1);

    let state = |id| {
        let read = h.storage.read();
        async move { read.command_state(id).await.unwrap() }
    };
    assert_eq!(state(ok).await, CommandState::Succeeded);
    assert_eq!(state(dead).await, CommandState::Dead);
    assert_eq!(state(retry).await, CommandState::Failed);
    let received = transport.received.lock().unwrap();
    assert_eq!(received[0].1, b"Subject: 1\r\n\r\nbir", "ileti blob deposundan akış olarak okunmalı");
    assert!(received[0].0.envelope_id.is_some());
}

#[tokio::test]
async fn outbox_stops_on_auth_failure_without_rollback() {
    let h = Harness::new().await;
    let transport = Arc::new(FakeTransport {
        outcomes: Mutex::new(vec![Err(DomainError::AuthRequired("token süresi doldu".into()))]),
        received: Mutex::new(Vec::new()),
    });
    let worker = OutboxWorker::new(h.store(), transport, h.account, None);
    let id = enqueue_send(&h, b"Subject: x\r\n\r\ny").await;
    let result = worker.run(tokio_util::sync::CancellationToken::new()).await;
    assert!(matches!(result, Err(DomainError::AuthRequired(_))));
    assert_eq!(h.storage.read().command_state(id).await.unwrap(), CommandState::Failed);
}
