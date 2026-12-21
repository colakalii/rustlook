//! `storage-sync` okuma havuzu üzerinden PIM sorguları.
//!
//! Yazmalar her zaman tek yazıcı aktöre (`Storage::writer`) gider; burada
//! yalnız okuma yapılır.

use rustlook_core::ids::{
    AccountId, AddressBookId, CalendarId, CategoryId, ContactId, EventId, MessageId, ReminderId, TaskId, TaskListId,
};
use rustlook_core::model::{
    AttendeeRole, AttendeeStatus, BlobHash, ContactEmail, ContactPhone, ContactRecord, EventAttendee, EventRecord,
    ReminderRecord, ReminderState, ReminderTarget, ReminderTrigger, ShowAs, TaskRecord,
};
use rustlook_core::{DomainError, DomainResult};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;
use std::str::FromStr;
use storage_sync::Storage;

pub(crate) fn db(context: &'static str) -> impl Fn(sqlx::Error) -> DomainError {
    move |e| DomainError::Storage { context, message: e.to_string(), transient: false }
}

pub(crate) fn col<'r, T>(row: &'r SqliteRow, name: &'static str) -> DomainResult<T>
where
    T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    row.try_get(name).map_err(db(name))
}

fn enum_col<T: FromStr<Err = DomainError>>(row: &SqliteRow, name: &'static str) -> DomainResult<T> {
    col::<String>(row, name)?.parse()
}

fn hash_col(row: &SqliteRow, name: &'static str) -> DomainResult<Option<BlobHash>> {
    col::<Option<Vec<u8>>>(row, name)?.map(|b| BlobHash::from_slice(&b)).transpose()
}

const EVENT_COLUMNS: &str = "id, calendar_id, series_master_id, remote_id, ical_uid, recurrence_id, summary, description, \
    location, start_utc, end_utc, start_tz, end_tz, is_all_day, rrule, status, show_as, visibility, organizer_address, \
    my_response, itip_sequence, online_meeting_url, source_message_id, ics_blob_hash, etag";

async fn event_from_row(storage: &Storage, row: &SqliteRow) -> DomainResult<EventRecord> {
    let id: uuid::Uuid = col(row, "id")?;
    let pool = storage.read().pool();
    let attendees = sqlx::query(
        "SELECT address, display_name, role, partstat, rsvp, is_organizer FROM event_attendees \
          WHERE event_id = ? ORDER BY is_organizer DESC, address_normalized",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .map_err(db("katılımcılar"))?
    .iter()
    .map(|r| {
        Ok(EventAttendee {
            address: col(r, "address")?,
            display_name: col(r, "display_name")?,
            role: enum_col::<AttendeeRole>(r, "role")?,
            status: enum_col::<AttendeeStatus>(r, "partstat")?,
            rsvp: col::<i64>(r, "rsvp")? != 0,
            is_organizer: col::<i64>(r, "is_organizer")? != 0,
        })
    })
    .collect::<DomainResult<Vec<_>>>()?;
    let dates = sqlx::query("SELECT kind, value_utc FROM event_recurrence_dates WHERE event_id = ? ORDER BY value_utc")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db("tekrar tarihleri"))?;
    let mut rdates = Vec::new();
    let mut exdates = Vec::new();
    for d in &dates {
        let value: i64 = col(d, "value_utc")?;
        if col::<String>(d, "kind")? == "rdate" {
            rdates.push(value);
        } else {
            exdates.push(value);
        }
    }
    let categories: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT category_id FROM event_categories WHERE event_id = ?")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db("etkinlik kategorileri"))?;
    Ok(EventRecord {
        id: EventId::from_uuid(id),
        calendar_id: CalendarId::from_uuid(col(row, "calendar_id")?),
        series_master_id: col::<Option<uuid::Uuid>>(row, "series_master_id")?.map(EventId::from_uuid),
        remote_id: col(row, "remote_id")?,
        ical_uid: col(row, "ical_uid")?,
        recurrence_id: col(row, "recurrence_id")?,
        summary: col(row, "summary")?,
        description: col(row, "description")?,
        location: col(row, "location")?,
        start_utc: col(row, "start_utc")?,
        end_utc: col(row, "end_utc")?,
        start_tz: col(row, "start_tz")?,
        end_tz: col(row, "end_tz")?,
        is_all_day: col::<i64>(row, "is_all_day")? != 0,
        rrule: col(row, "rrule")?,
        rdates,
        exdates,
        status: enum_col(row, "status")?,
        show_as: enum_col(row, "show_as")?,
        visibility: enum_col(row, "visibility")?,
        organizer: col(row, "organizer_address")?,
        my_response: enum_col(row, "my_response")?,
        sequence: u32::try_from(col::<i64>(row, "itip_sequence")?).unwrap_or(0),
        online_meeting_url: col(row, "online_meeting_url")?,
        source_message_id: col::<Option<uuid::Uuid>>(row, "source_message_id")?.map(MessageId::from_uuid),
        ics_blob: hash_col(row, "ics_blob_hash")?,
        etag: col(row, "etag")?,
        attendees,
        categories: categories.into_iter().map(CategoryId::from_uuid).collect(),
    })
}

/// Etkinliği tüm ayrıntılarıyla yükler.
///
/// # Errors
/// Depolama hatası.
pub async fn load_event(storage: &Storage, id: EventId) -> DomainResult<Option<EventRecord>> {
    let sql = format!("SELECT {EVENT_COLUMNS} FROM calendar_events WHERE id = ?");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id.as_uuid())
        .fetch_optional(storage.read().pool())
        .await
        .map_err(db("etkinlik"))?;
    match row {
        Some(row) => Ok(Some(event_from_row(storage, &row).await?)),
        None => Ok(None),
    }
}

/// Serinin istisnaları.
///
/// # Errors
/// Depolama hatası.
pub async fn exceptions_of(storage: &Storage, master: EventId) -> DomainResult<Vec<EventRecord>> {
    let sql = format!("SELECT {EVENT_COLUMNS} FROM calendar_events WHERE series_master_id = ? ORDER BY recurrence_id");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(master.as_uuid())
        .fetch_all(storage.read().pool())
        .await
        .map_err(db("istisnalar"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(event_from_row(storage, row).await?);
    }
    Ok(out)
}

/// Takvimde UID (ve istisna için `RECURRENCE-ID`) ile etkinlik.
///
/// # Errors
/// Depolama hatası.
pub async fn find_event(
    storage: &Storage,
    calendar: CalendarId,
    uid: &str,
    recurrence_id: Option<i64>,
) -> DomainResult<Option<EventId>> {
    let id: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM calendar_events WHERE calendar_id = ? AND ical_uid = ? AND recurrence_id IS ? LIMIT 1",
    )
    .bind(calendar.as_uuid())
    .bind(uid)
    .bind(recurrence_id)
    .fetch_optional(storage.read().pool())
    .await
    .map_err(db("UID ile etkinlik"))?;
    Ok(id.map(EventId::from_uuid))
}

/// Hesabın takvimlerinde UID ile ana kayıtlar.
///
/// # Errors
/// Depolama hatası.
pub async fn find_masters_by_uid(storage: &Storage, account: AccountId, uid: &str) -> DomainResult<Vec<EventId>> {
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT e.id FROM calendar_events e JOIN calendars c ON c.id = e.calendar_id \
          WHERE c.account_id = ? AND e.ical_uid = ? AND e.recurrence_id IS NULL",
    )
    .bind(account.as_uuid())
    .bind(uid)
    .fetch_all(storage.read().pool())
    .await
    .map_err(db("UID ile ana kayıt"))?;
    Ok(ids.into_iter().map(EventId::from_uuid).collect())
}

/// Ana kayıtlar (tekil etkinlikler ve seriler); `recurring_only` ise yalnız seriler.
///
/// # Errors
/// Depolama hatası.
pub async fn masters(storage: &Storage, recurring_only: bool) -> DomainResult<Vec<EventId>> {
    let sql = if recurring_only {
        "SELECT id FROM calendar_events WHERE series_master_id IS NULL AND rrule IS NOT NULL"
    } else {
        "SELECT id FROM calendar_events WHERE series_master_id IS NULL"
    };
    let ids: Vec<uuid::Uuid> =
        sqlx::query_scalar(sql).fetch_all(storage.read().pool()).await.map_err(db("ana kayıtlar"))?;
    Ok(ids.into_iter().map(EventId::from_uuid).collect())
}

/// Takvimin hesabı ve varsayılan saat dilimi.
///
/// # Errors
/// Takvim yoksa veya depolama hatası.
pub async fn calendar_info(storage: &Storage, id: CalendarId) -> DomainResult<(AccountId, chrono_tz::Tz)> {
    let row = sqlx::query("SELECT account_id, timezone FROM calendars WHERE id = ?")
        .bind(id.as_uuid())
        .fetch_optional(storage.read().pool())
        .await
        .map_err(db("takvim"))?
        .ok_or_else(|| DomainError::NotFound { entity: "calendar", id: id.to_string() })?;
    let tz = col::<String>(&row, "timezone")?.parse().unwrap_or(chrono_tz::Tz::UTC);
    Ok((AccountId::from_uuid(col(&row, "account_id")?), tz))
}

/// Hesabın varsayılan (yoksa ilk düzenlenebilir) takvimi.
///
/// # Errors
/// Depolama hatası.
pub async fn default_calendar(storage: &Storage, account: AccountId) -> DomainResult<Option<CalendarId>> {
    let id: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM calendars WHERE account_id = ? AND can_edit = 1 ORDER BY is_default DESC, created_at LIMIT 1",
    )
    .bind(account.as_uuid())
    .fetch_optional(storage.read().pool())
    .await
    .map_err(db("varsayılan takvim"))?;
    Ok(id.map(CalendarId::from_uuid))
}

/// Hesabın e-posta adresi (küçük harf).
///
/// # Errors
/// Hesap yoksa veya depolama hatası.
pub async fn account_address(storage: &Storage, account: AccountId) -> DomainResult<String> {
    let address: Option<String> = sqlx::query_scalar("SELECT email_address FROM accounts WHERE id = ?")
        .bind(account.as_uuid())
        .fetch_optional(storage.read().pool())
        .await
        .map_err(db("hesap adresi"))?;
    address
        .map(|a| a.trim().to_lowercase())
        .ok_or_else(|| DomainError::NotFound { entity: "account", id: account.to_string() })
}

/// Takvim ızgarası / uygunluk için önbellekteki oluşum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    /// Takvim.
    pub calendar_id: CalendarId,
    /// Oluşumu temsil eden kayıt (ana kayıt veya istisna).
    pub event_id: EventId,
    /// Seri ana kaydı (tekil etkinlikte kendisi).
    pub master_id: EventId,
    /// Başlangıç (UTC ms).
    pub start_utc: i64,
    /// Bitiş (UTC ms).
    pub end_utc: i64,
    /// Görünüm.
    pub show_as: ShowAs,
    /// Başlık.
    pub summary: String,
    /// Konum.
    pub location: Option<String>,
    /// Tüm gün mü.
    pub is_all_day: bool,
    /// Özel mi (başkalarına “meşgul” olarak gösterilir).
    pub is_private: bool,
}

/// Takvimlerin `[from, to)` aralığıyla kesişen oluşumları (başlangıca göre).
///
/// # Errors
/// Depolama hatası.
pub async fn occurrences(storage: &Storage, calendars: &[CalendarId], from: i64, to: i64) -> DomainResult<Vec<Occurrence>> {
    let mut out = Vec::new();
    for calendar in calendars {
        let rows = sqlx::query(
            "SELECT i.calendar_id, i.event_id, COALESCE(e.series_master_id, e.id) AS master_id, i.occurrence_start, \
                    i.occurrence_end, i.show_as, e.summary, e.location, e.is_all_day, e.visibility \
               FROM event_instances i JOIN calendar_events e ON e.id = i.event_id \
              WHERE i.calendar_id = ?1 AND i.occurrence_start < ?3 \
                AND (i.occurrence_end > ?2 OR (i.occurrence_end = i.occurrence_start AND i.occurrence_start >= ?2)) \
              ORDER BY i.occurrence_start",
        )
        .bind(calendar.as_uuid())
        .bind(from)
        .bind(to)
        .fetch_all(storage.read().pool())
        .await
        .map_err(db("oluşumlar"))?;
        for row in &rows {
            out.push(Occurrence {
                calendar_id: CalendarId::from_uuid(col(row, "calendar_id")?),
                event_id: EventId::from_uuid(col(row, "event_id")?),
                master_id: EventId::from_uuid(col(row, "master_id")?),
                start_utc: col(row, "occurrence_start")?,
                end_utc: col(row, "occurrence_end")?,
                show_as: enum_col(row, "show_as")?,
                summary: col(row, "summary")?,
                location: col(row, "location")?,
                is_all_day: col::<i64>(row, "is_all_day")? != 0,
                is_private: col::<String>(row, "visibility")? != "public",
            });
        }
    }
    out.sort_by_key(|o| (o.start_utc, o.event_id));
    Ok(out)
}

/// Serinin (ana kayıt + istisnalar) `after`'dan sonra başlayan ilk oluşumu.
///
/// # Errors
/// Depolama hatası.
pub async fn next_instance_start(storage: &Storage, master: EventId, after: i64) -> DomainResult<Option<i64>> {
    sqlx::query_scalar(
        "SELECT MIN(occurrence_start) FROM event_instances \
          WHERE occurrence_start > ?2 AND (event_id = ?1 OR event_id IN \
                (SELECT id FROM calendar_events WHERE series_master_id = ?1))",
    )
    .bind(master.as_uuid())
    .bind(after)
    .fetch_one(storage.read().pool())
    .await
    .map_err(db("sıradaki oluşum"))
}

/// Görevi yükler.
///
/// # Errors
/// Depolama hatası.
pub async fn load_task(storage: &Storage, id: TaskId) -> DomainResult<Option<TaskRecord>> {
    let pool = storage.read().pool();
    let Some(row) = sqlx::query(
        "SELECT id, task_list_id, parent_task_id, remote_id, title, body, status, priority, start_at, due_at, due_tz, \
                completed_at, rrule, source_message_id, sort_order FROM tasks WHERE id = ?",
    )
    .bind(id.as_uuid())
    .fetch_optional(pool)
    .await
    .map_err(db("görev"))?
    else {
        return Ok(None);
    };
    let categories: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT category_id FROM task_categories WHERE task_id = ?")
        .bind(id.as_uuid())
        .fetch_all(pool)
        .await
        .map_err(db("görev kategorileri"))?;
    Ok(Some(TaskRecord {
        id,
        task_list_id: TaskListId::from_uuid(col(&row, "task_list_id")?),
        parent_task_id: col::<Option<uuid::Uuid>>(&row, "parent_task_id")?.map(TaskId::from_uuid),
        remote_id: col(&row, "remote_id")?,
        title: col(&row, "title")?,
        body: col(&row, "body")?,
        status: enum_col(&row, "status")?,
        priority: enum_col(&row, "priority")?,
        start_at: col(&row, "start_at")?,
        due_at: col(&row, "due_at")?,
        due_tz: col(&row, "due_tz")?,
        completed_at: col(&row, "completed_at")?,
        rrule: col(&row, "rrule")?,
        source_message_id: col::<Option<uuid::Uuid>>(&row, "source_message_id")?.map(MessageId::from_uuid),
        sort_order: col(&row, "sort_order")?,
        categories: categories.into_iter().map(CategoryId::from_uuid).collect(),
    }))
}

/// Hesabın varsayılan (yoksa ilk) görev listesi.
///
/// # Errors
/// Depolama hatası.
pub async fn default_task_list(storage: &Storage, account: AccountId) -> DomainResult<Option<TaskListId>> {
    let id: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM task_lists WHERE account_id = ? ORDER BY is_default DESC, created_at LIMIT 1")
            .bind(account.as_uuid())
            .fetch_optional(storage.read().pool())
            .await
            .map_err(db("varsayılan görev listesi"))?;
    Ok(id.map(TaskListId::from_uuid))
}

async fn contact_from_row(storage: &Storage, row: &SqliteRow) -> DomainResult<ContactRecord> {
    let id: uuid::Uuid = col(row, "id")?;
    let pool = storage.read().pool();
    let emails = sqlx::query("SELECT address, label, is_primary FROM contact_emails WHERE contact_id = ? ORDER BY is_primary DESC, address_normalized")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db("kişi e-postaları"))?
        .iter()
        .map(|r| Ok(ContactEmail { address: col(r, "address")?, label: col(r, "label")?, is_primary: col::<i64>(r, "is_primary")? != 0 }))
        .collect::<DomainResult<Vec<_>>>()?;
    let phones = sqlx::query("SELECT number, label FROM contact_phones WHERE contact_id = ? ORDER BY position")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db("kişi telefonları"))?
        .iter()
        .map(|r| Ok(ContactPhone { number: col(r, "number")?, label: col(r, "label")? }))
        .collect::<DomainResult<Vec<_>>>()?;
    Ok(ContactRecord {
        id: ContactId::from_uuid(id),
        address_book_id: AddressBookId::from_uuid(col(row, "address_book_id")?),
        remote_id: col(row, "remote_id")?,
        vcard_uid: col(row, "vcard_uid")?,
        display_name: col(row, "display_name")?,
        given_name: col(row, "given_name")?,
        family_name: col(row, "family_name")?,
        company: col(row, "company")?,
        job_title: col(row, "job_title")?,
        birthday: col(row, "birthday")?,
        notes: col(row, "notes")?,
        emails,
        phones,
        photo_blob: hash_col(row, "photo_blob_hash")?,
        vcard_blob: hash_col(row, "vcard_blob_hash")?,
        etag: col(row, "etag")?,
    })
}

const CONTACT_COLUMNS: &str = "c.id, c.address_book_id, c.remote_id, c.vcard_uid, c.display_name, c.given_name, \
    c.family_name, c.company, c.job_title, c.birthday, c.notes, c.photo_blob_hash, c.vcard_blob_hash, c.etag";

/// Kişiyi yükler.
///
/// # Errors
/// Depolama hatası.
pub async fn load_contact(storage: &Storage, id: ContactId) -> DomainResult<Option<ContactRecord>> {
    let sql = format!("SELECT {CONTACT_COLUMNS} FROM contacts c WHERE c.id = ?");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id.as_uuid())
        .fetch_optional(storage.read().pool())
        .await
        .map_err(db("kişi"))?;
    match row {
        Some(row) => Ok(Some(contact_from_row(storage, &row).await?)),
        None => Ok(None),
    }
}

/// Adres defterindeki kişiler (ada göre).
///
/// # Errors
/// Depolama hatası.
pub async fn contacts_in_book(storage: &Storage, book: AddressBookId) -> DomainResult<Vec<ContactRecord>> {
    let sql = format!("SELECT {CONTACT_COLUMNS} FROM contacts c WHERE c.address_book_id = ? ORDER BY c.display_name");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(book.as_uuid())
        .fetch_all(storage.read().pool())
        .await
        .map_err(db("kişiler"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(contact_from_row(storage, row).await?);
    }
    Ok(out)
}

/// E-posta adresine (büyük/küçük harf duyarsız) sahip kişiler.
///
/// # Errors
/// Depolama hatası.
pub async fn contacts_by_email(storage: &Storage, address: &str) -> DomainResult<Vec<ContactRecord>> {
    let sql = format!(
        "SELECT {CONTACT_COLUMNS} FROM contacts c JOIN contact_emails m ON m.contact_id = c.id \
          WHERE m.address_normalized = ? ORDER BY c.display_name"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(address.trim().to_lowercase())
        .fetch_all(storage.read().pool())
        .await
        .map_err(db("adresle kişi"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(contact_from_row(storage, row).await?);
    }
    Ok(out)
}

/// Adres defterinde vCard UID ile kişi.
///
/// # Errors
/// Depolama hatası.
pub async fn find_contact_by_uid(storage: &Storage, book: AddressBookId, uid: &str) -> DomainResult<Option<ContactId>> {
    let id: Option<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM contacts WHERE address_book_id = ? AND vcard_uid = ?")
        .bind(book.as_uuid())
        .bind(uid)
        .fetch_optional(storage.read().pool())
        .await
        .map_err(db("UID ile kişi"))?;
    Ok(id.map(ContactId::from_uuid))
}

fn reminder_from_row(row: &SqliteRow) -> DomainResult<ReminderRecord> {
    let target = match (col::<Option<uuid::Uuid>>(row, "event_id")?, col::<Option<uuid::Uuid>>(row, "task_id")?) {
        (Some(e), None) => ReminderTarget::Event(EventId::from_uuid(e)),
        (None, Some(t)) => ReminderTarget::Task(TaskId::from_uuid(t)),
        _ => return Err(DomainError::Integrity("hatırlatıcının hedefi tutarsız".into())),
    };
    let trigger = match (col::<Option<i64>>(row, "offset_minutes")?, col::<Option<i64>>(row, "absolute_at")?) {
        (Some(minutes), None) => ReminderTrigger::BeforeStart { minutes },
        (None, Some(at)) => ReminderTrigger::At(at),
        _ => return Err(DomainError::Integrity("hatırlatıcı tetikleyicisi tutarsız".into())),
    };
    Ok(ReminderRecord {
        id: ReminderId::from_uuid(col(row, "id")?),
        target,
        trigger,
        next_fire_at: col(row, "next_fire_at")?,
        snoozed_until: col(row, "snoozed_until")?,
        state: enum_col::<ReminderState>(row, "state")?,
    })
}

const REMINDER_COLUMNS: &str = "id, event_id, task_id, offset_minutes, absolute_at, next_fire_at, snoozed_until, state";

/// Zamanı gelmiş etkin hatırlatıcılar (`next_fire_at <= now`).
///
/// # Errors
/// Depolama hatası.
pub async fn due_reminders(storage: &Storage, now: i64, limit: u32) -> DomainResult<Vec<ReminderRecord>> {
    let sql = format!(
        "SELECT {REMINDER_COLUMNS} FROM reminders WHERE state = 'active' AND next_fire_at <= ? \
          ORDER BY next_fire_at LIMIT ?"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(now)
        .bind(i64::from(limit))
        .fetch_all(storage.read().pool())
        .await
        .map_err(db("zamanı gelen hatırlatıcılar"))?
        .iter()
        .map(reminder_from_row)
        .collect()
}

/// Sıradaki etkin hatırlatıcının zamanı.
///
/// # Errors
/// Depolama hatası.
pub async fn next_reminder_at(storage: &Storage) -> DomainResult<Option<i64>> {
    sqlx::query_scalar("SELECT MIN(next_fire_at) FROM reminders WHERE state = 'active'")
        .fetch_one(storage.read().pool())
        .await
        .map_err(db("sıradaki hatırlatıcı"))
}

/// Öğenin hatırlatıcıları.
///
/// # Errors
/// Depolama hatası.
pub async fn reminders_for(storage: &Storage, target: ReminderTarget) -> DomainResult<Vec<ReminderRecord>> {
    let (event, task) = match target {
        ReminderTarget::Event(id) => (Some(id.as_uuid()), None),
        ReminderTarget::Task(id) => (None, Some(id.as_uuid())),
    };
    let sql = format!("SELECT {REMINDER_COLUMNS} FROM reminders WHERE event_id IS ? AND task_id IS ? ORDER BY id");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(event)
        .bind(task)
        .fetch_all(storage.read().pool())
        .await
        .map_err(db("öğenin hatırlatıcıları"))?
        .iter()
        .map(reminder_from_row)
        .collect()
}

/// Hatırlatıcıyı yükler.
///
/// # Errors
/// Depolama hatası.
pub async fn load_reminder(storage: &Storage, id: ReminderId) -> DomainResult<Option<ReminderRecord>> {
    let sql = format!("SELECT {REMINDER_COLUMNS} FROM reminders WHERE id = ?");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id.as_uuid())
        .fetch_optional(storage.read().pool())
        .await
        .map_err(db("hatırlatıcı"))?
        .as_ref()
        .map(reminder_from_row)
        .transpose()
}

/// E-postadan görev/davet için gereken alanlar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSeed {
    /// Hesap.
    pub account_id: AccountId,
    /// Konu.
    pub subject: String,
    /// Gönderen adresi.
    pub from_address: Option<String>,
    /// Alınma zamanı.
    pub received_at: i64,
    /// Düz metin gövde blob'u.
    pub body_text: Option<BlobHash>,
    /// `text/calendar` ekleri (veya `.ics` uzantılılar).
    pub calendar_parts: Vec<BlobHash>,
}

/// E-postanın görev/davet tohumunu okur.
///
/// # Errors
/// Depolama hatası.
pub async fn message_seed(storage: &Storage, id: MessageId) -> DomainResult<Option<MessageSeed>> {
    let pool = storage.read().pool();
    let Some(row) = sqlx::query("SELECT account_id, subject, from_address, received_at, body_text_blob_hash FROM messages WHERE id = ?")
        .bind(id.as_uuid())
        .fetch_optional(pool)
        .await
        .map_err(db("e-posta"))?
    else {
        return Ok(None);
    };
    let parts: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT blob_hash FROM attachments WHERE message_id = ? AND blob_hash IS NOT NULL \
            AND (lower(content_type) LIKE 'text/calendar%' OR lower(filename) LIKE '%.ics') ORDER BY mime_part_path",
    )
    .bind(id.as_uuid())
    .fetch_all(pool)
    .await
    .map_err(db("takvim ekleri"))?;
    Ok(Some(MessageSeed {
        account_id: AccountId::from_uuid(col(&row, "account_id")?),
        subject: col(&row, "subject")?,
        from_address: col(&row, "from_address")?,
        received_at: col(&row, "received_at")?,
        body_text: hash_col(&row, "body_text_blob_hash")?,
        calendar_parts: parts.iter().map(|b| BlobHash::from_slice(b)).collect::<DomainResult<Vec<_>>>()?,
    }))
}

/// Blob'u en fazla `max_bytes` okuyup UTF-8 (kayıplı) metne çevirir.
///
/// # Errors
/// Blob okunamazsa.
pub async fn read_blob_text(storage: &Storage, hash: &BlobHash, max_bytes: usize) -> DomainResult<(String, bool)> {
    use tokio::io::AsyncReadExt;
    let reader = storage.blobs().open_reader(hash).await?;
    let mut limited = reader.take(u64::try_from(max_bytes).unwrap_or(u64::MAX).saturating_add(1));
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| DomainError::Io { context: "blob okuma", kind: e.kind(), message: e.to_string() })?;
    let truncated = bytes.len() > max_bytes;
    bytes.truncate(max_bytes);
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

/// Takvim listesi satırı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarInfo {
    /// Kimlik.
    pub id: CalendarId,
    /// Hesap.
    pub account_id: AccountId,
    /// Ad.
    pub name: String,
    /// Renk.
    pub color: Option<String>,
}

/// Tüm takvimler (hesap, varsayılan önce, ad).
///
/// # Errors
/// Depolama hatası.
pub async fn calendars(storage: &Storage) -> DomainResult<Vec<CalendarInfo>> {
    let rows = sqlx::query("SELECT id, account_id, name, color FROM calendars ORDER BY account_id, is_default DESC, name")
        .fetch_all(storage.read().pool())
        .await
        .map_err(db("takvimler"))?;
    rows.iter()
        .map(|row| {
            Ok(CalendarInfo {
                id: CalendarId::from_uuid(col(row, "id")?),
                account_id: AccountId::from_uuid(col(row, "account_id")?),
                name: col(row, "name")?,
                color: col(row, "color")?,
            })
        })
        .collect()
}
