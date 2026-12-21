//! Sans-IO, satır tabanlı MIME belirteçleyici.
//!
//! Girdi istenen boyutta parçalarla [`MimeTokenizer::feed`]'e verilir; çıktı
//! [`MimeEvent`] dizisidir. Bellek kullanımı girdi boyutundan bağımsızdır: en
//! fazla bir başlık bloğu ([`ParseLimits::max_header_block`]), bir uzun satır
//! parçası ([`LONG_LINE`]) ve bir çıktı arabelleği ([`DATA_CHUNK`]) tutulur.
//!
//! Kurallar (RFC 2046):
//!
//! - Sınır satırı `--sınır` (kapanış `--sınır--`) ile başlar, sonda boşluk olabilir.
//! - Sınırdan önceki satır sonu sınıra aittir, parçanın içeriğine değil.
//! - İç içe multipart'larda dıştaki bir sınır içtekileri de kapatır.
//! - Kapanış sınırı olmadan biten ileti kesik sayılır (uyarı), içerik yine de verilir.

use super::headers::{MessageHeaders, PartHeaders, parse_header_block};
use super::transfer::TransferDecoder;
use crate::{ParseLimits, ParseWarning};

/// Bu uzunluğu aşan ve satır sonu görülmeyen veri, satır tamamlanmadan işlenir
/// (böyle uzun bir satır sınır olamaz).
pub(crate) const LONG_LINE: usize = 8 * 1024;
/// Çözülmüş veri bu boyutta parçalar halinde verilir.
pub(crate) const DATA_CHUNK: usize = 64 * 1024;

/// Yaprak parça bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartInfo {
    /// IMAP tarzı parça yolu (`1`, `2.1` ...).
    pub path: String,
    /// İçerik başlıkları.
    pub headers: PartHeaders,
}

/// Belirteçleyici çıktısı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MimeEvent {
    /// Kök iletinin zarf başlıkları (her zaman ilk olay).
    RootHeaders(Box<MessageHeaders>),
    /// Yaprak parça başladı.
    PartStart(PartInfo),
    /// Parçanın aktarım kodlaması çözülmüş verisi.
    PartData(Vec<u8>),
    /// Parça bitti.
    PartEnd,
    /// Ölümcül olmayan sorun.
    Warning(ParseWarning),
}

#[derive(Debug)]
struct Frame {
    /// `--` + sınır.
    delimiter: Vec<u8>,
    /// Bu multipart'ın parça yolu (kök için boş).
    path: String,
    children: u32,
    digest: bool,
}

#[derive(Debug)]
enum State {
    Headers {
        path: String,
        default_type: &'static str,
        block: Vec<u8>,
    },
    Preamble,
    Body {
        /// `None`: parça sınırı aşıldı, içerik atlanıyor.
        decoder: Option<TransferDecoder>,
    },
    Epilogue,
}

enum Boundary {
    Delimiter(usize),
    Close(usize),
}

/// Satır tabanlı MIME belirteçleyici.
#[derive(Debug)]
pub(crate) struct MimeTokenizer {
    limits: ParseLimits,
    state: State,
    frames: Vec<Frame>,
    pending: Vec<u8>,
    /// Önceki içerik satırının sonu; sonraki satır sınır değilse içeriğe eklenir.
    pending_eol: Option<&'static [u8]>,
    /// Önceki veri, satır sonu görülmeden işlendi: sıradaki bayt satır başı değil.
    mid_line: bool,
    out: Vec<u8>,
    leaf_count: usize,
    root_emitted: bool,
}

fn split_eol(line: &[u8]) -> (&[u8], &'static [u8]) {
    if let Some(content) = line.strip_suffix(b"\r\n") {
        (content, b"\r\n")
    } else if let Some(content) = line.strip_suffix(b"\n") {
        (content, b"\n")
    } else {
        (line, b"")
    }
}

fn trim_end_ws(mut line: &[u8]) -> &[u8] {
    while let Some(rest) = line.strip_suffix(b" ").or_else(|| line.strip_suffix(b"\t")) {
        line = rest;
    }
    line
}

impl MimeTokenizer {
    pub(crate) fn new(limits: ParseLimits) -> Self {
        Self {
            limits,
            state: State::Headers {
                path: String::new(),
                default_type: "text/plain",
                block: Vec::new(),
            },
            frames: Vec::new(),
            pending: Vec::new(),
            pending_eol: None,
            mid_line: false,
            out: Vec::new(),
            leaf_count: 0,
            root_emitted: false,
        }
    }

    /// Girdiyi işler; üretilen olayları `events`'e ekler.
    pub(crate) fn feed(&mut self, input: &[u8], events: &mut Vec<MimeEvent>) {
        let mut buffer = std::mem::take(&mut self.pending);
        buffer.extend_from_slice(input);
        let mut start = 0;
        while let Some(offset) = buffer.get(start..).and_then(|rest| rest.iter().position(|&b| b == b'\n')) {
            let end = start + offset + 1;
            if let Some(line) = buffer.get(start..end) {
                self.line(line, true, events);
            }
            start = end;
        }
        let rest_len = buffer.len().saturating_sub(start);
        if rest_len > LONG_LINE && !matches!(self.state, State::Headers { .. }) {
            if let Some(partial) = buffer.get(start..) {
                self.line(partial, false, events);
            }
            start = buffer.len();
        }
        buffer.drain(..start);
        self.pending = buffer;
        self.flush_out(events, false);
    }

    /// Akış sonu.
    pub(crate) fn finish(&mut self, events: &mut Vec<MimeEvent>) {
        let rest = std::mem::take(&mut self.pending);
        if !rest.is_empty() {
            self.line(&rest, true, events);
        }
        if let State::Headers { .. } = self.state {
            self.end_headers(events);
        }
        if matches!(self.state, State::Body { .. }) {
            // Sonda sınır yok: son satır sonu içeriğe aittir.
            if let (Some(eol), State::Body { decoder: Some(decoder) }) = (self.pending_eol.take(), &mut self.state) {
                decoder.decode(eol, &mut self.out);
            }
            self.end_leaf(events);
        }
        if !self.frames.is_empty() {
            events.push(MimeEvent::Warning(ParseWarning::Truncated));
            self.frames.clear();
        }
        self.state = State::Epilogue;
    }

    fn boundary(&self, line: &[u8]) -> Option<Boundary> {
        if !line.starts_with(b"--") || self.frames.is_empty() {
            return None;
        }
        let line = trim_end_ws(split_eol(line).0);
        for (index, frame) in self.frames.iter().enumerate().rev() {
            if let Some(rest) = line.strip_prefix(frame.delimiter.as_slice()) {
                if rest.is_empty() {
                    return Some(Boundary::Delimiter(index));
                }
                if rest == b"--" {
                    return Some(Boundary::Close(index));
                }
            }
        }
        None
    }

    fn line(&mut self, line: &[u8], complete: bool, events: &mut Vec<MimeEvent>) {
        let continuation = std::mem::replace(&mut self.mid_line, !complete);
        if !continuation && let Some(boundary) = self.boundary(line) {
            self.on_boundary(boundary, events);
            return;
        }
        match &mut self.state {
            State::Headers { block, path, .. } => {
                let blank = split_eol(line).0.is_empty();
                let oversized = block.len() + line.len() > self.limits.max_header_block;
                if blank {
                    self.end_headers(events);
                } else if oversized {
                    let part = if path.is_empty() { "1".to_owned() } else { path.clone() };
                    events.push(MimeEvent::Warning(ParseWarning::HeaderBlockTooLarge { part }));
                    self.end_headers(events);
                    self.body_line(line, complete);
                } else {
                    block.extend_from_slice(line);
                }
            }
            State::Body { .. } => self.body_line(line, complete),
            State::Preamble | State::Epilogue => {}
        }
        if self.out.len() >= DATA_CHUNK {
            self.flush_out(events, true);
        }
    }

    fn body_line(&mut self, line: &[u8], complete: bool) {
        let State::Body { decoder } = &mut self.state else {
            return;
        };
        let (content, eol) = if complete { split_eol(line) } else { (line, &b""[..]) };
        let Some(decoder) = decoder else {
            self.pending_eol = None;
            return;
        };
        if let Some(previous) = self.pending_eol.take() {
            decoder.decode(previous, &mut self.out);
        }
        decoder.decode(content, &mut self.out);
        self.pending_eol = (!eol.is_empty()).then_some(eol);
    }

    fn on_boundary(&mut self, boundary: Boundary, events: &mut Vec<MimeEvent>) {
        if let State::Headers { .. } = self.state {
            // Gövdesiz parça: başlıklar bitmeden sınır geldi.
            self.end_headers(events);
        }
        if let State::Body { .. } = self.state {
            self.pending_eol = None;
            self.end_leaf(events);
        }
        match boundary {
            Boundary::Delimiter(index) => {
                self.frames.truncate(index + 1);
                let Some(frame) = self.frames.last_mut() else {
                    return;
                };
                frame.children += 1;
                let path = if frame.path.is_empty() {
                    frame.children.to_string()
                } else {
                    format!("{}.{}", frame.path, frame.children)
                };
                self.state = State::Headers {
                    path,
                    default_type: if frame.digest { "message/rfc822" } else { "text/plain" },
                    block: Vec::new(),
                };
            }
            Boundary::Close(index) => {
                self.frames.truncate(index);
                self.state = State::Epilogue;
            }
        }
    }

    fn end_headers(&mut self, events: &mut Vec<MimeEvent>) {
        let State::Headers {
            path,
            default_type,
            block,
        } = std::mem::replace(&mut self.state, State::Epilogue)
        else {
            return;
        };
        let root = !self.root_emitted;
        let (headers, envelope) = parse_header_block(&block, default_type, root);
        if root {
            self.root_emitted = true;
            events.push(MimeEvent::RootHeaders(Box::new(envelope.unwrap_or_default())));
        }
        let path_for_leaf = if path.is_empty() { "1".to_owned() } else { path.clone() };

        if headers.is_multipart()
            && let Some(boundary) = headers.boundary.as_deref()
        {
            if self.frames.len() < self.limits.max_depth {
                self.frames.push(Frame {
                    delimiter: [b"--".as_slice(), boundary.as_bytes()].concat(),
                    path,
                    children: 0,
                    digest: headers.content_type == "multipart/digest",
                });
                self.state = State::Preamble;
                return;
            }
            events.push(MimeEvent::Warning(ParseWarning::DepthLimit {
                part: path_for_leaf.clone(),
            }));
        }

        self.leaf_count += 1;
        if self.leaf_count > self.limits.max_parts {
            if self.leaf_count == self.limits.max_parts + 1 {
                events.push(MimeEvent::Warning(ParseWarning::PartLimit));
            }
            self.state = State::Body { decoder: None };
            return;
        }
        let decoder = TransferDecoder::new(headers.transfer_encoding);
        events.push(MimeEvent::PartStart(PartInfo {
            path: path_for_leaf,
            headers,
        }));
        self.pending_eol = None;
        self.state = State::Body { decoder: Some(decoder) };
    }

    fn end_leaf(&mut self, events: &mut Vec<MimeEvent>) {
        let state = std::mem::replace(&mut self.state, State::Epilogue);
        if let State::Body { decoder: Some(mut decoder) } = state {
            decoder.finish(&mut self.out);
            self.flush_out(events, true);
            events.push(MimeEvent::PartEnd);
        }
    }

    fn flush_out(&mut self, events: &mut Vec<MimeEvent>, force: bool) {
        if !self.out.is_empty() && (force || self.out.len() >= DATA_CHUNK) {
            events.push(MimeEvent::PartData(std::mem::take(&mut self.out)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Olayları sadeleştirir: (yol, tür, içerik).
    type Parts = Vec<(String, String, Vec<u8>)>;

    fn run(input: &[u8], chunk: usize) -> (Parts, Vec<ParseWarning>) {
        let mut tokenizer = MimeTokenizer::new(ParseLimits::default());
        let mut events = Vec::new();
        for piece in input.chunks(chunk.max(1)) {
            tokenizer.feed(piece, &mut events);
        }
        tokenizer.finish(&mut events);
        let mut parts = Vec::new();
        let mut warnings = Vec::new();
        for event in events {
            match event {
                MimeEvent::PartStart(info) => parts.push((info.path, info.headers.content_type, Vec::new())),
                MimeEvent::PartData(data) => {
                    if let Some(last) = parts.last_mut() {
                        last.2.extend_from_slice(&data);
                    }
                }
                MimeEvent::Warning(w) => warnings.push(w),
                MimeEvent::RootHeaders(_) | MimeEvent::PartEnd => {}
            }
        }
        (parts, warnings)
    }

    const NESTED: &[u8] = b"From: a@b\r\nContent-Type: multipart/mixed; boundary=\"dis\"\r\n\r\n\
preamble\r\n--dis\r\nContent-Type: multipart/alternative; boundary=ic\r\n\r\n--ic\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\nD\xC3\xBCz metin\r\nikinci sat\xC4\xB1r\r\n--ic\r\n\
Content-Type: text/html\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n<p>HTML=3D</p>\r\n--ic--\r\n\
--dis\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n\
AAEC\r\nAwQF\r\n--dis--\r\nepilogue\r\n";

    #[test]
    fn nested_multipart_any_chunking() {
        for chunk in [1, 2, 3, 7, 64, 4096] {
            let (parts, warnings) = run(NESTED, chunk);
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(parts.len(), 3, "chunk {chunk}");
            assert_eq!(parts[0].0, "1.1");
            assert_eq!(parts[0].2, "Düz metin\r\nikinci satır".as_bytes());
            assert_eq!(parts[1].0, "1.2");
            assert_eq!(parts[1].2, b"<p>HTML=</p>");
            assert_eq!(parts[2].0, "2");
            assert_eq!(parts[2].2, vec![0, 1, 2, 3, 4, 5]);
        }
    }

    #[test]
    fn single_part_message_keeps_trailing_newline() {
        let (parts, _) = run(b"Subject: x\r\n\r\nsatir1\r\nsatir2\r\n", 5);
        assert_eq!(parts, vec![("1".into(), "text/plain".into(), b"satir1\r\nsatir2\r\n".to_vec())]);
    }

    #[test]
    fn truncated_multipart_warns_but_keeps_content() {
        let (parts, warnings) = run(b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n\r\nyar\xC4\xB1m", 4);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].2, "yarım".as_bytes());
        assert_eq!(warnings, vec![ParseWarning::Truncated]);
    }

    #[test]
    fn long_lines_stream_without_buffering() {
        let mut input = b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n\r\n".to_vec();
        input.extend(std::iter::repeat_n(b'a', 100_000));
        input.extend_from_slice(b"\r\n--x--\r\n");
        let mut tokenizer = MimeTokenizer::new(ParseLimits::default());
        let mut events = Vec::new();
        let mut max_pending = 0;
        for piece in input.chunks(1000) {
            tokenizer.feed(piece, &mut events);
            max_pending = max_pending.max(tokenizer.pending.len());
        }
        tokenizer.finish(&mut events);
        assert!(max_pending <= LONG_LINE + 1000, "{max_pending}");
        let total: usize = events
            .iter()
            .map(|e| if let MimeEvent::PartData(d) = e { d.len() } else { 0 })
            .sum();
        assert_eq!(total, 100_000);
    }

    #[test]
    fn boundary_lookalikes_are_content() {
        let input = b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n\r\n--xy\r\n-- x\r\n--x--\r\n";
        let (parts, _) = run(input, 3);
        assert_eq!(parts[0].2, b"--xy\r\n-- x");
    }

    #[test]
    fn depth_limit_turns_part_into_leaf() {
        let limits = ParseLimits {
            max_depth: 1,
            ..ParseLimits::default()
        };
        let mut tokenizer = MimeTokenizer::new(limits);
        let mut events = Vec::new();
        tokenizer.feed(
            b"Content-Type: multipart/mixed; boundary=a\r\n\r\n--a\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nx\r\n--b--\r\n--a--\r\n",
            &mut events,
        );
        tokenizer.finish(&mut events);
        assert!(events.iter().any(|e| matches!(e, MimeEvent::Warning(ParseWarning::DepthLimit { .. }))));
        assert!(events.iter().any(|e| matches!(e, MimeEvent::PartStart(info) if info.headers.content_type == "multipart/mixed")));
    }
}
