//! `async-imap` uygulamasının gerçek TCP üzerinde, betikli bir IMAP sunucusuna
//! karşı testi: selam, LOGIN, ENABLE QRESYNC, LIST (değiştirilmiş UTF-7),
//! QRESYNC SELECT (VANISHED + FETCH), parçalı literal indirme, MOVE/COPYUID, IDLE.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::connect::AsyncImapConnector;
use super::session::{IdleOutcome, ImapConnect, QresyncParams, Section, StoreMode};
use crate::auth::Credentials;
use crate::net::{Endpoint, Security};
use crate::test_support::connector_with_roots;
use rustlook_core::model::FolderRole;
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

fn respond(tag: &str, command: &str) -> Option<String> {
    let upper = command.to_ascii_uppercase();
    let ok = |extra: &str| format!("{extra}{tag} OK tamam\r\n");
    Some(if upper.starts_with("LOGIN") {
        if command.contains("\"yanlis\"") {
            format!("{tag} NO [AUTHENTICATIONFAILED] Kimlik hatali\r\n")
        } else {
            ok("")
        }
    } else if upper == "CAPABILITY" {
        ok("* CAPABILITY IMAP4rev1 IDLE MOVE UIDPLUS CONDSTORE QRESYNC ENABLE\r\n")
    } else if upper == "ENABLE QRESYNC" {
        ok("* ENABLED QRESYNC\r\n")
    } else if upper.starts_with("LIST") {
        ok("* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
            * LIST (\\HasNoChildren \\Sent) \"/\" \"Klas&APY-rler/G&APY-nderilmi&AV8-\"\r\n\
            * LIST (\\Noselect \\HasChildren) \"/\" \"Klas&APY-rler\"\r\n")
    } else if upper.starts_with("SELECT \"INBOX\" (QRESYNC (5 100))") {
        format!(
            "* 3 EXISTS\r\n* OK [UIDVALIDITY 5] uv\r\n* OK [UIDNEXT 10] un\r\n* OK [HIGHESTMODSEQ 120] hm\r\n\
             * VANISHED (EARLIER) 2:3,7\r\n* 1 FETCH (UID 4 FLAGS (\\Seen $Forwarded) MODSEQ (115))\r\n\
             {tag} OK [READ-WRITE] SELECT tamam\r\n"
        )
    } else if upper.starts_with("SELECT") {
        format!("* 3 EXISTS\r\n* OK [UIDVALIDITY 5] uv\r\n* OK [UIDNEXT 10] un\r\n* OK [HIGHESTMODSEQ 120] hm\r\n{tag} OK [READ-WRITE] tamam\r\n")
    } else if upper == "UID SEARCH UID 9:*" {
        ok("* SEARCH 8 9\r\n")
    } else if upper == "UID FETCH 9 (UID BODY.PEEK[]<0.8>)" {
        ok("* 3 FETCH (UID 9 BODY[]<0> {8}\r\nSubject:)\r\n")
    } else if upper == "UID FETCH 9 (UID BODY.PEEK[]<8.8>)" {
        ok("* 3 FETCH (UID 9 BODY[]<8> {4}\r\n x\r\n)\r\n")
    } else if upper.starts_with("UID FETCH 9 (UID RFC822.SIZE") {
        ok("* 3 FETCH (UID 9 RFC822.SIZE 12 FLAGS (\\Flagged) INTERNALDATE \"01-Dec-2025 10:00:00 +0300\" MODSEQ (119))\r\n")
    } else if upper.starts_with("UID STORE 4 +FLAGS.SILENT") {
        ok("")
    } else if upper.starts_with("UID MOVE 4") {
        ok("* OK [COPYUID 5 4 77] tasindi\r\n* 1 EXPUNGE\r\n")
    } else if upper == "LOGOUT" {
        ok("* BYE gule gule\r\n")
    } else {
        return None;
    })
}

async fn start() -> (Endpoint, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let log = Arc::clone(&server_log);
            tokio::spawn(async move {
                let mut io = BufReader::new(socket);
                io.get_mut().write_all(b"* OK [CAPABILITY IMAP4rev1] sahte IMAP hazir\r\n").await.unwrap();
                loop {
                    let mut line = String::new();
                    if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let line = line.trim_end().to_owned();
                    log.lock().unwrap().push(line.clone());
                    let (tag, command) = line.split_once(' ').unwrap_or((&line, ""));
                    if command.eq_ignore_ascii_case("IDLE") {
                        io.get_mut().write_all(b"+ bekliyorum\r\n").await.unwrap();
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        io.get_mut().write_all(b"* 4 EXISTS\r\n").await.unwrap();
                        let mut done = String::new();
                        io.read_line(&mut done).await.unwrap();
                        log.lock().unwrap().push(done.trim_end().to_owned());
                        io.get_mut().write_all(format!("{tag} OK IDLE bitti\r\n").as_bytes()).await.unwrap();
                        continue;
                    }
                    if command.to_ascii_uppercase().starts_with("APPEND") {
                        if command.contains("\"Yok\"") {
                            io.get_mut().write_all(format!("{tag} NO [TRYCREATE] kutu yok\r\n").as_bytes()).await.unwrap();
                            continue;
                        }
                        let size: usize = command.rsplit_once('{').unwrap().1.trim_end_matches('}').parse().unwrap();
                        io.get_mut().write_all(b"+ literal bekliyorum\r\n").await.unwrap();
                        let mut literal = vec![0u8; size + 2];
                        tokio::io::AsyncReadExt::read_exact(&mut io, &mut literal).await.unwrap();
                        assert_eq!(&literal[size..], b"\r\n");
                        literal.truncate(size);
                        log.lock().unwrap().push(format!("LITERAL {}", String::from_utf8(literal).unwrap()));
                        io.get_mut().write_all(format!("{tag} OK [APPENDUID 5 31] eklendi\r\n").as_bytes()).await.unwrap();
                        continue;
                    }
                    let reply = respond(tag, command).unwrap_or_else(|| format!("{tag} BAD bilinmeyen komut\r\n"));
                    io.get_mut().write_all(reply.as_bytes()).await.unwrap();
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

fn connector(endpoint: Endpoint, password: &str) -> AsyncImapConnector {
    AsyncImapConnector::new(
        connector_with_roots(Vec::new()),
        endpoint,
        Credentials::Password {
            username: "deniz@example.com".into(),
            password: Secret::from_text(password),
        },
    )
}

#[tokio::test]
async fn full_session_against_scripted_server() -> DomainResult<()> {
    let (endpoint, log) = start().await;
    let mut session = connector(endpoint, "parola").connect().await?;
    let caps = session.capabilities();
    assert!(caps.qresync && caps.condstore && caps.idle && caps.move_command && caps.uidplus);

    let boxes = session.list_mailboxes().await?;
    assert_eq!(boxes.len(), 3);
    let sent = boxes.iter().find(|b| b.role == FolderRole::Sent).unwrap();
    assert_eq!(sent.name, "Klas&APY-rler/G&APY-nderilmi&AV8-");
    assert_eq!(sent.display_name, "Gönderilmiş");
    assert!(!boxes.iter().find(|b| b.display_name == "Klasörler").unwrap().selectable);

    let selected = session
        .select("INBOX", Some(QresyncParams { uid_validity: 5, modseq: 100 }))
        .await?;
    assert_eq!(selected.uid_validity, Some(5));
    assert_eq!(selected.uid_next, Some(10));
    assert_eq!(selected.highest_modseq, Some(120));
    assert_eq!(selected.exists, 3);
    assert_eq!(selected.vanished, vec![2..=3, 7..=7]);
    assert_eq!(selected.changed.len(), 1);
    assert!(selected.changed[0].flags.read && selected.changed[0].flags.forwarded);
    assert_eq!(selected.changed[0].modseq, Some(115));

    assert_eq!(session.uid_search_from(9).await?, vec![9], "N:* sınırın altındakileri döndürebilir");
    let summaries = session.fetch_summaries(&[9]).await?;
    assert_eq!(summaries[0].size, 12);
    assert!(summaries[0].flags.flagged);
    assert_eq!(summaries[0].internal_date, Some(1_764_572_400_000));

    let first = session.fetch_chunk(9, Section::Full, 0, 8).await?;
    let second = session.fetch_chunk(9, Section::Full, 8, 8).await?;
    assert_eq!([first, second].concat(), b"Subject: x\r\n");

    session.store_flags(&[4], StoreMode::Add, &["\\Seen"]).await?;
    assert_eq!(session.move_message(4, "Arşiv").await?, Some(77));

    let outcome = session.idle(Duration::from_secs(5), &Notify::new(), &CancellationToken::new()).await?;
    assert_eq!(outcome, IdleOutcome::Changed);
    session.logout().await?;

    let log = log.lock().unwrap();
    assert!(log.iter().any(|l| l.ends_with("LOGIN \"deniz@example.com\" \"parola\"")));
    assert!(log.iter().any(|l| l.ends_with("UID STORE 4 +FLAGS.SILENT (\\Seen)")));
    assert!(log.iter().any(|l| l.ends_with("UID MOVE 4 \"Arşiv\"")));
    assert!(log.iter().any(|l| l == "DONE"));
    Ok(())
}

#[tokio::test]
async fn rejected_login_is_auth_required_and_unknown_command_is_validation() -> DomainResult<()> {
    let (endpoint, _) = start().await;
    let result = connector(endpoint.clone(), "yanlis").connect().await;
    assert!(matches!(result, Err(DomainError::AuthRequired(_))), "{:?}", result.err());

    let mut session = connector(endpoint, "parola").connect().await?;
    let result = session.uid_search_all().await;
    assert!(matches!(result, Err(DomainError::Validation(_))), "{result:?}");
    // Reddedilen komuttan sonra oturum kullanılabilir kalır.
    assert_eq!(session.list_mailboxes().await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn append_streams_literal_and_reads_appenduid() -> DomainResult<()> {
    let (endpoint, log) = start().await;
    let mut session = connector(endpoint, "parola").connect().await?;
    let message = "Subject: Kopya\r\n\r\n".to_owned() + &"gövde satırı\r\n".repeat(10_000);
    let size = message.len() as u64;
    let uid = session
        .append("Sent", &["\\Seen"], size, Box::pin(std::io::Cursor::new(message.clone().into_bytes())))
        .await?;
    assert_eq!(uid, Some(31));

    // Sunucu literal'den önce reddederse oturum kullanılabilir kalır.
    let rejected = session.append("Yok", &[], 3, Box::pin(std::io::Cursor::new(b"abc".to_vec()))).await;
    assert!(matches!(rejected, Err(DomainError::Validation(_))), "{rejected:?}");
    assert_eq!(session.list_mailboxes().await?.len(), 3);

    // Bildirilen boyuttan kısa akış: bağlantı bırakılır, sonraki çağrı yeniden bağlanmayı ister.
    let short = session.append("Sent", &[], 10, Box::pin(std::io::Cursor::new(b"abc".to_vec()))).await;
    assert!(matches!(short, Err(DomainError::Integrity(_))), "{short:?}");
    assert!(matches!(session.list_mailboxes().await, Err(DomainError::Network(_))));

    let log = log.lock().unwrap();
    assert!(log.iter().any(|l| l.ends_with(&format!("APPEND \"Sent\" (\\Seen) {{{size}}}"))));
    assert!(log.iter().any(|l| *l == format!("LITERAL {message}")));
    Ok(())
}
