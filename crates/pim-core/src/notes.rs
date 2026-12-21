//! Notlar: düz metin, Markdown veya HTML (zengin metin) notlar.
//!
//! HTML gövde olduğu gibi saklanır; görüntülenirken uygulama katmanı
//! `security-vault` temizleyicisinden geçirir (e-posta gövdeleriyle aynı
//! kurallar). Arama dizini HTML'i düz metne çevirerek dizinler.

use rustlook_core::ids::{AccountId, NoteId};
use rustlook_core::model::{NoteFormat, NoteRecord};
use rustlook_core::DomainResult;
use std::sync::Arc;
use storage_sync::Storage;

/// Hızlı notta başlığa alınacak en fazla karakter.
const TITLE_CHARS: usize = 80;

/// Not hizmeti.
#[derive(Debug, Clone)]
pub struct NoteService {
    storage: Arc<Storage>,
}

impl NoteService {
    /// Yeni hizmet.
    #[must_use]
    pub const fn new(storage: Arc<Storage>) -> Self {
        Self { storage }
    }

    /// Notu kaydeder (gövde en fazla 1 MB).
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn save(&self, note: NoteRecord) -> DomainResult<i64> {
        self.storage.writer().save_note(note).await
    }

    /// Notu siler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete(&self, id: NoteId) -> DomainResult<bool> {
        self.storage.writer().delete_note(id).await
    }

    /// Düz metinden hızlı not: başlık ilk dolu satırdır (en fazla 80 karakter).
    /// `account` yoksa not yerel kalır (hiçbir hesapla eşitlenmez).
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn quick_note(&self, account: Option<AccountId>, text: &str) -> DomainResult<NoteRecord> {
        let note = NoteRecord {
            id: NoteId::new(),
            account_id: account,
            remote_id: None,
            title: title_from(text),
            format: NoteFormat::Plain,
            body: text.to_owned(),
            color: None,
            is_pinned: false,
        };
        self.save(note.clone()).await?;
        Ok(note)
    }
}

/// Metnin ilk dolu satırından başlık.
#[must_use]
pub fn title_from(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut title: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        title.push('…');
    }
    if title.is_empty() { "Yeni not".to_owned() } else { title }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(title_from("\n  Alışveriş listesi \nsüt"), "Alışveriş listesi");
        assert_eq!(title_from("   "), "Yeni not");
        assert_eq!(title_from(&"ş".repeat(100)).chars().count(), 81);
    }
}
