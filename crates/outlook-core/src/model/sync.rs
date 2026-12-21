//! Sunucu senkronizasyonunun depoyla paylaştığı durum tipleri.

use crate::ids::{AccountId, FolderId, MessageId};
use crate::model::{FolderRole, MessageFlags};

/// Bir IMAP klasörünün son bilinen senkronizasyon durumu (RFC 7162).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderSyncState {
    /// `UIDVALIDITY`: değişirse yerel UID'ler geçersizdir.
    pub uid_validity: Option<u32>,
    /// `UIDNEXT`: bundan küçük UID'ler görülmüş kabul edilir.
    pub uid_next: Option<u32>,
    /// `HIGHESTMODSEQ`: CONDSTORE/QRESYNC delta başlangıcı.
    pub highest_modseq: Option<u64>,
    /// Son başarılı senkronizasyon (epoch ms).
    pub last_synced_at: Option<i64>,
}

/// Senkronizasyonun gördüğü yerel klasör.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncFolder {
    /// Yerel kimlik.
    pub id: FolderId,
    /// Sunucudaki ad (IMAP mailbox adı). `None` = yalnızca yerel.
    pub remote_id: Option<String>,
    /// Görünen ad.
    pub name: String,
    /// Rol.
    pub role: FolderRole,
    /// Senkronize edilsin mi?
    pub sync_enabled: bool,
    /// Durum.
    pub state: FolderSyncState,
}

/// Sunucudaki bayrak değişikliği (`FETCH (UID FLAGS MODSEQ)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteFlagUpdate {
    /// UID.
    pub uid: u32,
    /// Sunucudaki bayraklar.
    pub flags: MessageFlags,
    /// İletinin `MODSEQ` değeri.
    pub modseq: Option<u64>,
}

/// Bir e-postanın sunucudaki yeri.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLocation {
    /// E-posta.
    pub message_id: MessageId,
    /// Hesap.
    pub account_id: AccountId,
    /// Yerel klasör.
    pub folder_id: FolderId,
    /// Klasörün sunucudaki adı.
    pub folder_remote_id: Option<String>,
    /// UID.
    pub remote_uid: Option<u32>,
    /// Graph/EWS kimliği (POP3'te `pop3:` önekli UIDL).
    pub remote_id: Option<String>,
}

/// POP3 UIDL defterindeki kayıt: sunucuda görülmüş ve yerele indirilmiş ileti.
///
/// Defter e-postadan bağımsızdır; kullanıcı e-postayı yerelde kalıcı olarak
/// silse bile UIDL kalır, böylece ileti sunucudan bir daha indirilmez.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pop3Seen {
    /// Sunucunun verdiği kalıcı kimlik (RFC 1939 `UIDL`).
    pub uidl: String,
    /// İlk indirildiği an (epoch ms); "N gün sonra sunucudan sil" kuralı için.
    pub first_seen_at: i64,
    /// Yerel e-posta hâlâ var mı? (`false` = kullanıcı kalıcı olarak sildi.)
    pub message_present: bool,
}

/// Graph/EWS delta yanıtındaki değişmiş öğe: sunucu kimliği ve bayrakları.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteItemUpdate {
    /// Sunucu kimliği (Graph değişmez kimlik / EWS `ItemId`).
    pub remote_id: String,
    /// Sunucudaki bayraklar.
    pub flags: MessageFlags,
}

/// Opak senkronizasyon imlecinin türü (`sync_cursors.resource_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorKind {
    /// Hesabın klasör ağacı (Graph `mailFolders/delta`, EWS `SyncFolderHierarchy`).
    FolderTree,
    /// Tek klasörün içeriği (Graph `messages/delta`, EWS `SyncFolderItems`).
    Folder,
}

impl CursorKind {
    /// Veritabanındaki metin gösterimi.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FolderTree => "folder_tree",
            Self::Folder => "folder",
        }
    }
}
