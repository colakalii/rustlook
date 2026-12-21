//! PST kategorileri ve dağıtım listeleri.
//!
//! - Kategoriler hesabın kategori tablosuna adıyla eşlenir (yoksa addan
//!   türetilen sabit bir renkle oluşturulur); e-posta, etkinlik ve görevlere
//!   bağlanır. Kişilerde kategori tablosu olmadığından kişi kategorileri
//!   aktarılmaz.
//! - Dağıtım listeleri aktarımın **sonunda** kişi grubu olarak yazılır; böylece
//!   listeden sonra okunan kişiler de üyeye bağlanır. Yarıda kalan aktarımda
//!   gruplar deftere yazılmadığından yeniden denemede tekrar okunur.

use super::Run;
use rustlook_core::DomainResult;
use rustlook_core::ids::{CategoryId, ContactGroupId, ContactId, MessageId};
use rustlook_core::model::{ContactGroup, ContactGroupMember, ImportItemKind};
use parser_engine::pst::PstItem;
use parser_engine::pst::convert::{self, PstDistList};

/// Outlook'un varsayılan kategori renklerine yakın palet.
const PALETTE: [&str; 12] = [
    "#E7484E", "#F08A3C", "#F5C342", "#5DB85C", "#3AA6A0", "#4A8FE2", "#7B61C9", "#C25AA6", "#8C6D52", "#6F7C88",
    "#2F6F4E", "#A23B3B",
];

/// Ada göre sabit renk (FNV-1a).
pub(super) fn color_for(name: &str) -> &'static str {
    let hash = name.to_lowercase().bytes().fold(0x811C_9DC5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    let index = usize::try_from(hash).unwrap_or(0) % PALETTE.len();
    PALETTE.get(index).copied().unwrap_or("#6F7C88")
}

impl Run<'_> {
    /// Kategori adlarını kimliklere çevirir (gerekirse oluşturur; çalıştırma boyunca önbellekli).
    pub(super) async fn category_ids(&mut self, names: &[String]) -> DomainResult<Vec<CategoryId>> {
        let missing: Vec<(String, String)> = names
            .iter()
            .filter(|n| !self.categories.contains_key(n.as_str()))
            .map(|n| (n.clone(), color_for(n).to_owned()))
            .collect();
        if !missing.is_empty() {
            let ids = self.importer.storage.writer().ensure_categories(self.account, missing.clone()).await?;
            for ((name, _), id) in missing.into_iter().zip(ids) {
                self.categories.insert(name, id);
            }
        }
        let mut out: Vec<CategoryId> = names.iter().filter_map(|n| self.categories.get(n.as_str()).copied()).collect();
        out.dedup();
        Ok(out)
    }

    /// Yazılan e-postaların kategorilerini bağlar.
    pub(super) async fn link_message_categories(&mut self, pending: Vec<(MessageId, Vec<String>)>) -> DomainResult<()> {
        for (message, names) in pending {
            let ids = self.category_ids(&names).await?;
            if !ids.is_empty() {
                self.importer.storage.writer().add_message_categories(vec![message], ids).await?;
            }
        }
        Ok(())
    }

    /// Dağıtım listesini sona kadar bekletir.
    pub(super) fn distribution_list(&mut self, item: &PstItem, key: String, codepage: u16) {
        let list = convert::distribution_list(item, codepage);
        for warning in &list.warnings {
            self.warn(warning.clone());
        }
        self.pending_groups.push((key, list));
    }

    /// Bekleyen dağıtım listelerini kişi grubu olarak yazar.
    pub(super) async fn save_groups(&mut self) -> DomainResult<()> {
        if self.pending_groups.is_empty() {
            return Ok(());
        }
        let book = self.address_book().await?;
        for (key, list) in std::mem::take(&mut self.pending_groups) {
            let PstDistList { name, notes, members, .. } = list;
            let id = ContactGroupId::from_uuid(self.id(&key));
            let members = members
                .into_iter()
                .map(|m| ContactGroupMember {
                    contact_id: m.contact_key.map(|nid| ContactId::from_uuid(self.id(&format!("item:{nid:x}")))),
                    display_name: m.display_name,
                    address: m.address,
                })
                .collect();
            let group = ContactGroup { id, address_book_id: book, remote_id: None, name: name.clone(), notes, members };
            match self.importer.storage.writer().save_contact_group(group).await {
                Ok(_) => {
                    self.record(key, ImportItemKind::ContactGroup, Some(id.as_uuid())).await?;
                    self.report.groups += 1;
                }
                Err(rustlook_core::DomainError::Validation(reason)) => {
                    self.warn(format!("{name}: dağıtım listesi aktarılamadı ({reason})"));
                    self.record(key, ImportItemKind::Skipped, None).await?;
                    self.report.skipped += 1;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::color_for;

    #[test]
    fn color_is_stable_and_case_insensitive() {
        assert_eq!(color_for("Müşteri"), color_for("müşteri"));
        assert!(color_for("İş").starts_with('#'));
    }
}
