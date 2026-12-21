//! Takvim, kişi, görev, not ve hatırlatıcı kayıtları (`storage-sync` ile `pim-core`
//! arasındaki sözleşme).

use crate::ids::{
    AccountId, AddressBookId, ContactGroupId, CalendarId, CategoryId, ContactId, EventId, MessageId, NoteId, ReminderId, TaskId,
    TaskListId,
};
use crate::model::BlobHash;

str_enum! {
    /// Free/Busy görünümü.
    pub enum ShowAs {
        /// Boş.
        Free => "free",
        /// Belirsiz.
        Tentative => "tentative",
        /// Meşgul.
        Busy => "busy",
        /// Ofis dışında.
        OutOfOffice => "oof",
        /// Başka yerde çalışıyor.
        WorkingElsewhere => "working_elsewhere",
    }
}

str_enum! {
    /// Etkinlik durumu (RFC 5545 `STATUS`).
    pub enum EventStatus {
        /// Belirsiz.
        Tentative => "tentative",
        /// Onaylandı.
        Confirmed => "confirmed",
        /// İptal edildi.
        Cancelled => "cancelled",
    }
}

str_enum! {
    /// Katılımcı yanıtı (iTIP `PARTSTAT`).
    pub enum AttendeeStatus {
        /// Yanıt bekleniyor.
        NeedsAction => "needs_action",
        /// Kabul.
        Accepted => "accepted",
        /// Red.
        Declined => "declined",
        /// Belirsiz.
        Tentative => "tentative",
        /// Devredildi.
        Delegated => "delegated",
    }
}

str_enum! {
    /// Görev durumu.
    pub enum TaskStatus {
        /// Başlanmadı.
        NotStarted => "not_started",
        /// Sürüyor.
        InProgress => "in_progress",
        /// Tamamlandı.
        Completed => "completed",
        /// Başkasını bekliyor.
        Waiting => "waiting",
        /// Ertelendi.
        Deferred => "deferred",
    }
}

str_enum! {
    /// Görev önceliği.
    pub enum TaskPriority {
        /// Düşük.
        Low => "low",
        /// Normal.
        Normal => "normal",
        /// Yüksek.
        High => "high",
    }
}

str_enum! {
    /// Kullanıcının bir davete verdiği yanıt (`calendar_events.my_response`).
    pub enum MyResponse {
        /// Davet değil (kendi etkinliği değil, yanıt gerekmiyor).
        None => "none",
        /// Yanıt bekleniyor.
        NeedsAction => "needs_action",
        /// Kabul.
        Accepted => "accepted",
        /// Red.
        Declined => "declined",
        /// Belirsiz.
        Tentative => "tentative",
        /// Düzenleyen benim.
        Organizer => "organizer",
    }
}

str_enum! {
    /// Katılımcı rolü (RFC 5545 `ROLE`).
    pub enum AttendeeRole {
        /// Toplantı başkanı.
        Chair => "chair",
        /// Zorunlu.
        Required => "req_participant",
        /// İsteğe bağlı.
        Optional => "opt_participant",
        /// Bilgi için (katılmayan).
        NonParticipant => "non_participant",
    }
}

str_enum! {
    /// Etkinlik görünürlüğü (RFC 5545 `CLASS`).
    pub enum EventVisibility {
        /// Herkese açık.
        Public => "public",
        /// Özel.
        Private => "private",
        /// Gizli.
        Confidential => "confidential",
    }
}

str_enum! {
    /// Not gövdesinin biçimi.
    pub enum NoteFormat {
        /// Düz metin.
        Plain => "plain",
        /// HTML (görüntülenirken temizlenir).
        Html => "html",
        /// Markdown.
        Markdown => "markdown",
    }
}

str_enum! {
    /// Hatırlatıcı durumu.
    pub enum ReminderState {
        /// Bekliyor.
        Active => "active",
        /// Tetiklendi, kullanıcı henüz kapatmadı.
        Fired => "fired",
        /// Kapatıldı.
        Dismissed => "dismissed",
    }
}


/// Takvim (oluşturma/güncelleme).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCalendar {
    /// Kimlik.
    pub id: CalendarId,
    /// Hesap.
    pub account_id: AccountId,
    /// Sunucudaki kimlik (`None` = yalnız yerel).
    pub remote_id: Option<String>,
    /// Ad.
    pub name: String,
    /// Renk (`#rrggbb`).
    pub color: Option<String>,
    /// Varsayılan IANA saat dilimi (yüzen zamanlar bu dilimde yorumlanır).
    pub timezone: String,
    /// Hesabın varsayılan takvimi mi.
    pub is_default: bool,
    /// Düzenlenebilir mi.
    pub can_edit: bool,
}

/// Etkinlik katılımcısı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventAttendee {
    /// E-posta adresi (`mailto:` olmadan).
    pub address: String,
    /// Görünen ad.
    pub display_name: Option<String>,
    /// Rol.
    pub role: AttendeeRole,
    /// Yanıt.
    pub status: AttendeeStatus,
    /// Yanıt istendi mi.
    pub rsvp: bool,
    /// Düzenleyen mi.
    pub is_organizer: bool,
}

/// Bir etkinliğin (tekil, seri ana kaydı veya seri istisnası) tam kaydı.
///
/// Zamanlar UTC milisaniyedir; `start_tz`/`end_tz` IANA saat dilimi adıdır ve
/// tekrar açılımının yaz saati geçişlerinde doğru yapılması için saklanır. Tüm
/// gün etkinliklerinde başlangıç ve bitiş UTC gece yarısıdır (tarih), dilim `UTC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    /// Kimlik.
    pub id: EventId,
    /// Takvim.
    pub calendar_id: CalendarId,
    /// İstisnaysa serinin ana kaydı.
    pub series_master_id: Option<EventId>,
    /// Sunucudaki kimlik.
    pub remote_id: Option<String>,
    /// iCalendar `UID`.
    pub ical_uid: String,
    /// İstisnaysa değiştirdiği oluşumun özgün başlangıcı (UTC ms, `RECURRENCE-ID`).
    pub recurrence_id: Option<i64>,
    /// Başlık.
    pub summary: String,
    /// Açıklama.
    pub description: Option<String>,
    /// Konum.
    pub location: Option<String>,
    /// Başlangıç (UTC ms).
    pub start_utc: i64,
    /// Bitiş (UTC ms).
    pub end_utc: i64,
    /// Başlangıç saat dilimi.
    pub start_tz: String,
    /// Bitiş saat dilimi.
    pub end_tz: String,
    /// Tüm gün mü.
    pub is_all_day: bool,
    /// `RRULE` (yalnız seri ana kaydında).
    pub rrule: Option<String>,
    /// Ek oluşumlar (`RDATE`, UTC ms).
    pub rdates: Vec<i64>,
    /// Hariç tutulan oluşumlar (`EXDATE`, UTC ms).
    pub exdates: Vec<i64>,
    /// Durum.
    pub status: EventStatus,
    /// Free/Busy görünümü.
    pub show_as: ShowAs,
    /// Görünürlük.
    pub visibility: EventVisibility,
    /// Düzenleyenin adresi.
    pub organizer: Option<String>,
    /// Benim yanıtım.
    pub my_response: MyResponse,
    /// iTIP `SEQUENCE`.
    pub sequence: u32,
    /// Çevrim içi toplantı bağlantısı.
    pub online_meeting_url: Option<String>,
    /// Davetin geldiği e-posta.
    pub source_message_id: Option<MessageId>,
    /// Özgün `.ics` blob'u.
    pub ics_blob: Option<BlobHash>,
    /// Sunucu sürüm etiketi.
    pub etag: Option<String>,
    /// Katılımcılar.
    pub attendees: Vec<EventAttendee>,
    /// Kategoriler.
    pub categories: Vec<CategoryId>,
}

/// Açılmış tek oluşum (`event_instances`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventInstance {
    /// Oluşumu temsil eden kayıt (ana kayıt veya istisna).
    pub event_id: EventId,
    /// Başlangıç (UTC ms).
    pub start_utc: i64,
    /// Bitiş (UTC ms).
    pub end_utc: i64,
    /// Free/Busy görünümü.
    pub show_as: ShowAs,
}

/// Adres defteri (oluşturma/güncelleme).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAddressBook {
    /// Kimlik.
    pub id: AddressBookId,
    /// Hesap.
    pub account_id: AccountId,
    /// Sunucudaki kimlik.
    pub remote_id: Option<String>,
    /// Ad.
    pub name: String,
    /// Varsayılan mı.
    pub is_default: bool,
}

/// Kişinin e-posta adresi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactEmail {
    /// Adres.
    pub address: String,
    /// Etiket (`work`, `home` ...).
    pub label: Option<String>,
    /// Birincil mi.
    pub is_primary: bool,
}

/// Kişinin telefonu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactPhone {
    /// Numara (olduğu gibi).
    pub number: String,
    /// Etiket (`cell`, `work` ...).
    pub label: Option<String>,
}

/// Kişi kaydı (RFC 6350 alt kümesi; özgün vCard `vcard_blob`'da saklanır).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContactRecord {
    /// Kimlik.
    pub id: ContactId,
    /// Adres defteri.
    pub address_book_id: AddressBookId,
    /// Sunucudaki kimlik.
    pub remote_id: Option<String>,
    /// vCard `UID`.
    pub vcard_uid: Option<String>,
    /// Görünen ad (`FN`).
    pub display_name: String,
    /// Ad.
    pub given_name: Option<String>,
    /// Soyad.
    pub family_name: Option<String>,
    /// Kurum.
    pub company: Option<String>,
    /// Unvan.
    pub job_title: Option<String>,
    /// Doğum günü (`YYYY-MM-DD` veya `--MM-DD`).
    pub birthday: Option<String>,
    /// Not.
    pub notes: Option<String>,
    /// E-postalar.
    pub emails: Vec<ContactEmail>,
    /// Telefonlar.
    pub phones: Vec<ContactPhone>,
    /// Fotoğraf blob'u.
    pub photo_blob: Option<BlobHash>,
    /// Özgün vCard blob'u.
    pub vcard_blob: Option<BlobHash>,
    /// Sunucu sürüm etiketi.
    pub etag: Option<String>,
}

/// Kişi grubu üyesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactGroupMember {
    /// Adres defterindeki kişi (tek seferlik üyede `None`).
    pub contact_id: Option<ContactId>,
    /// Görünen ad.
    pub display_name: Option<String>,
    /// E-posta adresi.
    pub address: String,
}

/// Kişi grubu (Outlook dağıtım listesi).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactGroup {
    /// Kimlik.
    pub id: ContactGroupId,
    /// Adres defteri.
    pub address_book_id: AddressBookId,
    /// Sunucudaki kimlik.
    pub remote_id: Option<String>,
    /// Ad.
    pub name: String,
    /// Not.
    pub notes: Option<String>,
    /// Üyeler (sıralı).
    pub members: Vec<ContactGroupMember>,
}

/// Görev listesi (oluşturma/güncelleme).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTaskList {
    /// Kimlik.
    pub id: TaskListId,
    /// Hesap.
    pub account_id: AccountId,
    /// Sunucudaki kimlik.
    pub remote_id: Option<String>,
    /// Ad.
    pub name: String,
    /// Varsayılan mı.
    pub is_default: bool,
}

/// Görev kaydı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRecord {
    /// Kimlik.
    pub id: TaskId,
    /// Liste.
    pub task_list_id: TaskListId,
    /// Üst görev (alt görevler için).
    pub parent_task_id: Option<TaskId>,
    /// Sunucudaki kimlik.
    pub remote_id: Option<String>,
    /// Başlık.
    pub title: String,
    /// Açıklama.
    pub body: Option<String>,
    /// Durum.
    pub status: TaskStatus,
    /// Öncelik.
    pub priority: TaskPriority,
    /// Başlangıç (UTC ms).
    pub start_at: Option<i64>,
    /// Son tarih (UTC ms).
    pub due_at: Option<i64>,
    /// Son tarihin saat dilimi.
    pub due_tz: Option<String>,
    /// Tamamlanma zamanı (yalnız `Completed` durumunda dolu).
    pub completed_at: Option<i64>,
    /// Tekrar kuralı (`RRULE`).
    pub rrule: Option<String>,
    /// Kaynak e-posta (e-postadan görev).
    pub source_message_id: Option<MessageId>,
    /// Liste içi sıra.
    pub sort_order: i64,
    /// Kategoriler.
    pub categories: Vec<CategoryId>,
}

/// Not kaydı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteRecord {
    /// Kimlik.
    pub id: NoteId,
    /// Hesap (`None` = yalnız yerel not).
    pub account_id: Option<AccountId>,
    /// Sunucudaki kimlik.
    pub remote_id: Option<String>,
    /// Başlık.
    pub title: String,
    /// Gövde biçimi.
    pub format: NoteFormat,
    /// Gövde.
    pub body: String,
    /// Renk.
    pub color: Option<String>,
    /// Sabitlenmiş mi.
    pub is_pinned: bool,
}

/// Hatırlatıcının bağlı olduğu öğe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ReminderTarget {
    /// Etkinlik (seri ise her oluşum için).
    Event(EventId),
    /// Görev.
    Task(TaskId),
}

/// Hatırlatıcının ne zaman çalacağı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderTrigger {
    /// Başlangıçtan (görevde son tarihten) bu kadar dakika önce.
    BeforeStart {
        /// Dakika (negatifse sonra).
        minutes: i64,
    },
    /// Mutlak zaman (UTC ms).
    At(i64),
}

/// Hatırlatıcı kaydı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReminderRecord {
    /// Kimlik.
    pub id: ReminderId,
    /// Bağlı öğe.
    pub target: ReminderTarget,
    /// Tetikleyici.
    pub trigger: ReminderTrigger,
    /// Sıradaki çalma zamanı (UTC ms; `None` = artık çalmayacak).
    pub next_fire_at: Option<i64>,
    /// Ertelendiyse bu zamana kadar.
    pub snoozed_until: Option<i64>,
    /// Durum.
    pub state: ReminderState,
}
