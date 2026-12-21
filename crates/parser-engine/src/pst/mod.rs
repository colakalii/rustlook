//! Outlook veri dosyaları (`.pst`, ANSI ve Unicode) okuma ve dönüştürme.
//!
//! - [`read_pst`]: dosyayı arka plan iş parçacığında okur, klasör ve öğeleri
//!   sınırlı bir kanaldan [`PstEvent`] olarak verir (`outlook-pst`).
//! - [`props`]: PST türlerinden bağımsız MAPI özellik torbası.
//! - [`convert`]: torbaları e-posta, kişi, randevu, görev ve nota çevirir.
//! - [`recurrence`]: randevu tekrar desenini (`AppointmentRecur`) RRULE'a çevirir.
//! - [`body`]: sıkıştırılmış RTF gövdeden HTML/metin çıkarma.
//!
//! OST: Outlook 2013+ OST dosyaları farklı sayfa boyutu kullanır; `outlook-pst`
//! açamazsa anlamlı bir hata döner.

pub mod body;
pub mod convert;
pub mod props;
mod reader;
pub mod recurrence;

pub use reader::read_pst;

use props::PropBag;

/// Okuma seçenekleri.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PstReadOptions {
    /// Kod sayfası bilinmeyen ANSI metinler için varsayılan (Türkçe: 1254).
    pub ansi_codepage: u16,
    /// Bundan büyük ekler aktarılmaz ([`PstAttachmentData::TooLarge`]).
    pub max_attachment_bytes: usize,
}

impl Default for PstReadOptions {
    fn default() -> Self {
        Self { ansi_codepage: 1254, max_attachment_bytes: 256 * 1024 * 1024 }
    }
}

/// Depo bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstStoreInfo {
    /// Görünen ad.
    pub display_name: String,
    /// Kalıcı kimlik (kayıt anahtarı, onaltılık): yeniden içe aktarımda eşleştirme için.
    pub fingerprint: String,
    /// Unicode (Outlook 2003+) mı, ANSI mi.
    pub unicode: bool,
}

/// Klasör bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstFolderInfo {
    /// Düğüm kimliği.
    pub key: u32,
    /// Üst klasör (kök altındaysa `None`).
    pub parent: Option<u32>,
    /// Ad.
    pub name: String,
    /// `PidTagContainerClass` (`IPF.Note`, `IPF.Appointment`, `IPF.Contact`, `IPF.Task`, `IPF.StickyNote`).
    pub container_class: Option<String>,
    /// Öğe sayısı (ilerleme için).
    pub item_count: u32,
}

/// Ek verisi.
#[derive(Debug, Clone, PartialEq)]
pub enum PstAttachmentData {
    /// Dosya içeriği.
    Bytes(Vec<u8>),
    /// Gömülü ileti (kendi ekleri olmadan).
    Embedded(Box<PstItem>),
    /// Sınırı aştığı için alınmadı (bayt).
    TooLarge(u64),
    /// Veri yok (bağlantı vb.).
    None,
}

/// Ek.
#[derive(Debug, Clone, PartialEq)]
pub struct PstAttachment {
    /// Ek özellikleri.
    pub props: PropBag,
    /// Veri.
    pub data: PstAttachmentData,
}

/// PST öğesi (ileti, kişi, randevu, görev, not …).
#[derive(Debug, Clone, PartialEq)]
pub struct PstItem {
    /// Bulunduğu klasör.
    pub folder: u32,
    /// Düğüm kimliği (dosya içinde kalıcı).
    pub key: u32,
    /// Özellikler.
    pub props: PropBag,
    /// Alıcı tablosu.
    pub recipients: Vec<PropBag>,
    /// Ekler.
    pub attachments: Vec<PstAttachment>,
}

/// Okuyucu olayı.
#[derive(Debug, Clone, PartialEq)]
pub enum PstEvent {
    /// İlk olay.
    Store(PstStoreInfo),
    /// Klasör (öğelerinden önce gelir; üst klasörler alt klasörlerden önce).
    Folder(PstFolderInfo),
    /// Öğe.
    Item(Box<PstItem>),
    /// Atlanan klasör/öğe.
    Warning(String),
}

/// Okuma özeti.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PstSummary {
    /// Unicode PST mi.
    pub unicode: bool,
    /// Klasör sayısı.
    pub folders: u64,
    /// Öğe sayısı.
    pub items: u64,
    /// Uyarı sayısı.
    pub warnings: u64,
}
