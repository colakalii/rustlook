//! Güvenli e-posta MIME sarmalayıcıları: `multipart/signed` (RFC 1847, 5751,
//! 3156), `application/pkcs7-mime` ve `multipart/encrypted`.
//!
//! İşlevler bir MIME **varlığı** üzerinde çalışır (başlıklar + gövde). Üst
//! düzey iletide bu, RFC 5322 başlıklarıyla birlikte tüm iletidir; çıktılar
//! yalnız `Content-*` başlıklarını içerir, çağıran Kimden/Kime/Konu
//! başlıklarını önüne ekler.

use base64::Engine as _;
use rustlook_core::{DomainError, DomainResult};

fn invalid(message: impl Into<String>) -> DomainError {
    DomainError::Validation(message.into())
}

/// Varlığın güvenlik türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecureKind {
    /// `multipart/signed; protocol="application/pkcs7-signature"`.
    SmimeSigned,
    /// `application/pkcs7-mime; smime-type=signed-data` (içerik imzanın içinde).
    SmimeOpaqueSigned,
    /// `application/pkcs7-mime; smime-type=enveloped-data`.
    SmimeEnveloped,
    /// `multipart/signed; protocol="application/pgp-signature"`.
    PgpSigned,
    /// `multipart/encrypted; protocol="application/pgp-encrypted"`.
    PgpEncrypted,
    /// Korumasız.
    Plain,
}

/// Ayrıştırılmış başlık bölümü.
#[derive(Debug, Clone)]
pub(crate) struct Entity<'a> {
    headers: Vec<(String, String)>,
    pub(crate) body: &'a [u8],
}

impl<'a> Entity<'a> {
    pub(crate) fn parse(raw: &'a [u8]) -> Self {
        let (head, body) = split_head(raw);
        let text = String::from_utf8_lossy(head);
        let mut headers: Vec<(String, String)> = Vec::new();
        for line in text.split('\n').map(|l| l.trim_end_matches('\r')) {
            if line.starts_with([' ', '\t']) {
                if let Some(last) = headers.last_mut() {
                    last.1.push(' ');
                    last.1.push_str(line.trim());
                }
            } else if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
        }
        Self { headers, body }
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// `Content-Type` ana değeri (küçük harf) ve parametreleri.
    pub(crate) fn content_type(&self) -> (String, Vec<(String, String)>) {
        parse_content_type(self.header("content-type").unwrap_or("text/plain"))
    }

    pub(crate) fn param(&self, name: &str) -> Option<String> {
        self.content_type().1.into_iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    /// Aktarım kodlaması çözülmüş gövde.
    pub(crate) fn decoded_body(&self) -> DomainResult<Vec<u8>> {
        match self.header("content-transfer-encoding").map(str::to_ascii_lowercase).as_deref() {
            Some("base64") => {
                let cleaned: Vec<u8> = self.body.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
                base64::engine::general_purpose::STANDARD
                    .decode(&cleaned)
                    .map_err(|e| invalid(format!("base64 gövde çözülemedi: {e}")))
            }
            _ => Ok(self.body.to_vec()),
        }
    }
}

fn split_head(raw: &[u8]) -> (&[u8], &[u8]) {
    let crlf = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| (p, p + 4));
    let lf = raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, p + 2));
    match (crlf, lf) {
        (Some(a), Some(b)) if b.0 < a.0 => (raw.get(..b.0).unwrap_or_default(), raw.get(b.1..).unwrap_or_default()),
        (Some(a), _) => (raw.get(..a.0).unwrap_or_default(), raw.get(a.1..).unwrap_or_default()),
        (None, Some(b)) => (raw.get(..b.0).unwrap_or_default(), raw.get(b.1..).unwrap_or_default()),
        (None, None) => (raw, &[]),
    }
}

fn parse_content_type(value: &str) -> (String, Vec<(String, String)>) {
    let mut parts = split_params(value).into_iter();
    let main = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let params = parts
        .filter_map(|p| {
            let (name, value) = p.split_once('=')?;
            let value = value.trim();
            let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value).replace("\\\"", "\"");
            Some((name.trim().to_ascii_lowercase(), value))
        })
        .collect();
    (main, params)
}

/// `;` ile böler, tırnak içini korur.
fn split_params(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for c in value.chars() {
        match c {
            '\\' if quoted && !escaped => {
                escaped = true;
                current.push(c);
                continue;
            }
            '"' if !escaped => quoted = !quoted,
            ';' if !quoted => {
                out.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        escaped = false;
        current.push(c);
    }
    out.push(current);
    out
}

/// Varlığın güvenlik türünü belirler.
#[must_use]
pub fn classify(entity: &[u8]) -> SecureKind {
    let parsed = Entity::parse(entity);
    let (main, params) = parsed.content_type();
    let param = |name: &str| params.iter().find(|(n, _)| n == name).map(|(_, v)| v.to_ascii_lowercase());
    match main.as_str() {
        "multipart/signed" => match param("protocol").as_deref() {
            Some("application/pkcs7-signature" | "application/x-pkcs7-signature") => SecureKind::SmimeSigned,
            Some("application/pgp-signature") => SecureKind::PgpSigned,
            _ => SecureKind::Plain,
        },
        "application/pkcs7-mime" | "application/x-pkcs7-mime" => match param("smime-type").as_deref() {
            Some("signed-data") => SecureKind::SmimeOpaqueSigned,
            Some("enveloped-data" | "authenveloped-data") | None => SecureKind::SmimeEnveloped,
            Some(_) => SecureKind::Plain,
        },
        "multipart/encrypted" if param("protocol").as_deref() == Some("application/pgp-encrypted") => SecureKind::PgpEncrypted,
        _ => SecureKind::Plain,
    }
}

/// Çok parçalı gövdeyi ham parçalara böler. Her parça, sınır satırından
/// sonraki ilk bayttan, bir sonraki sınırın önündeki CRLF'ye kadardır
/// (RFC 2046 §5.1.1; imza bu baytlar üzerinden hesaplanır).
pub(crate) fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> DomainResult<Vec<&'a [u8]>> {
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    let mut starts: Vec<(usize, usize, bool)> = Vec::new(); // (sınırın başı, içeriğin başı, kapanış mı)
    let mut line_start = 0;
    while line_start <= body.len() {
        let line_end = body.get(line_start..).and_then(|rest| rest.iter().position(|b| *b == b'\n')).map_or(body.len(), |p| line_start + p);
        let line = body.get(line_start..line_end).unwrap_or_default();
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(delimiter) {
            let rest = line.get(delimiter.len()..).unwrap_or_default();
            let closing = rest.starts_with(b"--");
            if closing || rest.iter().all(|b| *b == b' ' || *b == b'\t') {
                starts.push((line_start, (line_end + 1).min(body.len()), closing));
                if closing {
                    break;
                }
            }
        }
        line_start = line_end + 1;
    }
    let mut parts = Vec::new();
    for pair in starts.windows(2) {
        let [(_, content_start, closing), (next_start, _, _)] = pair else { continue };
        if *closing {
            break;
        }
        let mut end = *next_start;
        if end > *content_start && body.get(end - 1) == Some(&b'\n') {
            end -= 1;
            if end > *content_start && body.get(end - 1) == Some(&b'\r') {
                end -= 1;
            }
        }
        parts.push(body.get(*content_start..end.max(*content_start)).unwrap_or_default());
    }
    if parts.is_empty() {
        return Err(invalid("çok parçalı gövdede parça bulunamadı"));
    }
    Ok(parts)
}

/// `multipart/signed` parçaları.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedParts<'a> {
    /// İmzalanan varlığın ham baytları (başlıkları dahil).
    pub signed: &'a [u8],
    /// Çözülmüş imza (CMS DER veya zırhlı PGP).
    pub signature: Vec<u8>,
}

/// `multipart/signed` varlığını böler.
///
/// # Errors
/// Sınır yoksa veya iki parça bulunamazsa.
pub fn split_signed(entity: &[u8]) -> DomainResult<SignedParts<'_>> {
    let parsed = Entity::parse(entity);
    let boundary = parsed.param("boundary").ok_or_else(|| invalid("multipart/signed sınırı yok"))?;
    let parts = split_multipart(parsed.body, &boundary)?;
    let (signed, signature) = match parts.as_slice() {
        [signed, signature, ..] => (*signed, *signature),
        _ => return Err(invalid("multipart/signed iki parça içermeli")),
    };
    Ok(SignedParts { signed, signature: Entity::parse(signature).decoded_body()? })
}

/// `application/pkcs7-mime` gövdesini (DER) çıkarır.
///
/// # Errors
/// Gövde çözülemezse.
pub fn pkcs7_payload(entity: &[u8]) -> DomainResult<Vec<u8>> {
    Entity::parse(entity).decoded_body()
}

/// `multipart/encrypted` (PGP) varlığından şifreli iletiyi çıkarır.
///
/// # Errors
/// Yapı RFC 3156'ya uymuyorsa.
pub fn pgp_encrypted_payload(entity: &[u8]) -> DomainResult<Vec<u8>> {
    let parsed = Entity::parse(entity);
    let boundary = parsed.param("boundary").ok_or_else(|| invalid("multipart/encrypted sınırı yok"))?;
    let parts = split_multipart(parsed.body, &boundary)?;
    let payload = parts.get(1).ok_or_else(|| invalid("multipart/encrypted iki parça içermeli"))?;
    Entity::parse(payload).decoded_body()
}

/// Satır sonlarını CRLF'ye çevirir (imzalanacak varlık için kanonik biçim).
#[must_use]
pub fn canonicalize(entity: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entity.len() + entity.len() / 32);
    let mut previous = 0_u8;
    for &b in entity {
        if b == b'\n' && previous != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        previous = b;
    }
    out
}

fn boundary(tag: &str) -> String {
    let mut bytes = [0_u8; 12];
    let random = aws_lc_rs::rand::SystemRandom::new();
    let _ = aws_lc_rs::rand::SecureRandom::fill(&random, &mut bytes);
    format!("----=_{tag}_{}", hex::encode(bytes))
}

fn base64_lines(data: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 76 * 2 + 2);
    for chunk in encoded.as_bytes().chunks(76) {
        out.push_str(&String::from_utf8_lossy(chunk));
        out.push_str("\r\n");
    }
    out
}

/// `multipart/signed` varlığı üretir. `signed` kanonik (CRLF) olmalıdır.
#[must_use]
pub fn build_signed(signed: &[u8], signature: &[u8], pgp: bool, micalg: &str) -> Vec<u8> {
    let b = boundary("signed");
    let (protocol, signature_part) = if pgp {
        (
            "application/pgp-signature",
            format!("Content-Type: application/pgp-signature; name=\"signature.asc\"\r\nContent-Description: OpenPGP digital signature\r\nContent-Disposition: attachment; filename=\"signature.asc\"\r\n\r\n{}\r\n", String::from_utf8_lossy(signature).trim_end()),
        )
    } else {
        (
            "application/pkcs7-signature",
            format!("Content-Type: application/pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7s\"\r\n\r\n{}", base64_lines(signature)),
        )
    };
    let micalg = if pgp { format!("pgp-{}", micalg.replace('-', "")) } else { micalg.to_owned() };
    let mut out = format!(
        "MIME-Version: 1.0\r\nContent-Type: multipart/signed; protocol=\"{protocol}\"; micalg={micalg}; boundary=\"{b}\"\r\n\r\nThis is a cryptographically signed message in MIME format.\r\n\r\n--{b}\r\n"
    )
    .into_bytes();
    out.extend_from_slice(signed);
    out.extend_from_slice(format!("\r\n--{b}\r\n{signature_part}\r\n--{b}--\r\n").as_bytes());
    out
}

/// `application/pkcs7-mime` varlığı üretir (`enveloped-data` veya `signed-data`).
#[must_use]
pub fn build_pkcs7(der: &[u8], smime_type: &str) -> Vec<u8> {
    format!(
        "MIME-Version: 1.0\r\nContent-Type: application/pkcs7-mime; smime-type={smime_type}; name=\"smime.p7m\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7m\"\r\n\r\n{}",
        base64_lines(der)
    )
    .into_bytes()
}

/// PGP/MIME `multipart/encrypted` varlığı üretir.
#[must_use]
pub fn build_pgp_encrypted(armored: &str) -> Vec<u8> {
    let b = boundary("encrypted");
    format!(
        "MIME-Version: 1.0\r\nContent-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=\"{b}\"\r\n\r\nThis is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)\r\n\r\n--{b}\r\nContent-Type: application/pgp-encrypted\r\nContent-Description: PGP/MIME version identification\r\n\r\nVersion: 1\r\n\r\n--{b}\r\nContent-Type: application/octet-stream; name=\"encrypted.asc\"\r\nContent-Description: OpenPGP encrypted message\r\nContent-Disposition: inline; filename=\"encrypted.asc\"\r\n\r\n{}\r\n\r\n--{b}--\r\n",
        armored.trim_end()
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_parts_exclude_delimiter_crlf() -> DomainResult<()> {
        let entity = b"Content-Type: multipart/signed; protocol=\"application/pgp-signature\";\r\n micalg=pgp-sha256; boundary=\"b;1\"\r\n\r\npreamble\r\n--b;1\r\nContent-Type: text/plain\r\n\r\nmerhaba\r\n--b;1\r\nContent-Type: application/pgp-signature\r\n\r\n-----BEGIN PGP SIGNATURE-----\r\n--b;1--\r\nepilogue";
        assert_eq!(classify(entity), SecureKind::PgpSigned);
        let parts = split_signed(entity)?;
        assert_eq!(parts.signed, b"Content-Type: text/plain\r\n\r\nmerhaba");
        assert_eq!(parts.signature, b"-----BEGIN PGP SIGNATURE-----");
        Ok(())
    }

    #[test]
    fn classify_variants() {
        assert_eq!(classify(b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\r\n\r\nx"), SecureKind::SmimeEnveloped);
        assert_eq!(classify(b"Content-Type: application/x-pkcs7-mime; smime-type=\"signed-data\"\r\n\r\nx"), SecureKind::SmimeOpaqueSigned);
        assert_eq!(classify(b"Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=x\n\nx"), SecureKind::PgpEncrypted);
        assert_eq!(classify(b"Content-Type: text/plain\r\n\r\nx"), SecureKind::Plain);
        assert_eq!(classify(b"Subject: x\r\n\r\nno content type"), SecureKind::Plain);
    }

    #[test]
    fn canonical_line_endings() {
        assert_eq!(canonicalize(b"a\nb\r\nc\n"), b"a\r\nb\r\nc\r\n");
    }
}
