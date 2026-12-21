//! IMAP portu: senkronizasyon motorunun ihtiyaç duyduğu sunucu işlemleri.
//!
//! Üretimde [`super::client::AsyncImapSession`] (async-imap), testlerde bellek
//! içi sahte sunucu uygular. Motor protokol ayrıntısı (etiketler, literal'ler,
//! yanıt kodları) görmez.

use rustlook_core::DomainResult;
use rustlook_core::model::{FolderRole, MessageFlags};
use std::ops::RangeInclusive;
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Sunucu yetenekleri (yalnızca motorun kullandıkları).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImapCapabilities {
    /// RFC 7162 CONDSTORE.
    pub condstore: bool,
    /// RFC 7162 QRESYNC (etkinleştirildi).
    pub qresync: bool,
    /// RFC 2177 IDLE.
    pub idle: bool,
    /// RFC 6851 MOVE.
    pub move_command: bool,
    /// RFC 4315 UIDPLUS.
    pub uidplus: bool,
}

/// `LIST` ile gelen posta kutusu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMailbox {
    /// Kodlu ad (komutlarda kullanılır).
    pub name: String,
    /// Çözülmüş görünen ad (son bileşen).
    pub display_name: String,
    /// Hiyerarşi ayracı.
    pub delimiter: Option<String>,
    /// RFC 6154 özel kullanım rolü.
    pub role: FolderRole,
    /// `\Noselect` / `\NonExistent`: seçilemez.
    pub selectable: bool,
}

/// QRESYNC ile seçim için son bilinen durum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QresyncParams {
    /// Bilinen `UIDVALIDITY`.
    pub uid_validity: u32,
    /// Bilinen `HIGHESTMODSEQ`.
    pub modseq: u64,
}

/// `FETCH (UID FLAGS MODSEQ)` sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagFetch {
    /// UID.
    pub uid: u32,
    /// Bayraklar.
    pub flags: MessageFlags,
    /// `MODSEQ`.
    pub modseq: Option<u64>,
}

/// Seçilen posta kutusunun durumu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectedMailbox {
    /// `UIDVALIDITY`.
    pub uid_validity: Option<u32>,
    /// `UIDNEXT`.
    pub uid_next: Option<u32>,
    /// `HIGHESTMODSEQ` (`NOMODSEQ` ise `None`).
    pub highest_modseq: Option<u64>,
    /// İleti sayısı.
    pub exists: u32,
    /// QRESYNC: son durumdan beri silinen UID aralıkları (`VANISHED (EARLIER)`).
    /// Yerel UID'lerle [`super::uidset::intersect`] üzerinden kesiştirilir.
    pub vanished: Vec<RangeInclusive<u32>>,
    /// QRESYNC: son durumdan beri değişen iletiler.
    pub changed: Vec<FlagFetch>,
}

/// `CHANGEDSINCE` sonucu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeSet {
    /// Değişen bayraklar.
    pub changed: Vec<FlagFetch>,
    /// Silinen UID aralıkları (yalnızca QRESYNC `VANISHED` ile).
    pub vanished: Vec<RangeInclusive<u32>>,
}

/// İndirme öncesi ileti özeti.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageSummary {
    /// UID.
    pub uid: u32,
    /// `RFC822.SIZE`.
    pub size: u64,
    /// Bayraklar.
    pub flags: MessageFlags,
    /// `MODSEQ`.
    pub modseq: Option<u64>,
    /// `INTERNALDATE` (epoch ms).
    pub internal_date: Option<i64>,
}

/// Parçalı indirilen bölüm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// Tüm ileti (`BODY.PEEK[]`).
    Full,
    /// Yalnızca başlık bloğu (`BODY.PEEK[HEADER]`).
    Header,
}

/// IDLE'ın bitme nedeni.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleOutcome {
    /// Sunucu değişiklik bildirdi.
    Changed,
    /// Süre doldu (RFC 2177: 29 dakikada bir yenilenmeli).
    Timeout,
    /// Yerel olay (ör. yeni komut kuyruğa eklendi) IDLE'ı böldü.
    Woken,
}

/// Bayrak değişikliği komutu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    /// `+FLAGS`.
    Add,
    /// `-FLAGS`.
    Remove,
}

/// IMAP oturumu.
#[async_trait::async_trait]
pub trait ImapSession: Send {
    /// Oturum açıldıktan sonra bilinen yetenekler.
    fn capabilities(&self) -> ImapCapabilities;

    /// Tüm posta kutuları.
    async fn list_mailboxes(&mut self) -> DomainResult<Vec<RemoteMailbox>>;

    /// Posta kutusu oluşturur (`name` kodlu, tam yol).
    async fn create_mailbox(&mut self, name: &str) -> DomainResult<()>;

    /// Posta kutusunu yeniden adlandırır/taşır (kodlu tam yollar).
    async fn rename_mailbox(&mut self, from: &str, to: &str) -> DomainResult<()>;

    /// Posta kutusunu siler.
    async fn delete_mailbox(&mut self, name: &str) -> DomainResult<()>;

    /// Posta kutusunu seçer; `qresync` verilirse ve sunucu destekliyorsa
    /// değişiklikler seçimle birlikte döner.
    async fn select(&mut self, mailbox: &str, qresync: Option<QresyncParams>) -> DomainResult<SelectedMailbox>;

    /// Seçili kutudaki tüm UID'ler (artan).
    async fn uid_search_all(&mut self) -> DomainResult<Vec<u32>>;

    /// `since` UID'sinden büyük ya da eşit UID'ler (yeni iletiler).
    async fn uid_search_from(&mut self, since: u32) -> DomainResult<Vec<u32>>;

    /// `modseq`'ten beri değişenler (CONDSTORE; QRESYNC varsa silinenler de).
    async fn fetch_changes(&mut self, modseq: u64) -> DomainResult<ChangeSet>;

    /// Verilen UID'lerin bayrakları (CONDSTORE yoksa tam karşılaştırma için).
    async fn fetch_flags(&mut self, uids: &[u32]) -> DomainResult<Vec<FlagFetch>>;

    /// Verilen UID'lerin özetleri.
    async fn fetch_summaries(&mut self, uids: &[u32]) -> DomainResult<Vec<MessageSummary>>;

    /// Bölümün `offset`'ten başlayan en fazla `len` baytı. Boş dönerse bölüm bitmiştir.
    async fn fetch_chunk(&mut self, uid: u32, section: Section, offset: u64, len: u32) -> DomainResult<Vec<u8>>;

    /// Bayrak ekler veya kaldırır.
    async fn store_flags(&mut self, uids: &[u32], mode: StoreMode, flags: &[&str]) -> DomainResult<()>;

    /// İletiyi taşır; sunucu bildirirse hedefteki yeni UID'yi döndürür.
    async fn move_message(&mut self, uid: u32, target: &str) -> DomainResult<Option<u32>>;

    /// İletiyi posta kutusuna yükler (`APPEND`). `message` akışı tam olarak
    /// `size` bayt olmalıdır; literal belleğe alınmadan gönderilir. Sunucu
    /// `APPENDUID` (UIDPLUS) bildirirse yeni UID döner.
    async fn append(
        &mut self,
        mailbox: &str,
        flags: &[&str],
        size: u64,
        message: rustlook_core::ports::BoxedAsyncRead,
    ) -> DomainResult<Option<u32>>;

    /// Seçili kutuda IDLE. `timeout`, `wake` veya `cancel` ile biter.
    async fn idle(&mut self, timeout: Duration, wake: &Notify, cancel: &CancellationToken) -> DomainResult<IdleOutcome>;

    /// Oturumu kapatır.
    async fn logout(&mut self) -> DomainResult<()>;
}

/// Oturum fabrikası: bağlanır ve oturum açar.
#[async_trait::async_trait]
pub trait ImapConnect: Send + Sync + 'static {
    /// Yeni, kimliği doğrulanmış oturum.
    async fn connect(&self) -> DomainResult<Box<dyn ImapSession>>;
}

/// `MessageFlags` → IMAP bayrakları.
pub const SEEN: &str = "\\Seen";
/// `\Flagged`.
pub const FLAGGED: &str = "\\Flagged";
/// `\Answered`.
pub const ANSWERED: &str = "\\Answered";
/// `\Draft`.
pub const DRAFT: &str = "\\Draft";
/// `$Forwarded` (RFC 5788 anahtar kelimesi).
pub const FORWARDED: &str = "$Forwarded";

/// IMAP bayrak listesinden model bayrakları.
#[must_use]
pub fn flags_from_imap<'a>(flags: impl IntoIterator<Item = &'a str>) -> MessageFlags {
    let mut out = MessageFlags::default();
    for flag in flags {
        if flag.eq_ignore_ascii_case(SEEN) {
            out.read = true;
        } else if flag.eq_ignore_ascii_case(FLAGGED) {
            out.flagged = true;
        } else if flag.eq_ignore_ascii_case(ANSWERED) {
            out.answered = true;
        } else if flag.eq_ignore_ascii_case(DRAFT) {
            out.draft = true;
        } else if flag.eq_ignore_ascii_case(FORWARDED) {
            out.forwarded = true;
        }
    }
    out
}
