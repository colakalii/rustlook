//! UI ile çekirdek arasındaki tip-güvenli sözleşme.
//!
//! Her istek bir [`Command`] (JSON: `{"cmd": "...", "args": {...}}`), her
//! yanıt bir [`Reply`] (`{"kind": "...", "data": ...}`) veya [`BridgeError`]
//! (`{"code": "...", "message": "..."}`) olur. Çekirdekten UI'ya giden
//! bildirimler [`UiEvent`]'tir. Olaylar yük değil kimlik taşır: UI ilgili
//! sorguyu yeniden çalıştırır (bkz. [`super::state`]).
//!
//! Tauri kabuğu tek bir `invoke("bridge", command)` komutu ve tek bir
//! `"bridge-event"` olay kanalı kullanır; TypeScript tipleri bu dosyadan
//! birebir türetilir (`apps/desktop/src/bridge/contract.ts`).

use super::pagination::CursorPage;
use super::shortcuts::{ShortcutAction, ShortcutContext};
use rustlook_core::ids::{AccountId, AddressBookId, CalendarId, ContactGroupId, EventId, FolderId, MessageId};
use rustlook_core::model::{BackupRunStatus, FlagChange, MessageSummary, ShowAs};
use rustlook_core::{DomainError, SystemEvent};
use serde::{Deserialize, Serialize};
use storage_sync::db::account_reads::{AccountSummary, FolderView};

use crate::app::accounts::meetings::MeetingStatus;
use crate::app::accounts::{AccountDraft, AccountStatus, GoogleClient, MailServerSettings, SyncProgressView};
use crate::app::pst_jobs::ImportProgressView;
use crate::app::rules_admin::RuleDto;
use crate::app::send::ComposeDraft;
use rustlook_core::ids::{ReminderId, RuleId};

/// Varsayılan liste sayfası.
pub const DEFAULT_PAGE: u32 = 100;

const fn default_page() -> u32 {
    DEFAULT_PAGE
}

const fn default_suggestions() -> u32 {
    8
}

/// UI isteği.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", content = "args", rename_all = "snake_case")]
pub enum Command {
    /// Hesaplar.
    ListAccounts,
    /// Hesabın klasör ağacı.
    ListFolders {
        /// Hesap.
        account_id: AccountId,
    },
    /// Klasördeki e-postalar (yeniden eskiye, imleçli).
    ListMessages {
        /// Klasör.
        folder_id: FolderId,
        /// Önceki sayfanın `next` değeri.
        #[serde(default)]
        cursor: Option<String>,
        /// Sayfa boyutu (en fazla 500).
        #[serde(default = "default_page")]
        limit: u32,
    },
    /// Okuma bölmesi: özet + temizlenmiş gövde.
    OpenMessage {
        /// E-posta.
        message_id: MessageId,
        /// Harici görseller gösterilsin mi.
        #[serde(default)]
        allow_remote_images: bool,
    },
    /// Bayrak değiştir (okundu, bayraklı ...).
    SetFlags {
        /// E-postalar.
        message_ids: Vec<MessageId>,
        /// Değişiklik.
        change: FlagChange,
    },
    /// Bilgisayardaki Outlook otomatik tamamlama listelerini bul.
    ScanOutlookAutocomplete,
    /// Kullanıcının seçtiği otomatik tamamlama dosyasını denetle.
    InspectOutlookAutocomplete {
        /// Dosya.
        path: String,
    },
    /// Outlook otomatik tamamlama listesini hesabın kişilerine aktar.
    ImportOutlookAutocomplete {
        /// Dosya (tarama sonucundan).
        path: String,
        /// Hedef hesap.
        account_id: AccountId,
    },
    /// Yazılan metne uyan alıcı önerileri.
    SuggestRecipients {
        /// Gönderen hesap (`None`: tüm hesaplar).
        #[serde(default)]
        account_id: Option<AccountId>,
        /// Yazılan metin.
        query: String,
        /// En fazla.
        #[serde(default = "default_suggestions")]
        limit: u32,
    },
    /// Klasördeki tüm iletileri okundu işaretle.
    MarkFolderRead {
        /// Klasör.
        folder_id: FolderId,
    },
    /// Klasöre taşı.
    MoveMessages {
        /// E-postalar.
        message_ids: Vec<MessageId>,
        /// Hedef.
        folder_id: FolderId,
    },
    /// Arama (`from:deniz has:attachment` sözdizimi).
    Search {
        /// Sorgu.
        query: String,
        /// Hesaplar (boşsa tümü).
        #[serde(default)]
        account_ids: Vec<AccountId>,
        /// Yalnız bu klasörler (boşsa tümü).
        #[serde(default)]
        folder_ids: Vec<FolderId>,
        /// Atlanacak sonuç.
        #[serde(default)]
        offset: usize,
        /// Sonuç sayısı.
        #[serde(default = "default_page")]
        limit: u32,
    },
    /// Takvim ızgarası: aralıktaki oluşumlar.
    CalendarRange {
        /// Takvimler (boşsa tümü).
        #[serde(default)]
        calendar_ids: Vec<CalendarId>,
        /// Başlangıç (UTC ms).
        from: i64,
        /// Bitiş (UTC ms).
        to: i64,
    },
    /// Takvimler.
    ListCalendars,
    /// Davete yanıt ver ve düzenleyene gönder.
    RespondInvitation {
        /// Etkinlik.
        event_id: EventId,
        /// Yanıt.
        response: InvitationResponse,
        /// Not.
        #[serde(default)]
        comment: Option<String>,
    },
    /// Toplantı planlayıcı: katılımcıların dolu dönemleri.
    FindAvailability {
        /// Sorgulayan hesap.
        account_id: AccountId,
        /// Katılımcılar.
        attendees: Vec<String>,
        /// Başlangıç.
        from: i64,
        /// Bitiş.
        to: i64,
    },
    /// Adres defterindeki kişi grupları.
    ListContactGroups {
        /// Adres defteri.
        address_book_id: AddressBookId,
    },
    /// Grubu alıcılara aç.
    ExpandContactGroup {
        /// Grup.
        group_id: ContactGroupId,
    },
    /// Otomatik yedek ayarı.
    GetBackupSchedule,
    /// Otomatik yedek ayarını kaydet (parola verilirse kasaya yazılır).
    SaveBackupSchedule {
        /// Ayar.
        schedule: BackupScheduleDto,
        /// Yeni parola.
        #[serde(default)]
        passphrase: Option<String>,
    },
    /// Şimdi yedekle.
    RunBackupNow,
    /// Hesapların bağlantı durumu.
    AccountStatuses,
    /// Hesap ayarlarını kaydetmeden sına.
    TestAccount {
        /// Ayarlar.
        draft: AccountDraft,
        /// Parola.
        password: String,
    },
    /// Hesap ekle (önce sınanır).
    AddAccount {
        /// Ayarlar.
        draft: AccountDraft,
        /// Parola.
        password: String,
    },
    /// Google OAuth istemcisi (kayıtlı veya gömülü).
    GetGoogleClient,
    /// Google OAuth istemcisini kaydet.
    SaveGoogleClient {
        /// İstemci kimliği ve sırrı.
        client: GoogleClient,
    },
    /// Günlük istatistik: `[from, to)` aralığında gelen postalar.
    DailyStats {
        /// Gün başı (UTC ms, yerel gece yarısı).
        from: i64,
        /// Gün sonu (hariç).
        to: i64,
    },
    /// Toplantı sağlayıcılarının durumu (Google Meet, Teams).
    MeetingStatus,
    /// Teams için Microsoft uygulama (istemci) kimliğini kaydet; boşsa sil.
    SaveMicrosoftClient {
        /// Uygulama kimliği (GUID).
        client_id: String,
    },
    /// Meet/Teams/takvim bağlantısını tarayıcıda aç.
    OpenMeetingUrl {
        /// Adres (https, izinli ana makineler).
        url: String,
    },
    /// Sağlayıcının kayıtlı toplantı iznini kaldır.
    DisconnectMeeting {
        /// Sağlayıcı.
        provider: mail_protocols::meetings::MeetingProvider,
    },
    /// Çevrim içi toplantı oluştur (davetleri sağlayıcı gönderir) ve yerel
    /// takvime ekle.
    CreateMeeting {
        /// Sağlayıcı.
        provider: mail_protocols::meetings::MeetingProvider,
        /// Yerel takvim ve oturum ipucu için hesap.
        #[serde(default)]
        account_id: Option<AccountId>,
        /// Toplantı.
        request: mail_protocols::meetings::MeetingRequest,
    },
    /// Tarayıcıda Google ile oturum açarak Gmail hesabı ekle.
    AddGoogleAccount {
        /// Görünen ad.
        display_name: String,
        /// Gmail adresi (oturum ipucu).
        email: String,
    },
    /// Hesabın sunucu ayarları.
    AccountSettings {
        /// Hesap.
        account_id: AccountId,
    },
    /// Hesabı ve yerel verisini sil.
    RemoveAccount {
        /// Hesap.
        account_id: AccountId,
    },
    /// Gönder/Al (hesap verilmezse hepsi).
    SyncNow {
        /// Hesap.
        #[serde(default)]
        account_id: Option<AccountId>,
    },
    /// İleti gönder.
    SendMessage {
        /// Taslak.
        draft: ComposeDraft,
    },
    /// Kurallar.
    ListRules,
    /// Kural kaydet.
    SaveRule {
        /// Kural.
        rule: RuleDto,
    },
    /// Kural sil.
    DeleteRule {
        /// Kural.
        rule_id: RuleId,
    },
    /// PST içe aktarmayı başlat (hesap verilmezse "Yerel Klasörler").
    ImportPst {
        /// Dosya yolu.
        path: String,
        /// Hedef hesap.
        #[serde(default)]
        account_id: Option<AccountId>,
    },
    /// Eki diske kaydet.
    SaveAttachment {
        /// İleti.
        message_id: MessageId,
        /// Ek.
        attachment_id: rustlook_core::ids::AttachmentId,
        /// Hedef dosya.
        path: String,
    },
    /// PST içe aktarmayı iptal et.
    CancelImport {
        /// İş.
        job_id: u64,
    },
    /// Klavye kısayolunu eyleme çevir.
    ResolveShortcut {
        /// Odaktaki bölüm.
        context: ShortcutContext,
        /// Tuş (`Ctrl+Shift+R`, `Delete` ...).
        chord: String,
    },
    /// Yeni klasör.
    CreateFolder {
        /// Hesap.
        account_id: AccountId,
        /// Üst klasör (yoksa kökte).
        #[serde(default)]
        parent_id: Option<FolderId>,
        /// Ad.
        name: String,
    },
    /// Klasörü yeniden adlandır.
    RenameFolder {
        /// Klasör.
        folder_id: FolderId,
        /// Yeni ad.
        name: String,
    },
    /// Klasörü sil (alt klasörleriyle).
    DeleteFolder {
        /// Klasör.
        folder_id: FolderId,
    },
    /// E-postanın takip durumu.
    GetFollowUp {
        /// E-posta.
        message_id: MessageId,
    },
    /// Takip için bayrakla (son tarih + isteğe bağlı anımsatıcı); ileti bayraklanır.
    SetFollowUp {
        /// E-posta.
        message_id: MessageId,
        /// Son tarih (UTC ms; yoksa tarihsiz).
        #[serde(default)]
        due_at: Option<i64>,
        /// Anımsatıcı (UTC ms).
        #[serde(default)]
        reminder_at: Option<i64>,
    },
    /// Takibi tamamlandı işaretle (bayrak kalkar).
    CompleteFollowUp {
        /// E-postalar.
        message_ids: Vec<MessageId>,
    },
    /// Bayrağı ve takibi kaldır.
    ClearFollowUp {
        /// E-postalar.
        message_ids: Vec<MessageId>,
    },
    /// Takipteki (tamamlanmamış) e-postalar.
    ListFollowUps,
    /// Çalan anımsatıcının bilgisi.
    ReminderInfo {
        /// Hatırlatıcı.
        reminder_id: ReminderId,
    },
    /// Anımsatıcıyı ertele.
    SnoozeReminder {
        /// Hatırlatıcı.
        reminder_id: ReminderId,
        /// Dakika.
        minutes: i64,
    },
    /// Anımsatıcıyı kapat.
    DismissReminder {
        /// Hatırlatıcı.
        reminder_id: ReminderId,
    },
}

/// Davet yanıtı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvitationResponse {
    /// Kabul.
    Accept,
    /// Belirsiz.
    Tentative,
    /// Red (Outlook gibi takvimden kalkar).
    Decline,
}

/// Okuma bölmesi içeriği.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    /// Özet.
    pub summary: MessageSummary,
    /// Temizlenmiş HTML (yalıtılmış `iframe sandbox` içinde gösterilir).
    pub html: Option<String>,
    /// Düz metin gövde (HTML yoksa).
    pub text: Option<String>,
    /// Engellenen harici görsel sayısı ("Görselleri göster" çubuğu).
    pub blocked_remote_images: u32,
    /// Gövde kırpıldı mı (çok büyük ileti).
    pub truncated: bool,
    /// Ekler (satır içi görseller dahil; UI `inline` olanları listelemez).
    #[serde(default)]
    pub attachments: Vec<storage_sync::db::account_reads::AttachmentInfo>,
    /// Adres satırları.
    #[serde(default)]
    pub recipients: storage_sync::db::account_reads::MessageRecipients,
}

/// Takvim ızgarası öğesi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OccurrenceView {
    /// Takvim.
    pub calendar_id: CalendarId,
    /// Etkinlik (istisna ise istisnanın kendisi).
    pub event_id: EventId,
    /// Başlangıç (UTC ms).
    pub start: i64,
    /// Bitiş (UTC ms).
    pub end: i64,
    /// Başlık.
    pub summary: String,
    /// Yer.
    pub location: Option<String>,
    /// Tüm gün.
    pub all_day: bool,
    /// Görünüm.
    pub show_as: ShowAs,
}

/// Takvim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarView {
    /// Kimlik.
    pub id: CalendarId,
    /// Hesap.
    pub account_id: AccountId,
    /// Ad.
    pub name: String,
    /// Renk.
    pub color: Option<String>,
}

/// Katılımcı uygunluğu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailabilityView {
    /// Adres.
    pub address: String,
    /// Dolu dönemler: (başlangıç, bitiş, görünüm).
    pub busy: Vec<(i64, i64, ShowAs)>,
    /// Bilinmiyorsa nedeni.
    pub unknown: Option<String>,
}

/// Kişi grubu özeti.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactGroupView {
    /// Kimlik.
    pub id: ContactGroupId,
    /// Ad.
    pub name: String,
    /// Üye sayısı.
    pub member_count: u32,
}

/// Alıcı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientView {
    /// Görünen ad.
    pub name: Option<String>,
    /// Adres.
    pub address: String,
}

/// Otomatik yedek ayarı (parola hiçbir zaman UI'ya dönmez).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupScheduleDto {
    /// Açık mı.
    pub enabled: bool,
    /// Aralık (saat).
    pub interval_hours: u32,
    /// Klasör.
    pub target_dir: String,
    /// Saklanacak yedek.
    pub keep_count: u32,
    /// Son çalışma.
    #[serde(default)]
    pub last_run_at: Option<i64>,
    /// Son sonuç.
    #[serde(default)]
    pub last_status: Option<BackupRunStatus>,
    /// Son hata.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Son dosya.
    #[serde(default)]
    pub last_file: Option<String>,
    /// Sıradaki çalışma.
    #[serde(default)]
    pub next_run_at: Option<i64>,
}

/// Yanıt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Reply {
    /// Değer döndürmeyen başarılı işlem.
    Done,
    /// Etkilenen öğe sayısı.
    Count(u64),
    /// Hesaplar.
    Accounts(Vec<AccountSummary>),
    /// Klasörler.
    Folders(Vec<FolderView>),
    /// E-posta sayfası.
    Messages(CursorPage<MessageSummary>),
    /// Okuma bölmesi.
    Message(Box<MessageView>),
    /// Arama sonuçları.
    SearchResults {
        /// Bulunanlar.
        items: Vec<MessageSummary>,
        /// Devamı var mı.
        has_more: bool,
    },
    /// Takvimler.
    Calendars(Vec<CalendarView>),
    /// Oluşumlar.
    Occurrences(Vec<OccurrenceView>),
    /// Davet yanıtı kuyruğa kondu.
    InvitationSent {
        /// Giden kutusundaki ileti.
        message_id: MessageId,
        /// Etkinlik takvimden kaldırıldı mı.
        removed_from_calendar: bool,
    },
    /// Uygunluk.
    Availability(Vec<AvailabilityView>),
    /// Kişi grupları.
    ContactGroups(Vec<ContactGroupView>),
    /// Alıcılar.
    Recipients(Vec<RecipientView>),
    /// Bulunan Outlook otomatik tamamlama dosyaları.
    AutocompleteSources(Vec<crate::app::autocomplete::AutocompleteSource>),
    /// Yedek ayarı (`None`: hiç ayarlanmadı).
    BackupSchedule(Option<BackupScheduleDto>),
    /// Alınan yedek.
    BackupCreated {
        /// Dosya.
        path: String,
    },
    /// Kısayolun eylemi (`None`: tanımsız veya akor sürüyor).
    Shortcut(Option<ShortcutAction>),
    /// Hesap durumları.
    AccountStatuses(Vec<AccountStatus>),
    /// Eklenen hesap.
    AccountAdded {
        /// Kimlik.
        account_id: AccountId,
    },
    /// Hesap ayarları.
    AccountSettings(Option<MailServerSettings>),
    /// Günlük istatistik.
    DailyStats(crate::app::daily_stats::DailyStats),
    /// Toplantı sağlayıcılarının durumu.
    MeetingStatus(MeetingStatus),
    /// Oluşturulan toplantı.
    MeetingCreated {
        /// Katılma bağlantısı.
        join_url: String,
        /// Takvimdeki web adresi.
        web_link: Option<String>,
        /// Yerel takvimdeki kayıt (takvim yoksa yok).
        event_id: Option<rustlook_core::ids::EventId>,
    },
    /// Google OAuth istemcisi (sır gösterilmez).
    GoogleClient {
        /// İstemci kimliği.
        client_id: Option<String>,
        /// Kullanıcının kaydettiği mi (yoksa gömülü mü)?
        configured: bool,
    },
    /// Kuyruğa alınan ileti.
    MessageQueued {
        /// Giden kutusundaki kimlik.
        message_id: MessageId,
    },
    /// Kurallar.
    Rules(Vec<RuleDto>),
    /// Kaydedilen kural.
    RuleSaved {
        /// Kimlik.
        rule_id: RuleId,
    },
    /// Başlatılan içe aktarma.
    ImportStarted {
        /// İş.
        job_id: u64,
    },
    /// Oluşturulan klasör.
    FolderCreated {
        /// Klasör.
        folder_id: FolderId,
    },
    /// E-posta takibi (`None` = bayraksız).
    FollowUp(Option<FollowUpView>),
    /// Takipteki e-postalar (son tarihe göre).
    FollowUps(Vec<FollowUpItem>),
    /// Anımsatıcı bilgisi (silinmişse `None`).
    Reminder(Option<ReminderView>),
}

/// E-posta takip durumu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUpView {
    /// Son tarih (UTC ms).
    pub due_at: Option<i64>,
    /// Anımsatıcı (UTC ms).
    pub reminder_at: Option<i64>,
    /// Tamamlandı.
    pub completed: bool,
}

/// Takipteki e-posta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUpItem {
    /// E-posta özeti.
    pub message: MessageSummary,
    /// Son tarih (UTC ms).
    pub due_at: Option<i64>,
}

/// Çalan anımsatıcı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderView {
    /// Hatırlatıcı.
    pub reminder_id: ReminderId,
    /// Başlık.
    pub title: String,
    /// Son tarih / başlangıç (UTC ms).
    pub due_at: Option<i64>,
    /// İlgili e-posta.
    pub message_id: Option<MessageId>,
    /// Konum.
    pub location: Option<String>,
}

/// Hata sınıfı (UI mesajı ve davranışı için).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Geçersiz istek.
    Invalid,
    /// Bulunamadı.
    NotFound,
    /// Yeniden oturum açılmalı.
    AuthRequired,
    /// Geçici ağ/sunucu hatası.
    Network,
    /// Özellik bu yapılandırmada yok.
    Unavailable,
    /// İç hata.
    Internal,
}

/// UI'ya dönen hata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct BridgeError {
    /// Sınıf.
    pub code: ErrorCode,
    /// Türkçe açıklama.
    pub message: String,
}

impl BridgeError {
    /// Yeni hata.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl From<DomainError> for BridgeError {
    fn from(error: DomainError) -> Self {
        let code = match &error {
            DomainError::Validation(_) => ErrorCode::Invalid,
            DomainError::NotFound { .. } => ErrorCode::NotFound,
            DomainError::AuthRequired(_) => ErrorCode::AuthRequired,
            DomainError::Network(_) => ErrorCode::Network,
            _ => ErrorCode::Internal,
        };
        Self { code, message: error.to_string() }
    }
}

/// Çekirdekten UI'ya bildirim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum UiEvent {
    /// Veri değişti (kimlikler; UI ilgili sorguyu yeniler).
    Changed(SystemEvent),
    /// Olay kanalı taştı: UI tüm görünür sorguları yenilemeli.
    Resync,
    /// Hesap bağlantı durumu değişti.
    AccountStatus(AccountStatus),
    /// PST içe aktarma ilerlemesi.
    ImportProgress(ImportProgressView),
    /// Gönder/Al ilerlemesi.
    SyncProgress(SyncProgressView),
    /// Kural bildirimi.
    Notification {
        /// E-posta.
        message_id: MessageId,
        /// Başlık.
        title: String,
        /// Metin.
        body: String,
    },
}
