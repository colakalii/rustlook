//! Klasör modeli.

use crate::ids::{AccountId, FolderId};

str_enum! {
    /// Klasörün özel rolü. `Custom` dışındaki her rol hesap başına en fazla bir kez bulunur.
    pub enum FolderRole {
        /// Gelen Kutusu.
        Inbox => "inbox",
        /// Gönderilmiş Öğeler.
        Sent => "sent",
        /// Taslaklar.
        Drafts => "drafts",
        /// Giden Kutusu (yerel gönderim kuyruğu).
        Outbox => "outbox",
        /// Silinmiş Öğeler.
        Trash => "trash",
        /// Gereksiz E-posta.
        Junk => "junk",
        /// Arşiv.
        Archive => "archive",
        /// Tüm postalar (Gmail).
        All => "all",
        /// Kullanıcı klasörü.
        Custom => "custom",
    }
}

/// Yeni klasör ya da sunucudan gelen klasör bilgisi.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NewFolder {
    /// Kimlik.
    pub id: FolderId,
    /// Sahibi olan hesap.
    pub account_id: AccountId,
    /// Üst klasör.
    pub parent_id: Option<FolderId>,
    /// Sunucudaki kimlik (IMAP mailbox adı, Graph id). `None` = yalnızca yerel.
    pub remote_id: Option<String>,
    /// Görünen ad.
    pub name: String,
    /// Rol.
    pub role: FolderRole,
}
