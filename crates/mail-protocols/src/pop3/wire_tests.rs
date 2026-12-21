//! POP3 istemcisinin gerçek TCP üzerinde, betikli bir sunucuya karşı testi:
//! CAPA, AUTH PLAIN / USER-PASS, UIDL+LIST, boru hatlı RETR (nokta-çözme),
//! DELE + QUIT ve RFC 3206 yanıt kodları. Ayrıca yerel ağda hız ölçümü.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::client::Pop3Connector;
use super::session::Pop3Connect;
use super::sync::{Pop3Options, Pop3Retention, Pop3Synchronizer};
use crate::auth::Credentials;
use crate::net::{Endpoint, Security};
use crate::test_support::{Harness, connector_with_roots};
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Script {
    messages: Vec<(String, Vec<u8>)>,
    capa: &'static str,
    in_use: bool,
}

fn stuffed(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 16);
    let mut line_start = true;
    for &b in raw {
        if line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        line_start = b == b'\n';
    }
    out.extend_from_slice(b".\r\n");
    out
}

async fn start(script: Script) -> (Endpoint, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let log = Arc::clone(&server_log);
            let script = script.clone();
            tokio::spawn(async move {
                let mut io = BufReader::new(socket);
                io.get_mut().write_all(b"+OK sahte POP3 hazir\r\n").await.unwrap();
                let mut deleted = Vec::new();
                loop {
                    let mut line = String::new();
                    if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let line = line.trim_end().to_owned();
                    log.lock().unwrap().push(line.clone());
                    let upper = line.to_ascii_uppercase();
                    let reply: Vec<u8> = if upper == "CAPA" {
                        format!("+OK\r\n{}.\r\n", script.capa).into_bytes()
                    } else if upper.starts_with("AUTH PLAIN ") || upper.starts_with("USER ") {
                        b"+OK\r\n".to_vec()
                    } else if upper.starts_with("PASS ") {
                        if line.ends_with("yanlis") {
                            b"-ERR [AUTH] gecersiz parola\r\n".to_vec()
                        } else if script.in_use {
                            b"-ERR [IN-USE] posta kutusu kilitli\r\n".to_vec()
                        } else {
                            b"+OK oturum acildi\r\n".to_vec()
                        }
                    } else if upper == "UIDL" {
                        let mut out = b"+OK\r\n".to_vec();
                        for (i, (uidl, _)) in script.messages.iter().enumerate() {
                            out.extend_from_slice(format!("{} {uidl}\r\n", i + 1).as_bytes());
                        }
                        out.extend_from_slice(b".\r\n");
                        out
                    } else if upper == "LIST" {
                        let mut out = b"+OK\r\n".to_vec();
                        for (i, (_, raw)) in script.messages.iter().enumerate() {
                            out.extend_from_slice(format!("{} {}\r\n", i + 1, raw.len()).as_bytes());
                        }
                        out.extend_from_slice(b".\r\n");
                        out
                    } else if let Some(n) = upper.strip_prefix("RETR ") {
                        let n: usize = n.parse().unwrap();
                        match script.messages.get(n - 1) {
                            Some((_, raw)) => [b"+OK ileti\r\n".to_vec(), stuffed(raw)].concat(),
                            None => b"-ERR boyle ileti yok\r\n".to_vec(),
                        }
                    } else if let Some(n) = upper.strip_prefix("DELE ") {
                        deleted.push(n.to_owned());
                        b"+OK silinecek\r\n".to_vec()
                    } else if upper == "QUIT" {
                        log.lock().unwrap().push(format!("COMMIT {}", deleted.join(",")));
                        io.get_mut().write_all(b"+OK gule gule\r\n").await.unwrap();
                        return;
                    } else {
                        b"-ERR bilinmeyen komut\r\n".to_vec()
                    };
                    io.get_mut().write_all(&reply).await.unwrap();
                }
            });
        }
    });
    (
        Endpoint {
            host: "127.0.0.1".into(),
            port,
            security: Security::Plain,
        },
        log,
    )
}

fn connector(endpoint: Endpoint, password: &str) -> Pop3Connector {
    Pop3Connector::new(
        connector_with_roots(Vec::new()),
        endpoint,
        Credentials::Password {
            username: "deniz@example.com".into(),
            password: Secret::from_text(password),
        },
    )
}

fn messages(count: usize, body_lines: usize) -> Vec<(String, Vec<u8>)> {
    (0..count)
        .map(|i| {
            let mut raw = format!(
                "Message-ID: <w{i}@x>\r\nSubject: Tel {i}\r\nFrom: a@example.com\r\n\r\n.nokta ile baslayan satir\r\n"
            );
            raw.push_str(&"govde satiri 0123456789 abcdefghijklmnopqrstuvwxyz\r\n".repeat(body_lines));
            (format!("W{i}"), raw.into_bytes())
        })
        .collect()
}

const FULL_CAPA: &str = "USER\r\nUIDL\r\nTOP\r\nPIPELINING\r\nSASL PLAIN\r\n";

#[tokio::test]
async fn pipelined_session_against_scripted_server() -> DomainResult<()> {
    let script = Script {
        messages: messages(5, 3),
        capa: FULL_CAPA,
        in_use: false,
    };
    let expected = script.messages.clone();
    let (endpoint, log) = start(script).await;
    let h = Harness::new().await;
    let store = h.store();
    let mut session = connector(endpoint, "parola").connect().await?;
    assert!(session.capabilities().pipelining && session.capabilities().uidl);

    let listing = session.listing().await?;
    assert_eq!(listing.len(), 5);
    assert_eq!(listing[2].uidl, "W2");
    assert_eq!(listing[2].size, expected[2].1.len() as u64);

    let blobs = session.retrieve(&[1, 2, 3, 9], &store).await?;
    assert!(matches!(blobs[3], Err(DomainError::Validation(_))), "olmayan ileti tek başına reddedilir");
    for (i, blob) in blobs.iter().take(3).enumerate() {
        let blob = blob.as_ref().unwrap();
        let mut reader = store.open_blob(blob.hash).await?;
        let mut raw = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut raw).await.unwrap();
        assert_eq!(raw, expected[i].1, "nokta-çözme sonrası bayt bayt aynı olmalı");
    }
    session.delete(&[1, 3]).await?;
    session.quit().await?;

    let log = log.lock().unwrap();
    assert!(log.iter().any(|l| l.starts_with("AUTH PLAIN ")), "SASL PLAIN tercih edilmeli");
    assert!(!log.iter().any(|l| l.starts_with("PASS")));
    assert!(log.iter().any(|l| l == "COMMIT 1,3"));
    Ok(())
}

#[tokio::test]
async fn user_pass_fallback_and_response_codes() {
    let base = Script {
        messages: messages(1, 1),
        capa: "USER\r\nUIDL\r\n",
        in_use: false,
    };
    let (endpoint, log) = start(base.clone()).await;
    let wrong = connector(endpoint.clone(), "yanlis").connect().await;
    assert!(matches!(wrong, Err(DomainError::AuthRequired(_))), "{:?}", wrong.err());
    let mut session = connector(endpoint, "parola").connect().await.unwrap();
    assert!(!session.capabilities().pipelining);
    assert_eq!(session.listing().await.unwrap().len(), 1);
    session.quit().await.unwrap();
    assert!(log.lock().unwrap().iter().any(|l| l == "USER deniz@example.com"));

    let (endpoint, _) = start(Script { in_use: true, ..base }).await;
    let locked = connector(endpoint, "parola").connect().await;
    assert!(matches!(locked, Err(DomainError::Network(_))), "[IN-USE] geçici olmalı: {:?}", locked.err());
}

/// Yerel ağda uçtan uca hız: TCP → nokta-çözme → şifreli blob → MIME ayrıştırma → SQLite.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_to_end_throughput_over_tcp() {
    let count = 300;
    let script = Script {
        messages: messages(count, 1_000),
        capa: FULL_CAPA,
        in_use: false,
    };
    let total_bytes: usize = script.messages.iter().map(|(_, raw)| raw.len()).sum();
    let (endpoint, _) = start(script).await;
    let h = Harness::new().await;
    let sync = Pop3Synchronizer::new(
        h.store(),
        h.clock.clone(),
        h.account,
        Pop3Options {
            retention: Pop3Retention::DeleteAfterDownload,
            ..Pop3Options::default()
        },
    );
    let started = std::time::Instant::now();
    let mut session = connector(endpoint, "parola").connect().await.unwrap();
    let report = sync.sync(session.as_mut(), &CancellationToken::new()).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!((report.downloaded, report.deleted_on_server), (count, count));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, count as i64);
    let mib = total_bytes as f64 / (1024.0 * 1024.0);
    tracing::info!(
        "POP3 uçtan uca: {count} ileti, {mib:.1} MiB, {:.2} sn, {:.0} ileti/sn, {:.1} MiB/sn",
        elapsed.as_secs_f64(),
        count as f64 / elapsed.as_secs_f64(),
        mib / elapsed.as_secs_f64()
    );
}
