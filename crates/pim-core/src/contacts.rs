//! Kişiler: `.vcf` içe/dışa aktarım, fotoğrafların blob deposuna yazılması,
//! adresten kişi çözümleme.

use crate::contentline::LineLimits;
use crate::store;
use crate::vcard::{self, ParsedContact};
use base64::Engine as _;
use rustlook_core::ids::{AddressBookId, ContactId};
use rustlook_core::model::{BlobHash, ContactRecord};
use rustlook_core::{DomainError, DomainResult};
use std::sync::Arc;
use storage_sync::Storage;

/// Kabul edilen en büyük fotoğraf (çözülmüş).
pub const MAX_PHOTO_BYTES: usize = 2 * 1024 * 1024;

/// `.vcf` içe aktarma raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactImport {
    /// Yeni kişiler.
    pub created: u64,
    /// UID eşleşmesiyle güncellenenler.
    pub updated: u64,
    /// Kaydedilen kişiler.
    pub contact_ids: Vec<ContactId>,
    /// Uyarılar.
    pub warnings: Vec<String>,
}

/// Kişi hizmeti.
#[derive(Debug, Clone)]
pub struct ContactService {
    storage: Arc<Storage>,
    limits: LineLimits,
}

impl ContactService {
    /// Yeni hizmet.
    #[must_use]
    pub fn new(storage: Arc<Storage>) -> Self {
        Self { storage, limits: LineLimits::default() }
    }

    /// Kişiyi kaydeder.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn save(&self, contact: ContactRecord) -> DomainResult<i64> {
        self.storage.writer().save_contact(contact).await
    }

    /// Kişiyi siler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete(&self, id: ContactId) -> DomainResult<bool> {
        self.storage.writer().delete_contact(id).await
    }

    /// `.vcf` metnini adres defterine aktarır. Aynı `UID`'li kişi güncellenir
    /// (kimlik ve uzak eşleme korunur). Bozuk kart veya fotoğraf yalnız o
    /// öğeyi etkiler ve uyarı olarak raporlanır.
    ///
    /// # Errors
    /// Dosya ayrıştırılamazsa veya depolama hatası.
    pub async fn import_vcf(&self, book: AddressBookId, text: &str) -> DomainResult<ContactImport> {
        let parsed = vcard::parse_vcards(text, self.limits)?;
        let mut report = ContactImport { warnings: parsed.warnings, ..ContactImport::default() };
        for ParsedContact { mut record, photo_base64, .. } in parsed.contacts {
            let existing = match record.vcard_uid.as_deref() {
                Some(uid) => match store::find_contact_by_uid(&self.storage, book, uid).await? {
                    Some(id) => store::load_contact(&self.storage, id).await?,
                    None => None,
                },
                None => None,
            };
            record.address_book_id = book;
            record.id = existing.as_ref().map_or_else(ContactId::new, |c| c.id);
            record.remote_id = existing.as_ref().and_then(|c| c.remote_id.clone());
            record.etag = existing.as_ref().and_then(|c| c.etag.clone());
            record.photo_blob = match photo_base64 {
                Some(data) => match self.store_photo(&data).await {
                    Ok(hash) => Some(hash),
                    Err(e) => {
                        report.warnings.push(format!("{}: fotoğraf atlandı ({e})", record.display_name));
                        existing.as_ref().and_then(|c| c.photo_blob)
                    }
                },
                None => existing.as_ref().and_then(|c| c.photo_blob),
            };
            let name = record.display_name.clone();
            let id = record.id;
            match self.save(record).await {
                Ok(_) => {
                    if existing.is_some() {
                        report.updated += 1;
                    } else {
                        report.created += 1;
                    }
                    report.contact_ids.push(id);
                }
                Err(DomainError::Validation(reason)) => report.warnings.push(format!("{name}: {reason}")),
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }

    async fn store_photo(&self, data: &str) -> DomainResult<BlobHash> {
        // base64 4 karakter → 3 bayt: sınırı çözmeden önce denetle.
        if data.len() / 4 * 3 > MAX_PHOTO_BYTES + 3 {
            return Err(DomainError::Validation("fotoğraf 2 MB'tan büyük".into()));
        }
        let cleaned: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(cleaned.as_bytes())
            .map_err(|e| DomainError::Validation(format!("fotoğraf base64 değil: {e}")))?;
        let blob = self.storage.store_blob(std::io::Cursor::new(bytes)).await?;
        Ok(blob.hash)
    }

    /// Adres defterindeki kişileri vCard 4.0 olarak yazar (fotoğraflar
    /// dışarıda kalır; blob deposundan ayrıca dışa aktarılır).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn export_vcf(&self, book: AddressBookId) -> DomainResult<String> {
        let contacts = store::contacts_in_book(&self.storage, book).await?;
        Ok(vcard::write_vcards(&contacts))
    }

    /// E-posta adresine ait kişiler (gönderen kartı, otomatik tamamlama).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn resolve(&self, address: &str) -> DomainResult<Vec<ContactRecord>> {
        store::contacts_by_email(&self.storage, address).await
    }
}
