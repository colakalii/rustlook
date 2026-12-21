//! E-posta modeli.

use crate::ids::{AccountId, FolderId, MessageId, ThreadId};
use crate::model::blob::BlobHash;

str_enum! {
    /// Önem derecesi.
    pub enum Importance {
        /// Düşük.
        Low => "low",
        /// Normal.
        Normal => "normal",
        /// Yüksek.
        High => "high",
    }
}

// `str_enum!` makrosu `#[default]` taşımadığı için elle yazıldı.
#[allow(clippy::derivable_impls)]
impl Default for Importance {
    fn default() -> Self {
        Self::Normal
    }
}

str_enum! {
    /// Adresin e-postadaki rolü.
    pub enum RecipientKind {
        /// `From`.
        From => "from",
        /// `Sender`.
        Sender => "sender",
        /// `Reply-To`.
        ReplyTo => "reply_to",
        /// `To`.
        To => "to",
        /// `Cc`.
        Cc => "cc",
        /// `Bcc`.
        Bcc => "bcc",
    }
}

str_enum! {
    /// Gövdenin yerelde ne kadarının bulunduğu (tembel indirme).
    pub enum BodyState {
        /// Yalnızca başlıklar.
        Headers => "headers",
        /// Gövdenin bir kısmı (önizleme).
        Partial => "partial",
        /// Tam ham MIME.
        Full => "full",
    }
}

/// Görünen ad + adres.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct EmailAddress {
    /// Görünen ad.
    pub name: Option<String>,
    /// Adres.
    pub address: String,
}

impl EmailAddress {
    /// Yeni adres.
    #[must_use]
    pub fn new(name: Option<&str>, address: &str) -> Self {
        Self {
            name: name.map(str::to_owned),
            address: address.to_owned(),
        }
    }

    /// Eşleme ve arama için normalize edilmiş adres (kırpılmış, küçük harf).
    #[must_use]
    pub fn normalized(&self) -> String {
        self.address.trim().to_lowercase()
    }
}

/// IMAP sistem bayrakları.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MessageFlags {
    /// `\Seen`.
    pub read: bool,
    /// `\Flagged`.
    pub flagged: bool,
    /// `\Answered`.
    pub answered: bool,
    /// `$Forwarded`.
    pub forwarded: bool,
    /// `\Draft`.
    pub draft: bool,
}

impl MessageFlags {
    /// Değişikliği uygular.
    #[must_use]
    pub fn apply(self, change: &FlagChange) -> Self {
        Self {
            read: change.read.unwrap_or(self.read),
            flagged: change.flagged.unwrap_or(self.flagged),
            answered: change.answered.unwrap_or(self.answered),
            forwarded: change.forwarded.unwrap_or(self.forwarded),
            draft: self.draft,
        }
    }
}

/// Kısmi bayrak değişikliği: `None` = dokunma.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FlagChange {
    /// Okundu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<bool>,
    /// Bayraklı.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flagged: Option<bool>,
    /// Yanıtlandı.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<bool>,
    /// İletildi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forwarded: Option<bool>,
}

impl FlagChange {
    /// Daha yeni değişikliği bunun üzerine bindirir (kuyruk birleştirme).
    #[must_use]
    pub fn overlay(self, newer: &Self) -> Self {
        Self {
            read: newer.read.or(self.read),
            flagged: newer.flagged.or(self.flagged),
            answered: newer.answered.or(self.answered),
            forwarded: newer.forwarded.or(self.forwarded),
        }
    }

    /// Hiçbir alan değişmiyor mu?
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.read.is_none()
            && self.flagged.is_none()
            && self.answered.is_none()
            && self.forwarded.is_none()
    }
}

/// Sunucudan alınan (veya yerelde oluşturulan) bir ekin üstverisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAttachment {
    /// MIME parça yolu (ör. `"2.1"`).
    pub mime_part_path: String,
    /// Dosya adı.
    pub filename: Option<String>,
    /// MIME tipi.
    pub content_type: String,
    /// `Content-ID` (gömülü görseller için).
    pub content_id: Option<String>,
    /// `inline` mı.
    pub inline: bool,
    /// Bildirilen boyut.
    pub size_bytes: u64,
    /// İndirildiyse blob.
    pub blob: Option<BlobHash>,
}

/// Senkronizasyonla gelen veya yerelde oluşturulan e-posta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    /// Yeni ise kullanılacak kimlik (sunucu kimliğiyle eşleşen kayıt varsa yok sayılır).
    pub id: MessageId,
    /// IMAP UID.
    pub remote_uid: Option<u32>,
    /// Graph/EWS kimliği.
    pub remote_id: Option<String>,
    /// IMAP MODSEQ.
    pub modseq: Option<u64>,
    /// Sunucunun konuşma kimliği (Graph `conversationId`).
    pub remote_conversation_id: Option<String>,
    /// `Message-ID` başlığı.
    pub message_id_header: Option<String>,
    /// `In-Reply-To`.
    pub in_reply_to: Option<String>,
    /// `References` (eskiden yeniye).
    pub references: Vec<String>,
    /// `List-Unsubscribe` (bülten/liste postası).
    pub list_unsubscribe: Option<String>,
    /// Konu.
    pub subject: String,
    /// Liste önizlemesi.
    pub snippet: String,
    /// Gönderen.
    pub from: Option<EmailAddress>,
    /// Diğer adresler.
    pub recipients: Vec<(RecipientKind, EmailAddress)>,
    /// `Date` başlığı (epoch ms).
    pub sent_at: Option<i64>,
    /// Alınma zamanı (epoch ms).
    pub received_at: i64,
    /// Boyut (bayt).
    pub size_bytes: u64,
    /// Bayraklar.
    pub flags: MessageFlags,
    /// Önem.
    pub importance: Importance,
    /// Gövdenin ne kadarı yerelde.
    pub body_state: BodyState,
    /// Ham MIME blob'u.
    pub raw_blob: Option<BlobHash>,
    /// Düz metin gövde blob'u.
    pub body_text_blob: Option<BlobHash>,
    /// Temizlenmiş HTML gövde blob'u.
    pub body_html_blob: Option<BlobHash>,
    /// Ekler.
    pub attachments: Vec<NewAttachment>,
}

/// Liste görünümü için e-posta özeti.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MessageSummary {
    /// Kimlik.
    pub id: MessageId,
    /// Hesap.
    pub account_id: AccountId,
    /// Klasör.
    pub folder_id: FolderId,
    /// Konuşma.
    pub thread_id: ThreadId,
    /// Konu.
    pub subject: String,
    /// Önizleme.
    pub snippet: String,
    /// Gönderen.
    pub from: Option<EmailAddress>,
    /// Alınma zamanı (epoch ms).
    pub received_at: i64,
    /// Bayraklar.
    pub flags: MessageFlags,
    /// Eki var mı.
    pub has_attachments: bool,
    /// Önem.
    pub importance: Importance,
    /// Yerel değişiklik sunucuya iletilmeyi bekliyor mu.
    pub has_pending_changes: bool,
}

/// Konuşma birleştirme için konuyu normalize eder: `Re:`, `Fwd:`, `FW:`, `AW:`,
/// `YNT:`, `İLT:` gibi önekleri (tekrarlı da olsa) atar, boşlukları sadeleştirir,
/// küçük harfe çevirir.
#[must_use]
pub fn normalize_subject(subject: &str) -> String {
    let mut rest = subject.trim();
    while let Some(tail) = strip_reply_prefix(rest) {
        rest = tail.trim_start();
    }
    rest.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Baştaki tek bir yanıt/iletme önekini (`Re:`, `Re[2]:`, `YNT:` ...) atar.
fn strip_reply_prefix(value: &str) -> Option<&str> {
    const PREFIXES: [&str; 9] = ["re", "fw", "fwd", "aw", "wg", "sv", "ynt", "ilt", "i\u{307}lt"];
    let word_end = value.find(|c: char| !(c.is_alphabetic() || c == '\u{307}'))?;
    let (word, after) = value.split_at(word_end);
    if !PREFIXES.contains(&word.to_lowercase().as_str()) {
        return None;
    }
    after
        .trim_start_matches(|c: char| c == '[' || c == ']' || c.is_ascii_digit())
        .strip_prefix(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_normalization_strips_reply_prefixes() {
        assert_eq!(normalize_subject("Re: RE: Fwd:  Toplantı   notları"), "toplantı notları");
        assert_eq!(normalize_subject("YNT: Bütçe"), "bütçe");
        assert_eq!(normalize_subject("İLT: Rapor"), "rapor");
        assert_eq!(normalize_subject("Re[2]: Plan"), "plan");
        assert_eq!(normalize_subject("Reunion"), "reunion");
        assert_eq!(normalize_subject(""), "");
    }

    #[test]
    fn flag_change_overlay_prefers_newer() {
        let older = FlagChange { read: Some(true), flagged: Some(true), ..FlagChange::default() };
        let newer = FlagChange { read: Some(false), ..FlagChange::default() };
        let merged = older.overlay(&newer);
        assert_eq!(merged.read, Some(false));
        assert_eq!(merged.flagged, Some(true));
        let flags = MessageFlags::default().apply(&merged);
        assert!(!flags.read && flags.flagged);
    }

    #[test]
    fn address_normalization() {
        assert_eq!(EmailAddress::new(None, "  Deniz@Example.COM ").normalized(), "deniz@example.com");
    }
}
