//! MIME sürücüsünün uçtan uca testleri (gerçekçi iletilerle).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::DomainResult;
use rustlook_core::model::Importance;
use parser_engine::mime::{AttachmentSource, MemorySink, PartSink, SinkPart, parse_message};
use parser_engine::{ParseLimits, ParseWarning};
use std::io::Cursor;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::AsyncWrite;

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for (i, chunk) in data.chunks(3).enumerate() {
        if i > 0 && i % 19 == 0 {
            out.push_str("\r\n");
        }
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for j in 0..4 {
            if j <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * j)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Gerçek bir istemcinin üreteceğine benzer ileti.
fn rich_message() -> Vec<u8> {
    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
    let pdf = b"%PDF-1.7 sahte icerik".to_vec();
    format!(
        "Return-Path: <ayse@ornek.com>\r\n\
         Message-ID: <m1@ornek.com>\r\n\
         From: =?UTF-8?Q?Ay=C5=9Fe?= <ayse@ornek.com>\r\n\
         To: deniz@ornek.com\r\n\
         Subject: =?ISO-8859-9?Q?Haftal=FDk_rapor?=\r\n\
         Date: Mon, 14 Dec 2026 10:00:00 +0300\r\n\
         Importance: Low\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"=_dis\"\r\n\
         \r\n\
         This is a multi-part message in MIME format.\r\n\
         --=_dis\r\n\
         Content-Type: multipart/related; boundary=\"=_rel\"\r\n\
         \r\n\
         --=_rel\r\n\
         Content-Type: multipart/alternative; boundary=\"=_alt\"\r\n\
         \r\n\
         --=_alt\r\n\
         Content-Type: text/plain; charset=iso-8859-9\r\n\
         Content-Transfer-Encoding: quoted-printable\r\n\
         \r\n\
         Merhaba Deniz,\r\n\
         \r\n\
         Haftal=FDk rapor ektedir. =DEirket sonu=E7lar=FD iyi. =\r\n\
         Te=FEekk=FCrler.\r\n\
         --=_alt\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         {html}\r\n\
         --=_alt--\r\n\
         --=_rel\r\n\
         Content-Type: image/png; name=logo.png\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-ID: <logo@ornek>\r\n\
         \r\n\
         {png}\r\n\
         --=_rel--\r\n\
         --=_dis\r\n\
         Content-Type: application/pdf\r\n\
         Content-Disposition: attachment; filename*=UTF-8''Rapor%20%C3%B6zeti.pdf\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         {pdf}\r\n\
         --=_dis--\r\n",
        html = base64("<p>Merhaba <b>Deniz</b>, <img src=\"cid:logo@ornek\"></p>".as_bytes()),
        png = base64(&png),
        pdf = base64(&pdf),
    )
    .into_bytes()
}

#[tokio::test]
async fn rich_message_is_classified_and_decoded() -> DomainResult<()> {
    let raw = rich_message();
    let parsed = parse_message(Cursor::new(raw.clone()), &mut MemorySink, &ParseLimits::default()).await?;

    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    assert_eq!(parsed.raw_size, raw.len() as u64);
    assert_eq!(parsed.headers.subject, "Haftalık rapor");
    assert_eq!(parsed.headers.importance, Importance::Low);
    assert_eq!(parsed.headers.message_id.as_deref(), Some("m1@ornek.com"));

    let text = String::from_utf8(parsed.text_body.as_ref().unwrap().stored.clone()).unwrap();
    assert_eq!(text, "Merhaba Deniz,\r\n\r\nHaftalık rapor ektedir. Şirket sonuçları iyi. Teşekkürler.");
    let html = String::from_utf8(parsed.html_body.as_ref().unwrap().stored.clone()).unwrap();
    assert!(html.contains("<b>Deniz</b>"));
    assert_eq!(parsed.snippet, "Merhaba Deniz, Haftalık rapor ektedir. Şirket sonuçları iyi. Teşekkürler.");

    assert_eq!(parsed.attachments.len(), 2);
    let logo = parsed.attachment_by_content_id("logo@ornek").unwrap();
    assert!(logo.inline);
    assert_eq!(logo.content_type, "image/png");
    assert_eq!(&logo.stored[..4], b"\x89PNG");
    let pdf = &parsed.attachments[1];
    assert!(!pdf.inline);
    assert_eq!(pdf.filename.as_deref(), Some("Rapor özeti.pdf"));
    assert_eq!(pdf.stored, b"%PDF-1.7 sahte icerik");
    assert_eq!(pdf.source, AttachmentSource::Mime);
    assert!(parsed.has_attachments());

    // Parça boyutundan bağımsız aynı sonuç.
    for chunk in [1usize, 7, 300] {
        let reader = tokio_test_reader(&raw, chunk);
        let again = parse_message(reader, &mut MemorySink, &ParseLimits::default()).await?;
        assert_eq!(again, parsed, "chunk {chunk}");
    }
    Ok(())
}

/// Her `read` çağrısında en fazla `chunk` bayt veren okuyucu.
fn tokio_test_reader(data: &[u8], chunk: usize) -> impl tokio::io::AsyncRead + Unpin + Send {
    struct Chunked {
        data: Vec<u8>,
        pos: usize,
        chunk: usize,
    }
    impl tokio::io::AsyncRead for Chunked {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let end = (self.pos + self.chunk).min(self.data.len()).min(self.pos + buf.remaining());
            let slice = self.data[self.pos..end].to_vec();
            buf.put_slice(&slice);
            self.pos = end;
            Poll::Ready(Ok(()))
        }
    }
    Chunked {
        data: data.to_vec(),
        pos: 0,
        chunk,
    }
}

/// İçeriği tutmayan, yalnızca sayan sink: büyük eklerin akışla geçtiğini doğrular.
#[derive(Default)]
struct CountingSink {
    max_write: usize,
}

struct Counter {
    bytes: u64,
    checksum: u64,
    max_write: usize,
}

impl AsyncWrite for Counter {
    fn poll_write(mut self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        self.bytes += buf.len() as u64;
        self.max_write = self.max_write.max(buf.len());
        for &b in buf {
            self.checksum = self.checksum.wrapping_mul(31).wrapping_add(u64::from(b));
        }
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[async_trait::async_trait]
impl PartSink for CountingSink {
    type Writer = Counter;
    type Stored = (u64, u64);

    async fn create(&mut self, _part: &SinkPart) -> DomainResult<Counter> {
        Ok(Counter {
            bytes: 0,
            checksum: 0,
            max_write: 0,
        })
    }

    async fn finish(&mut self, writer: Counter) -> DomainResult<(u64, u64)> {
        self.max_write = self.max_write.max(writer.max_write);
        Ok((writer.bytes, writer.checksum))
    }
}

#[tokio::test]
async fn large_attachment_streams_in_bounded_chunks() -> DomainResult<()> {
    let payload: Vec<u8> = (0..6_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let mut raw = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nek\r\n--b\r\n\
Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=buyuk.bin\r\n\
Content-Transfer-Encoding: base64\r\n\r\n"
        .to_vec();
    raw.extend_from_slice(base64(&payload).as_bytes());
    raw.extend_from_slice(b"\r\n--b--\r\n");

    let mut sink = CountingSink::default();
    let parsed = parse_message(Cursor::new(raw), &mut sink, &ParseLimits::default()).await?;
    let expected = payload.iter().fold(0u64, |acc, &b| acc.wrapping_mul(31).wrapping_add(u64::from(b)));
    assert_eq!(parsed.attachments.len(), 1);
    assert_eq!(parsed.attachments[0].size, payload.len() as u64);
    assert_eq!(parsed.attachments[0].stored, (payload.len() as u64, expected));
    assert!(sink.max_write <= 128 * 1024, "parça yazımı sınırlı olmalı: {}", sink.max_write);
    Ok(())
}

#[tokio::test]
async fn plain_rfc822_and_html_only_snippet() -> DomainResult<()> {
    let plain = b"From: a@b.c\r\nSubject: Basit\r\n\r\nSadece   metin\r\nikinci satir\r\n";
    let parsed = parse_message(Cursor::new(plain.to_vec()), &mut MemorySink, &ParseLimits::default()).await?;
    assert_eq!(parsed.text_body.as_ref().unwrap().stored, b"Sadece   metin\r\nikinci satir\r\n");
    assert_eq!(parsed.snippet, "Sadece metin ikinci satir");
    assert!(!parsed.has_attachments());

    let html = b"Subject: H\r\nContent-Type: text/html; charset=windows-1254\r\n\r\n<html><body><p>G\xFCzel <b>g\xFCn</b></p><script>x</script></body></html>";
    let parsed = parse_message(Cursor::new(html.to_vec()), &mut MemorySink, &ParseLimits::default()).await?;
    assert!(parsed.text_body.is_none());
    assert!(parsed.snippet.starts_with("Güzel gün"), "{}", parsed.snippet);

    // Aracının (ör. Google Grupları) koyduğu gerçek U+FFFD önizlemede boşluk olur.
    let relayed = "Subject: R\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\u{fffd} Sayın Emrah Bey\u{fffd}merhaba,\r\n";
    let parsed = parse_message(Cursor::new(relayed.as_bytes().to_vec()), &mut MemorySink, &ParseLimits::default()).await?;
    assert_eq!(parsed.snippet, "Sayın Emrah Bey merhaba,");
    Ok(())
}

#[tokio::test]
async fn unknown_charset_and_second_text_part_become_attachment() -> DomainResult<()> {
    let raw = b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain; charset=x-yok\r\n\r\nabc\r\n\
--x\r\nContent-Type: text/plain\r\n\r\nikinci\r\n--x--\r\n";
    let parsed = parse_message(Cursor::new(raw.to_vec()), &mut MemorySink, &ParseLimits::default()).await?;
    assert!(matches!(parsed.warnings.as_slice(), [ParseWarning::UnknownCharset { .. }]));
    assert_eq!(parsed.attachments.len(), 1);
    assert_eq!(parsed.attachments[0].stored, b"ikinci");
    Ok(())
}
