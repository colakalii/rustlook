//! SASL ilk yanıtları: `PLAIN` (RFC 4616) ve `XOAUTH2` (Google/Microsoft).
//!
//! Çıktılar parola/token içerdiğinden `Zeroizing` ile döner ve bırakıldığında silinir.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use zeroize::Zeroizing;

fn reject_separators(value: &[u8], what: &str) -> DomainResult<()> {
    if value.iter().any(|&b| b == 0 || b == 0x01 || b == b'\r' || b == b'\n') {
        return Err(DomainError::Validation(format!("{what} denetim karakteri içeremez")));
    }
    Ok(())
}

/// `PLAIN` için çözülmüş yanıt (`\0kullanıcı\0parola`); base64 kodlamayı taşıyıcı yapar.
///
/// # Errors
/// Kullanıcı adı veya parola NUL/CR/LF içerirse.
pub fn plain_message(username: &str, password: &Secret) -> DomainResult<Zeroizing<Vec<u8>>> {
    reject_separators(username.as_bytes(), "kullanıcı adı")?;
    reject_separators(password.expose(), "parola")?;
    let mut out = Zeroizing::new(Vec::with_capacity(username.len() + password.len() + 2));
    out.push(0);
    out.extend_from_slice(username.as_bytes());
    out.push(0);
    out.extend_from_slice(password.expose());
    Ok(out)
}

/// `XOAUTH2` için çözülmüş yanıt: `user=<u>\x01auth=Bearer <token>\x01\x01`.
///
/// # Errors
/// Kullanıcı adı veya token ayraç/denetim karakteri içerirse.
pub fn xoauth2_message(username: &str, access_token: &Secret) -> DomainResult<Zeroizing<Vec<u8>>> {
    reject_separators(username.as_bytes(), "kullanıcı adı")?;
    reject_separators(access_token.expose(), "erişim token'ı")?;
    let mut out = Zeroizing::new(Vec::with_capacity(username.len() + access_token.len() + 24));
    out.extend_from_slice(b"user=");
    out.extend_from_slice(username.as_bytes());
    out.extend_from_slice(b"\x01auth=Bearer ");
    out.extend_from_slice(access_token.expose());
    out.extend_from_slice(b"\x01\x01");
    Ok(out)
}

/// Base64 kodlama (SMTP `AUTH` satırı için).
#[must_use]
pub fn encode(message: &[u8]) -> Zeroizing<String> {
    Zeroizing::new(BASE64.encode(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xoauth2_matches_reference_format() -> DomainResult<()> {
        let message = xoauth2_message("someuser@example.com", &Secret::from_text("ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg"))?;
        // Google'ın belgelediği örnek çıktı.
        assert_eq!(
            encode(&message).as_str(),
            "dXNlcj1zb21ldXNlckBleGFtcGxlLmNvbQFhdXRoPUJlYXJlciB5YTI5LnZGOWRmdDRxbVRjMk52YjNSbGNrQmhkSFJoZG1semRHRXVZMjl0Q2cBAQ=="
        );
        Ok(())
    }

    #[test]
    fn plain_and_injection() -> DomainResult<()> {
        assert_eq!(plain_message("deniz", &Secret::from_text("p"))?.as_slice(), b"\0deniz\0p");
        assert!(plain_message("a\r\nli", &Secret::from_text("p")).is_err());
        assert!(xoauth2_message("deniz", &Secret::from_text("t\x01x")).is_err());
        Ok(())
    }
}
