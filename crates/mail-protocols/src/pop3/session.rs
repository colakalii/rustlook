//! Senkronizasyon motorunun gördüğü POP3 portu. Üretim uygulaması
//! [`super::client`], testler bellek içi sahte sunucu kullanır.

use rustlook_core::DomainResult;
use rustlook_core::model::BlobRef;
use rustlook_core::ports::MailSyncStore;
use std::sync::Arc;

/// Sunucu yetenekleri (RFC 2449 `CAPA`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pop3Capabilities {
    /// `UIDL`: kalıcı ileti kimlikleri. Yoksa tekrarsız indirme mümkün değildir.
    pub uidl: bool,
    /// `PIPELINING`: komutlar yanıt beklenmeden art arda gönderilebilir.
    pub pipelining: bool,
    /// `TOP`.
    pub top: bool,
    /// `USER`/`PASS`.
    pub user: bool,
    /// `STLS` (RFC 2595).
    pub stls: bool,
    /// `SASL` mekanizmaları (RFC 5034).
    pub sasl: Vec<String>,
}

/// Sunucudaki tek ileti: oturum içi numara, kalıcı UIDL ve boyut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pop3Listing {
    /// Oturum içi ileti numarası (1'den başlar).
    pub msgno: u32,
    /// Kalıcı kimlik.
    pub uidl: String,
    /// Bayt (sunucunun bildirdiği; CRLF'li ham boyut).
    pub size: u64,
}

/// İndirilen iletilerin her birinin sonucu (girdi sırasıyla). Bağlantı bir
/// iletinin aktarımı sırasında koparsa liste o iletinin (ölümcül) hatasıyla
/// biter; sonrakiler listede yer almaz ve oturum artık kullanılamaz.
pub type Retrieved = Vec<DomainResult<BlobRef>>;

/// POP3 oturumu (kimliği doğrulanmış, TRANSACTION durumunda).
#[async_trait::async_trait]
pub trait Pop3Session: Send {
    /// Oturum açıldıktan sonra bilinen yetenekler.
    fn capabilities(&self) -> &Pop3Capabilities;

    /// Tüm iletilerin numarası, UIDL'i ve boyutu (`UIDL` + `LIST`).
    async fn listing(&mut self) -> DomainResult<Vec<Pop3Listing>>;

    /// İletileri indirir ve her birini blob deposuna akış olarak yazar.
    /// Sunucu `PIPELINING` destekliyorsa komutlar tek seferde gönderilir.
    /// Dış hata bağlantı düzeyindedir; tek iletinin reddi listedeki öğede döner.
    async fn retrieve(&mut self, msgnos: &[u32], store: &Arc<dyn MailSyncStore>) -> DomainResult<Retrieved>;

    /// İletilerin yalnız başlıklarını okuyup `Date` değerlerini döndürür
    /// (`TOP n 0`; girdi sırasıyla, tarihi okunamayanlar `None`). Sunucu
    /// `TOP` desteklemiyorsa doğrulama hatası.
    async fn header_dates(&mut self, msgnos: &[u32]) -> DomainResult<Vec<Option<i64>>>;

    /// İletileri indirir ama saklamaz (`RETR` → atılır). Gmail bir iletiyi
    /// ancak `RETR` edilince "indirildi" sayar ve sonraki partiyi ancak o
    /// zaman listeler; tarih sınırından eski iletiler bu yolla geçilir.
    async fn discard(&mut self, msgnos: &[u32]) -> DomainResult<()>;

    /// İletileri silinecek olarak işaretler (`DELE`). Silme ancak `QUIT`
    /// başarıyla yanıtlandığında sunucuda kalıcı olur.
    async fn delete(&mut self, msgnos: &[u32]) -> DomainResult<()>;

    /// Oturumu kapatır ve işaretli silmeleri uygular (UPDATE durumu).
    async fn quit(&mut self) -> DomainResult<()>;
}

/// Oturum fabrikası: bağlanır ve oturum açar.
#[async_trait::async_trait]
pub trait Pop3Connect: Send + Sync + 'static {
    /// Yeni, kimliği doğrulanmış oturum.
    async fn connect(&self) -> DomainResult<Box<dyn Pop3Session>>;
}
