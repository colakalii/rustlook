//! Gizli değerler ve kimlik bilgisi kasası portu.
//!
//! Parolalar, OAuth2 yenileme belirteçleri ve yerel şifreleme anahtarlarının ana
//! malzemesi yalnızca [`Secret`] içinde taşınır: bellekte bırakıldığında sıfırlanır,
//! `Debug` çıktısında görünmez, `Clone` edilemez (kopyası bilinçli
//! [`Secret::duplicate`] ile alınır). Kalıcı saklama [`SecretStore`] trait'i
//! arkasındadır; üretim uygulaması `security-vault` crate'indeki işletim sistemi
//! kasasıdır, testlerde bellek içi sahte kullanılır.

use crate::{DomainError, DomainResult};
use std::fmt;
use zeroize::Zeroizing;

/// Bellekten çıkarken sıfırlanan gizli bayt dizisi.
pub struct Secret(Zeroizing<Vec<u8>>);

impl Secret {
    /// Baytları sahiplenir.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// UTF-8 metinden (ör. parola).
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        Self::new(text.as_bytes().to_vec())
    }

    /// Ham baytlar.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// UTF-8 metin olarak.
    ///
    /// # Errors
    /// İçerik geçerli UTF-8 değilse [`DomainError::Integrity`].
    pub fn expose_text(&self) -> DomainResult<&str> {
        std::str::from_utf8(&self.0).map_err(|_| DomainError::Integrity("gizli değer UTF-8 değil".into()))
    }

    /// Bilinçli kopya (ör. başka bir göreve taşımak için).
    #[must_use]
    pub fn duplicate(&self) -> Self {
        Self::new(self.0.to_vec())
    }

    /// Bayt uzunluğu.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Boş mu.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret(<gizli, {} bayt>)", self.0.len())
    }
}

impl PartialEq for Secret {
    /// Sabit zamanlı karşılaştırma (uzunluk dışında içerik sızdırmaz).
    fn eq(&self, other: &Self) -> bool {
        if self.0.len() != other.0.len() {
            return false;
        }
        self.0.iter().zip(other.0.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

impl Eq for Secret {}

/// Kasadaki bir girdinin adresi: servis + ad (ör. `outlookrust` + `account/<id>/password`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SecretKey {
    service: String,
    name: String,
}

impl SecretKey {
    /// En uzun servis/ad (bazı platform kasalarının sınırı).
    pub const MAX_LEN: usize = 255;

    /// Doğrulanmış anahtar.
    ///
    /// # Errors
    /// Boş, çok uzun veya kontrol karakteri içeren değerlerde [`DomainError::Validation`].
    pub fn new(service: impl Into<String>, name: impl Into<String>) -> DomainResult<Self> {
        let service = service.into();
        let name = name.into();
        for (what, value) in [("servis", &service), ("ad", &name)] {
            if value.is_empty() || value.len() > Self::MAX_LEN || value.chars().any(char::is_control) {
                return Err(DomainError::Validation(format!(
                    "kasa anahtarı {what} 1..={} yazdırılabilir karakter olmalı",
                    Self::MAX_LEN
                )));
            }
        }
        Ok(Self { service, name })
    }

    /// Servis (uygulama) adı.
    #[must_use]
    pub fn service(&self) -> &str {
        &self.service
    }

    /// Girdi adı.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.service, self.name)
    }
}

/// Kalıcı gizli değer kasası.
///
/// Uygulamalar engelleyici platform çağrılarını Tokio işçi iş parçacıklarında
/// yapmamalıdır (`spawn_blocking`).
#[async_trait::async_trait]
pub trait SecretStore: Send + Sync + 'static {
    /// Değeri okur; yoksa `None`.
    async fn get(&self, key: &SecretKey) -> DomainResult<Option<Secret>>;
    /// Değeri yazar (varsa üzerine).
    async fn set(&self, key: &SecretKey, secret: &Secret) -> DomainResult<()>;
    /// Değeri siler; silinecek bir şey varsa `true`.
    async fn delete(&self, key: &SecretKey) -> DomainResult<bool>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_hides_content_and_compares() {
        let a = Secret::from_text("parola123");
        assert!(!format!("{a:?}").contains("parola"));
        assert_eq!(a, a.duplicate());
        assert_ne!(a, Secret::from_text("parola124"));
        assert_ne!(a, Secret::from_text("parola"));
    }

    #[test]
    fn secret_key_validation() {
        assert!(SecretKey::new("outlookrust", "account/1/password").is_ok());
        assert!(SecretKey::new("", "x").is_err());
        assert!(SecretKey::new("s", "a\nb").is_err());
        assert!(SecretKey::new("s", "x".repeat(256)).is_err());
    }
}
