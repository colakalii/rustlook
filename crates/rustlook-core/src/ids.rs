//! Tip-güvenli kimlikler.
//!
//! Her kimlik bir UUIDv7 sarmalayıcısıdır: zaman sıralı olduğu için SQLite
//! B-tree'lerine sona ekleme yapar ve `sync_queue` gibi tablolarda doğal FIFO
//! sırası verir. Farklı varlık kimlikleri birbirine karıştırılamaz
//! (`MessageId` beklenen yere `FolderId` verilemez).

use crate::DomainError;
use std::fmt;
use uuid::Uuid;

macro_rules! define_id {
    ($( $(#[$meta:meta])* $name:ident ),+ $(,)?) => {
        $(
            $(#[$meta])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
            #[serde(transparent)]
            pub struct $name(Uuid);

            impl $name {
                /// Yeni, zaman sıralı (UUIDv7) kimlik üretir.
                #[must_use]
                pub fn new() -> Self {
                    Self(Uuid::now_v7())
                }

                /// Var olan bir UUID'yi sarar.
                #[must_use]
                pub const fn from_uuid(value: Uuid) -> Self {
                    Self(value)
                }

                /// İçteki UUID.
                #[must_use]
                pub const fn as_uuid(&self) -> Uuid {
                    self.0
                }

                /// 16 baytlık gösterim (SQLite `BLOB`).
                #[must_use]
                pub const fn to_bytes(self) -> [u8; 16] {
                    *self.0.as_bytes()
                }

                /// 16 baytlık dilimden oluşturur.
                ///
                /// # Errors
                /// Dilim 16 bayt değilse [`DomainError::Integrity`].
                pub fn from_slice(bytes: &[u8]) -> Result<Self, DomainError> {
                    Uuid::from_slice(bytes).map(Self).map_err(|e| {
                        DomainError::Integrity(format!("{}: geçersiz kimlik: {e}", stringify!($name)))
                    })
                }
            }

            impl Default for $name {
                fn default() -> Self {
                    Self::new()
                }
            }

            impl fmt::Display for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    fmt::Display::fmt(&self.0, f)
                }
            }

            impl From<$name> for Uuid {
                fn from(value: $name) -> Self {
                    value.0
                }
            }
        )+
    };
}

define_id! {
    /// Posta hesabı.
    AccountId,
    /// Klasör.
    FolderId,
    /// E-posta.
    MessageId,
    /// Konuşma zinciri.
    ThreadId,
    /// E-posta eki.
    AttachmentId,
    /// Renk kategorisi.
    CategoryId,
    /// Takvim.
    CalendarId,
    /// Takvim etkinliği.
    EventId,
    /// Adres defteri.
    AddressBookId,
    /// Kişi.
    ContactId,
    /// Kişi grubu (dağıtım listesi).
    ContactGroupId,
    /// Görev listesi.
    TaskListId,
    /// Görev.
    TaskId,
    /// Not.
    NoteId,
    /// Hatırlatıcı.
    ReminderId,
    /// Kural.
    RuleId,
    /// Çevrimdışı kuyruk komutu.
    CommandId,
    /// Senkronizasyon çalıştırması.
    SyncRunId,
    /// İçe aktarma çalıştırması (PST göçü).
    ImportRunId,
    /// UI komutunu sonuç olaylarıyla ilişkilendiren kimlik.
    CorrelationId,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_time_ordered_and_roundtrip() -> Result<(), DomainError> {
        let first = MessageId::new();
        let second = MessageId::new();
        assert!(first < second);
        assert_eq!(MessageId::from_slice(&first.to_bytes())?, first);
        Ok(())
    }

    #[test]
    fn rejects_wrong_length() {
        assert!(FolderId::from_slice(&[1, 2, 3]).is_err());
    }
}
