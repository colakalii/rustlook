//! `Content-ID` ve `cid:` adresleri.
//!
//! RFC 2392: `Content-ID: <logo@ornek>` başlığına HTML içinden `cid:logo@ornek`
//! (gerekirse yüzde kodlamalı) ile atıf yapılır. Her iki tarafı aynı biçime
//! getirmek eşleşmeyi güvenilir kılar.

/// `<logo@ornek>` / ` logo@ornek ` → `logo@ornek`; boşsa `None`.
#[must_use]
pub fn normalize_content_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(trimmed)
        .trim();
    (!inner.is_empty()).then(|| inner.to_owned())
}

/// `cid:logo%40ornek` → `logo@ornek`; `cid:` ile başlamıyorsa `None`.
#[must_use]
pub fn content_id_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let rest = trimmed.get(..4).filter(|p| p.eq_ignore_ascii_case("cid:")).and(trimmed.get(4..))?;
    normalize_content_id(&percent_decode(rest))
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = ((*h as char).to_digit(16), (*l as char).to_digit(16))
            && let Ok(decoded) = u8::try_from(h * 16 + l)
        {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_both_forms() {
        assert_eq!(normalize_content_id(" <logo@ornek> ").as_deref(), Some("logo@ornek"));
        assert_eq!(normalize_content_id("logo@ornek").as_deref(), Some("logo@ornek"));
        assert_eq!(normalize_content_id("<>"), None);
        assert_eq!(content_id_from_url("CID:logo%40ornek").as_deref(), Some("logo@ornek"));
        assert_eq!(content_id_from_url("https://x"), None);
    }
}
