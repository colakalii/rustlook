//! Kişi grupları (Outlook dağıtım listeleri): kaydetme, listeleme ve
//! gönderim için adreslere açma.

use crate::store::{col, db};
use rustlook_core::ids::{AddressBookId, ContactGroupId, ContactId};
use rustlook_core::model::{ContactGroup, ContactGroupMember};
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashSet;
use std::sync::Arc;
use storage_sync::Storage;

/// Listeleme özeti (üyeler yüklenmeden).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactGroupSummary {
    /// Kimlik.
    pub id: ContactGroupId,
    /// Ad.
    pub name: String,
    /// Üye sayısı.
    pub member_count: u32,
}

/// Gruptan çözülmüş alıcı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    /// Görünen ad.
    pub display_name: Option<String>,
    /// Adres.
    pub address: String,
}

/// Adres defterindeki gruplar (ada göre).
///
/// # Errors
/// Depolama hatası.
pub async fn groups_in_book(storage: &Storage, book: AddressBookId) -> DomainResult<Vec<ContactGroupSummary>> {
    let rows = sqlx::query(
        "SELECT g.id, g.name, (SELECT COUNT(*) FROM contact_group_members m WHERE m.group_id = g.id) AS member_count \
           FROM contact_groups g WHERE g.address_book_id = ? ORDER BY g.name",
    )
    .bind(book.as_uuid())
    .fetch_all(storage.read().pool())
    .await
    .map_err(db("kişi grupları"))?;
    rows.iter()
        .map(|row| {
            Ok(ContactGroupSummary {
                id: ContactGroupId::from_uuid(col(row, "id")?),
                name: col(row, "name")?,
                member_count: u32::try_from(col::<i64>(row, "member_count")?).unwrap_or(u32::MAX),
            })
        })
        .collect()
}

/// Grubu üyeleriyle yükler.
///
/// # Errors
/// Depolama hatası.
pub async fn load_group(storage: &Storage, id: ContactGroupId) -> DomainResult<Option<ContactGroup>> {
    let pool = storage.read().pool();
    let Some(row) = sqlx::query("SELECT id, address_book_id, remote_id, name, notes FROM contact_groups WHERE id = ?")
        .bind(id.as_uuid())
        .fetch_optional(pool)
        .await
        .map_err(db("kişi grubu"))?
    else {
        return Ok(None);
    };
    let members = sqlx::query(
        "SELECT contact_id, display_name, address FROM contact_group_members WHERE group_id = ? ORDER BY position",
    )
    .bind(id.as_uuid())
    .fetch_all(pool)
    .await
    .map_err(db("grup üyeleri"))?
    .iter()
    .map(|m| {
        Ok(ContactGroupMember {
            contact_id: col::<Option<uuid::Uuid>>(m, "contact_id")?.map(ContactId::from_uuid),
            display_name: col(m, "display_name")?,
            address: col(m, "address")?,
        })
    })
    .collect::<DomainResult<Vec<_>>>()?;
    Ok(Some(ContactGroup {
        id,
        address_book_id: AddressBookId::from_uuid(col(&row, "address_book_id")?),
        remote_id: col(&row, "remote_id")?,
        name: col(&row, "name")?,
        notes: col(&row, "notes")?,
        members,
    }))
}

/// Kişi grubu hizmeti.
#[derive(Debug, Clone)]
pub struct ContactGroupService {
    storage: Arc<Storage>,
}

impl ContactGroupService {
    /// Yeni hizmet.
    #[must_use]
    pub fn new(storage: Arc<Storage>) -> Self {
        Self { storage }
    }

    /// Grubu kaydeder; yeni revizyonu döndürür.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn save(&self, group: ContactGroup) -> DomainResult<i64> {
        self.storage.writer().save_contact_group(group).await
    }

    /// Grubu siler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete(&self, id: ContactGroupId) -> DomainResult<bool> {
        self.storage.writer().delete_contact_group(id).await
    }

    /// Adres defterindeki gruplar.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn list(&self, book: AddressBookId) -> DomainResult<Vec<ContactGroupSummary>> {
        groups_in_book(&self.storage, book).await
    }

    /// Grubu yükler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn load(&self, id: ContactGroupId) -> DomainResult<Option<ContactGroup>> {
        load_group(&self.storage, id).await
    }

    /// Grubu gönderim için alıcılara açar. Kişiye bağlı üyede kişinin güncel
    /// birincil adresi kullanılır (kişi silindiyse kayıtlı adres); aynı adres
    /// bir kez yer alır (büyük/küçük harf duyarsız).
    ///
    /// # Errors
    /// Grup yoksa veya depolama hatası.
    pub async fn expand(&self, id: ContactGroupId) -> DomainResult<Vec<Recipient>> {
        let group = self
            .load(id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "contact_group", id: id.to_string() })?;
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(group.members.len());
        for member in group.members {
            let mut recipient = Recipient { display_name: member.display_name, address: member.address };
            if let Some(contact_id) = member.contact_id
                && let Some(contact) = crate::store::load_contact(&self.storage, contact_id).await?
            {
                let current = contact.emails.iter().find(|e| e.address.eq_ignore_ascii_case(&recipient.address));
                if current.is_none()
                    && let Some(first) = contact.emails.iter().find(|e| e.is_primary).or_else(|| contact.emails.first())
                {
                    recipient.address.clone_from(&first.address);
                }
                if recipient.display_name.is_none() {
                    recipient.display_name = Some(contact.display_name.clone());
                }
            }
            if seen.insert(recipient.address.to_lowercase()) {
                out.push(recipient);
            }
        }
        Ok(out)
    }
}
