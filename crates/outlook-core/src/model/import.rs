//! Yerel veri göçü (PST/OST içe aktarma) kayıtları.
//!
//! Her kaynak dosya hesap başına tek bir çalıştırmaya (`import_runs`) karşılık
//! gelir; aktarılan her öğe `import_items`'a yazılır. Yarıda kalan aktarım
//! aynı dosyayla yeniden başlatıldığında kayıtlı öğeler atlanır.

use crate::ids::{AccountId, ImportRunId};

str_enum! {
    /// Kaynak biçim.
    pub enum ImportSourceKind {
        /// Outlook `.pst` / `.ost`.
        Pst => "pst",
        /// `.mbox`.
        Mbox => "mbox",
    }
}

str_enum! {
    /// Çalıştırma durumu.
    pub enum ImportRunState {
        /// Sürüyor (veya yarıda kesildi; yeniden başlatılabilir).
        Running => "running",
        /// Tamamlandı.
        Completed => "completed",
        /// Hatayla durdu.
        Failed => "failed",
        /// Kullanıcı iptal etti.
        Cancelled => "cancelled",
    }
}

str_enum! {
    /// Aktarılan öğenin hedef türü.
    pub enum ImportItemKind {
        /// E-posta.
        Message => "message",
        /// Takvim etkinliği.
        Event => "event",
        /// Kişi.
        Contact => "contact",
        /// Kişi grubu (dağıtım listesi).
        ContactGroup => "contact_group",
        /// Görev.
        Task => "task",
        /// Not.
        Note => "note",
        /// Desteklenmediği için atlandı (yeniden denenmez).
        Skipped => "skipped",
    }
}

/// İçe aktarma çalıştırması.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRun {
    /// Kimlik.
    pub id: ImportRunId,
    /// Hedef hesap.
    pub account_id: AccountId,
    /// Kaynak biçim.
    pub source_kind: ImportSourceKind,
    /// Kaynağın kalıcı kimliği (PST kayıt anahtarı).
    pub source_fingerprint: String,
    /// Kaynağın görünen adı.
    pub source_name: String,
    /// Durum.
    pub state: ImportRunState,
    /// Bilinen toplam öğe sayısı (ilerleme için).
    pub items_total: u64,
    /// Aktarılan öğe sayısı (önceki denemeler dahil).
    pub items_imported: u64,
    /// Atlanan öğe sayısı.
    pub items_skipped: u64,
    /// Uyarı sayısı.
    pub warnings: u64,
    /// Son hata.
    pub last_error: Option<String>,
}

/// Aktarılmış tek öğe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedItem {
    /// Kaynaktaki kalıcı anahtar (PST düğüm kimliği vb.).
    pub key: String,
    /// Hedef türü.
    pub kind: ImportItemKind,
    /// Hedef kayıt (atlananlarda `None`).
    pub target_id: Option<uuid::Uuid>,
}
