//! İndekslenecek belge.

use crate::schema::SearchSchema;
use rustlook_core::ids::MessageId;
use tantivy::{DateTime, TantivyDocument};

/// Belge türü (`search_documents.doc_kind`). Ekler kendi e-postalarının
/// belgesine gömülür; diğer türler hesabın indeksinde ayrı belgelerdir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocKind {
    /// E-posta.
    Message,
    /// Ek (indekste ayrı belge değildir; ait olduğu e-posta yeniden indekslenir).
    Attachment,
    /// Takvim etkinliği.
    Event,
    /// Kişi.
    Contact,
    /// Görev.
    Task,
    /// Not.
    Note,
}

impl DocKind {
    /// Veritabanı gösterimi.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Attachment => "attachment",
            Self::Event => "event",
            Self::Contact => "contact",
            Self::Task => "task",
            Self::Note => "note",
        }
    }

    /// Veritabanı gösteriminden.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "message" => Self::Message,
            "attachment" => Self::Attachment,
            "event" => Self::Event,
            "contact" => Self::Contact,
            "task" => Self::Task,
            "note" => Self::Note,
            _ => return None,
        })
    }

    /// İndeksteki `kind` alanı değeri.
    #[must_use]
    pub const fn code(self) -> u64 {
        match self {
            Self::Message => 1,
            Self::Attachment => 2,
            Self::Event => 3,
            Self::Contact => 4,
            Self::Task => 5,
            Self::Note => 6,
        }
    }

    /// `kind` alanı değerinden.
    #[must_use]
    pub const fn from_code(code: u64) -> Option<Self> {
        Some(match code {
            1 => Self::Message,
            2 => Self::Attachment,
            3 => Self::Event,
            4 => Self::Contact,
            5 => Self::Task,
            6 => Self::Note,
            _ => return None,
        })
    }

    /// Takvim/kişi/görev/not mu (e-posta dışı öğe).
    #[must_use]
    pub const fn is_item(self) -> bool {
        matches!(self, Self::Event | Self::Contact | Self::Task | Self::Note)
    }
}

/// İndekslenecek takvim/kişi/görev/not belgesi. Alanlar e-posta şemasına
/// eşlenir: başlık → `subject`, metin → `body`, düzenleyen/sahip → `from`,
/// katılımcılar/adresler → `to`, tarih → `date`. Böylece `kimden:`, `konu:`,
/// tarih aralıkları gibi sorgu alanları öğelerde de çalışır.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemDocument {
    /// Tür (yalnız öğe türleri).
    pub kind: DocKind,
    /// Başlık (etkinlik özeti, kişi adı, görev başlığı, not başlığı).
    pub title: String,
    /// Metin (açıklama, konum, kurum, telefonlar, not gövdesi...).
    pub body: String,
    /// Düzenleyen veya birincil adres.
    pub from: String,
    /// Katılımcılar veya diğer adresler.
    pub people: Vec<String>,
    /// Başlangıç, son tarih veya güncelleme zamanı (UTC ms).
    pub date_ms: Option<i64>,
}

impl ItemDocument {
    /// tantivy belgesine çevirir (anahtar = öğe kimliği).
    #[must_use]
    pub fn to_tantivy(&self, id: uuid::Uuid, schema: &SearchSchema, limits: &DocumentLimits) -> TantivyDocument {
        let mut doc = TantivyDocument::default();
        doc.add_bytes(schema.key, id.as_bytes().as_slice());
        doc.add_u64(schema.kind, self.kind.code());
        doc.add_u64(schema.schema_version, u64::from(crate::schema::SCHEMA_VERSION));
        doc.add_text(schema.subject, &self.title);
        doc.add_text(schema.body, bounded_text(self.body.as_bytes(), limits.max_body_bytes));
        doc.add_text(schema.from, &self.from);
        for person in &self.people {
            doc.add_text(schema.to, person);
        }
        if let Some(ms) = self.date_ms {
            doc.add_date(schema.date, DateTime::from_timestamp_millis(ms));
        }
        doc.add_bool(schema.has_attachment, false);
        doc
    }
}

/// İndeks belge sınırları: dev gövdeler belleği şişirmez, ilk kısmı indekslenir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentLimits {
    /// Gövdeden okunacak en fazla bayt.
    pub max_body_bytes: usize,
    /// Ek başına çıkarılmış metinden okunacak en fazla bayt.
    pub max_attachment_text_bytes: usize,
    /// Bir belgedeki toplam ek metni üst sınırı.
    pub max_total_attachment_bytes: usize,
}

impl Default for DocumentLimits {
    fn default() -> Self {
        Self {
            max_body_bytes: 1024 * 1024,
            max_attachment_text_bytes: 1024 * 1024,
            max_total_attachment_bytes: 4 * 1024 * 1024,
        }
    }
}

/// İndekslenecek e-posta.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageDocument {
    /// Konu.
    pub subject: String,
    /// Düz metin gövde (sınırlandırılmış).
    pub body: String,
    /// Gönderen: `"Ad <adres>"` biçiminde tek metin.
    pub from: String,
    /// `To` adresleri ve adları.
    pub to: Vec<String>,
    /// `Cc` ve `Bcc`.
    pub cc: Vec<String>,
    /// Ek dosya adları.
    pub attachment_names: Vec<String>,
    /// Eklerden çıkarılmış metinler.
    pub attachment_texts: Vec<String>,
    /// Tarih (epoch ms).
    pub date_ms: i64,
    /// Boyut.
    pub size_bytes: u64,
    /// Ek var mı.
    pub has_attachments: bool,
}

impl MessageDocument {
    /// tantivy belgesine çevirir.
    #[must_use]
    pub fn to_tantivy(&self, id: MessageId, schema: &SearchSchema) -> TantivyDocument {
        let mut doc = TantivyDocument::default();
        doc.add_bytes(schema.key, &id.to_bytes());
        doc.add_u64(schema.kind, DocKind::Message.code());
        doc.add_u64(schema.schema_version, u64::from(crate::schema::SCHEMA_VERSION));
        doc.add_text(schema.subject, &self.subject);
        doc.add_text(schema.body, &self.body);
        doc.add_text(schema.from, &self.from);
        for value in &self.to {
            doc.add_text(schema.to, value);
        }
        for value in &self.cc {
            doc.add_text(schema.cc, value);
        }
        for value in &self.attachment_names {
            doc.add_text(schema.attachment_name, value);
        }
        for value in &self.attachment_texts {
            doc.add_text(schema.attachment_text, value);
        }
        doc.add_date(schema.date, DateTime::from_timestamp_millis(self.date_ms));
        doc.add_u64(schema.size, self.size_bytes);
        doc.add_bool(schema.has_attachment, self.has_attachments);
        doc
    }
}

/// Bayt dizisini UTF-8'e çevirir; en fazla `max` bayt alır ve karakter
/// sınırında keser (geçersiz diziler `U+FFFD` olur).
#[must_use]
pub fn bounded_text(bytes: &[u8], max: usize) -> String {
    let slice = bytes.get(..max.min(bytes.len())).unwrap_or(bytes);
    let mut text = String::from_utf8_lossy(slice).into_owned();
    // Kesilen son çok baytlı karakter U+FFFD'ye dönmüştür; atılır.
    if slice.len() < bytes.len() && text.ends_with('\u{FFFD}') {
        text.pop();
    }
    text
}
