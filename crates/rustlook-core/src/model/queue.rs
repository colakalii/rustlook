//! Çevrimdışı komut kuyruğu (`sync_queue`) modeli.

use crate::ids::{AccountId, CommandId, FolderId};
use crate::model::{BlobHash, FlagChange, MessageFlags};

str_enum! {
    /// Sunucuya iletilecek işlemin türü.
    pub enum OpKind {
        /// Bayrak değişikliği.
        SetFlags => "set_flags",
        /// Taşıma.
        Move => "move",
        /// Kopyalama.
        Copy => "copy",
        /// Silme (çöp kutusuna).
        Delete => "delete",
        /// Kalıcı silme.
        Expunge => "expunge",
        /// Taslağı sunucuya kaydet.
        SaveDraft => "save_draft",
        /// Gönder.
        Send => "send",
        /// Klasöre ekle (IMAP APPEND).
        Append => "append",
        /// Klasör oluştur.
        CreateFolder => "create_folder",
        /// Klasörü yeniden adlandır.
        RenameFolder => "rename_folder",
        /// Klasörü sil.
        DeleteFolder => "delete_folder",
        /// Etkinlik ekle/güncelle.
        EventUpsert => "event_upsert",
        /// Etkinlik sil.
        EventDelete => "event_delete",
        /// Davete yanıt ver.
        EventRespond => "event_respond",
        /// Kişi ekle/güncelle.
        ContactUpsert => "contact_upsert",
        /// Kişi sil.
        ContactDelete => "contact_delete",
        /// Görev ekle/güncelle.
        TaskUpsert => "task_upsert",
        /// Görev sil.
        TaskDelete => "task_delete",
        /// Not ekle/güncelle.
        NoteUpsert => "note_upsert",
        /// Not sil.
        NoteDelete => "note_delete",
    }
}

str_enum! {
    /// Komutun hedef aldığı varlık türü.
    pub enum TargetKind {
        /// E-posta.
        Message => "message",
        /// Klasör.
        Folder => "folder",
        /// Etkinlik.
        Event => "event",
        /// Kişi.
        Contact => "contact",
        /// Görev.
        Task => "task",
        /// Not.
        Note => "note",
    }
}

str_enum! {
    /// Komutun yaşam döngüsü.
    pub enum CommandState {
        /// Çalıştırılmayı bekliyor.
        Pending => "pending",
        /// Bir işçi tarafından kiralandı.
        InFlight => "in_flight",
        /// Sunucu onayladı.
        Succeeded => "succeeded",
        /// Geçici hata; `next_attempt_at`'te yeniden denenecek.
        Failed => "failed",
        /// Kalıcı hata; yerel değişiklik geri alındı.
        Dead => "dead",
        /// Gereksiz hale geldi (birleştirildi veya hedef silindi).
        Cancelled => "cancelled",
        /// Sunucu durumu yerelle çelişti; sunucu kazandı.
        Conflict => "conflict",
    }
}

impl CommandState {
    /// Bu durumdan bir daha çıkılmaz mı?
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Dead | Self::Cancelled | Self::Conflict)
    }
}

/// Kuyruğa eklenecek genel komut.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCommand {
    /// Hesap.
    pub account_id: AccountId,
    /// İşlem.
    pub op_kind: OpKind,
    /// Hedef türü.
    pub target_kind: TargetKind,
    /// Hedef varlığın kimliği (16 bayt UUID).
    pub target_id: uuid::Uuid,
    /// İşleme özgü veri.
    pub payload: serde_json::Value,
    /// Kalıcı hatada yerel durumu geri almak için veri.
    pub rollback: Option<serde_json::Value>,
    /// Sunucuya da iletilen idempotentlik anahtarı. `None` ise komut kimliğinden türetilir.
    pub idempotency_key: Option<String>,
    /// Aynı anahtarlı bekleyen komutla birleştirilir.
    pub coalesce_key: Option<String>,
    /// Önce başarıyla bitmesi gereken komut.
    pub depends_on: Option<CommandId>,
    /// Hedefin kuyruğa alındığı andaki `revision`'ı.
    pub base_revision: Option<i64>,
}

/// İşçiye kiralanmış komut.
#[derive(Debug, Clone, PartialEq)]
pub struct LeasedCommand {
    /// Kimlik.
    pub id: CommandId,
    /// Hesap.
    pub account_id: AccountId,
    /// İşlem.
    pub op_kind: OpKind,
    /// Hedef türü.
    pub target_kind: TargetKind,
    /// Hedef kimliği.
    pub target_id: uuid::Uuid,
    /// İşleme özgü veri.
    pub payload: serde_json::Value,
    /// İdempotentlik anahtarı.
    pub idempotency_key: String,
    /// Bu deneme dahil kaçıncı deneme.
    pub attempt: u32,
    /// Kiranın bittiği an (epoch ms).
    pub lease_expires_at: i64,
}

/// İşçinin bir komutu çalıştırdıktan sonra bildirdiği sonuç.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandResult {
    /// Sunucu onayladı. Taşıma gibi işlemler hedefin yeni sunucu kimliğini döndürebilir.
    Succeeded {
        /// Yeni IMAP UID.
        new_remote_uid: Option<u32>,
        /// Yeni Graph/EWS kimliği.
        new_remote_id: Option<String>,
    },
    /// Yeniden denenebilir hata (ağ, SMTP 4xx, HTTP 429/503).
    TransientFailure {
        /// Hata açıklaması.
        error: String,
    },
    /// Kalıcı hata (SMTP 5xx, HTTP 4xx): yerel değişiklik geri alınır.
    PermanentFailure {
        /// Hata açıklaması.
        error: String,
    },
    /// Sunucu durumu çelişiyor: sunucu kazanır, yerel değişiklik geri alınır.
    Conflict {
        /// Hata açıklaması.
        error: String,
    },
}

/// `set_flags` yükü: sunucuya uygulanacak birleşik değişiklik.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SetFlagsPayload {
    /// Değişiklik.
    pub change: FlagChange,
}

/// `set_flags` geri alma verisi: kuyruğa ilk eklendiğindeki bayraklar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SetFlagsRollback {
    /// Önceki bayraklar.
    pub previous: MessageFlags,
}

/// `move` yükü.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MovePayload {
    /// Sunucudaki kaynak klasör.
    pub from_folder: FolderId,
    /// Kaynak klasördeki UID.
    pub from_remote_uid: Option<u32>,
    /// Hedef klasör.
    pub to_folder: FolderId,
}

/// `move` geri alma verisi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MoveRollback {
    /// Geri dönülecek klasör.
    pub folder_id: FolderId,
    /// Geri yüklenecek UID.
    pub remote_uid: Option<u32>,
}

/// `send` yükü: gönderilecek hazır MIME iletisi ve SMTP zarfı.
///
/// İleti blob deposunda durur; gönderici onu akış olarak okur, belleğe almaz.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SendPayload {
    /// Ham RFC 5322 iletisinin blob özeti (Bcc başlığı çıkarılmış olmalı).
    pub raw_blob: BlobHash,
    /// İleti boyutu (SMTP `SIZE` parametresi için).
    pub size_bytes: u64,
    /// Zarf göndericisi (`MAIL FROM`).
    pub envelope_from: String,
    /// Zarf alıcıları (`RCPT TO`, Bcc dahil).
    pub recipients: Vec<String>,
    /// Teslim durum bildirimi isteği (RFC 3461).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsn: Option<DsnRequest>,
    /// Gönderimden sonra iletinin taşınacağı yerel klasör (Gönderilmiş Öğeler).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_folder: Option<FolderId>,
    /// Gönderimden sonra kopyanın sunucudaki Gönderilmiş klasörüne de yüklenmesi
    /// (IMAP `APPEND`). Gönderileni kendisi kaydeden sunucularda (Gmail,
    /// Outlook.com, Graph, EWS) `false` olmalıdır; aksi hâlde iki kopya oluşur.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub append_to_server: bool,
    /// Gizli alıcılar. Ham iletide `Bcc:` başlığı yoktur; SMTP zarftan gönderir,
    /// MIME ile gönderen servisler (Graph, EWS) için başlık gönderimde eklenir
    /// ve sunucu tarafından alıcılara iletilmeden çıkarılır.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bcc: Vec<String>,
}

/// `append` yükü: yerel iletinin sunucudaki bir klasöre yüklenmesi (IMAP `APPEND`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppendPayload {
    /// Hedef yerel klasör (sunucu adı senkronizasyon sırasında çözülür).
    pub folder_id: FolderId,
    /// Ham ileti blob'u.
    pub raw_blob: BlobHash,
    /// İleti boyutu (IMAP literal uzunluğu; blob'un düz boyutuyla birebir aynı olmalı).
    pub size_bytes: u64,
    /// `\Seen` bayrağıyla yüklensin mi?
    pub seen: bool,
}

/// RFC 3461 teslim durum bildirimi isteği.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DsnRequest {
    /// Başarılı teslimde bildir.
    pub on_success: bool,
    /// Başarısız teslimde bildir.
    pub on_failure: bool,
    /// Gecikmede bildir.
    pub on_delay: bool,
    /// Bildirimde iletinin tamamı mı (`RET=FULL`), yalnızca başlıklar mı (`RET=HDRS`)?
    pub return_full: bool,
}
