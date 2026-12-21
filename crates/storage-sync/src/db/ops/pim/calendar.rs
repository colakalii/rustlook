//! Takvim ve etkinlik işlemleri.

use super::{dirty, link_categories, normalize_address, required};
use crate::db::ops::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::{AccountId, CalendarId, EventId};
use rustlook_core::model::{EventInstance, EventRecord, NewCalendar};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

/// Etkinlik başına en fazla açılmış oluşum (önbellek şişmesine karşı).
pub(crate) const MAX_INSTANCES_PER_SERIES: usize = 5_000;

pub(crate) async fn calendar_account(conn: &mut SqliteConnection, id: CalendarId) -> DomainResult<AccountId> {
    let account: Option<uuid::Uuid> = sqlx::query_scalar("SELECT account_id FROM calendars WHERE id = ?")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("takvim hesabı"))?;
    account
        .map(AccountId::from_uuid)
        .ok_or_else(|| DomainError::NotFound { entity: "calendar", id: id.to_string() })
}

pub(in crate::db::ops) async fn upsert_calendar(
    conn: &mut SqliteConnection,
    calendar: &NewCalendar,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let name = required(&calendar.name, "takvim adı")?;
    if calendar.timezone.parse::<chrono_tz::Tz>().is_err() {
        return Err(DomainError::Validation(format!("bilinmeyen saat dilimi: {}", calendar.timezone)));
    }
    if calendar.is_default {
        sqlx::query("UPDATE calendars SET is_default = 0 WHERE account_id = ? AND id <> ? AND is_default = 1")
            .bind(calendar.account_id.as_uuid())
            .bind(calendar.id.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err("varsayılan takvim"))?;
    }
    let result = sqlx::query(
        "INSERT INTO calendars (id, account_id, remote_id, name, color, timezone, is_default, can_edit, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9) \
         ON CONFLICT (id) DO UPDATE SET remote_id = excluded.remote_id, name = excluded.name, color = excluded.color, \
             timezone = excluded.timezone, is_default = excluded.is_default, can_edit = excluded.can_edit, \
             revision = calendars.revision + 1, updated_at = excluded.updated_at \
         WHERE calendars.account_id = excluded.account_id",
    )
    .bind(calendar.id.as_uuid())
    .bind(calendar.account_id.as_uuid())
    .bind(calendar.remote_id.as_deref())
    .bind(name)
    .bind(calendar.color.as_deref())
    .bind(&calendar.timezone)
    .bind(calendar.is_default)
    .bind(calendar.can_edit)
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("takvim kaydetme"))?;
    if result.rows_affected() == 0 {
        return Err(DomainError::Validation("takvim başka bir hesaba ait".into()));
    }
    Ok(Applied::new(
        WriteOutcome::Done,
        vec![SystemEvent::CalendarChanged { calendar_id: calendar.id, event_ids: Vec::new() }],
    ))
}

fn validate(event: &EventRecord) -> DomainResult<()> {
    required(&event.ical_uid, "etkinlik UID")?;
    if event.end_utc < event.start_utc {
        return Err(DomainError::Validation("etkinlik bitişi başlangıçtan önce".into()));
    }
    for tz in [&event.start_tz, &event.end_tz] {
        if tz.parse::<chrono_tz::Tz>().is_err() {
            return Err(DomainError::Validation(format!("bilinmeyen saat dilimi: {tz}")));
        }
    }
    match (event.series_master_id, event.recurrence_id) {
        (None, None) => {}
        (Some(_), Some(_)) if event.rrule.is_none() => {}
        (Some(_), Some(_)) => return Err(DomainError::Validation("seri istisnasının kendi RRULE'u olamaz".into())),
        _ => return Err(DomainError::Validation("istisna için ana kayıt ve RECURRENCE-ID birlikte gerekir".into())),
    }
    if event.series_master_id == Some(event.id) {
        return Err(DomainError::Validation("etkinlik kendi istisnası olamaz".into()));
    }
    Ok(())
}

pub(in crate::db::ops) async fn save_event(
    conn: &mut SqliteConnection,
    event: &EventRecord,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    validate(event)?;
    let account = calendar_account(conn, event.calendar_id).await?;
    if let Some(master) = event.series_master_id {
        let row: Option<(uuid::Uuid, String)> = sqlx::query_as(
            "SELECT calendar_id, ical_uid FROM calendar_events WHERE id = ? AND series_master_id IS NULL",
        )
        .bind(master.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("seri ana kaydı"))?;
        match row {
            Some((calendar, uid)) if calendar == event.calendar_id.as_uuid() && uid == event.ical_uid => {}
            Some(_) => return Err(DomainError::Validation("istisna ana kayıtla aynı takvim ve UID'de olmalı".into())),
            None => return Err(DomainError::NotFound { entity: "calendar_event", id: master.to_string() }),
        }
    }
    let id = event.id.as_uuid();
    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO calendar_events (id, calendar_id, series_master_id, remote_id, ical_uid, recurrence_id, summary, \
             description, location, start_utc, end_utc, start_tz, end_tz, is_all_day, rrule, status, show_as, \
             visibility, organizer_address, my_response, itip_sequence, online_meeting_url, source_message_id, \
             ics_blob_hash, etag, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, \
                 ?23, ?24, ?25, ?26, ?26) \
         ON CONFLICT (id) DO UPDATE SET calendar_id = excluded.calendar_id, \
             series_master_id = excluded.series_master_id, remote_id = excluded.remote_id, \
             ical_uid = excluded.ical_uid, recurrence_id = excluded.recurrence_id, summary = excluded.summary, \
             description = excluded.description, location = excluded.location, start_utc = excluded.start_utc, \
             end_utc = excluded.end_utc, start_tz = excluded.start_tz, end_tz = excluded.end_tz, \
             is_all_day = excluded.is_all_day, rrule = excluded.rrule, status = excluded.status, \
             show_as = excluded.show_as, visibility = excluded.visibility, \
             organizer_address = excluded.organizer_address, my_response = excluded.my_response, \
             itip_sequence = excluded.itip_sequence, online_meeting_url = excluded.online_meeting_url, \
             source_message_id = COALESCE(excluded.source_message_id, calendar_events.source_message_id), \
             ics_blob_hash = COALESCE(excluded.ics_blob_hash, calendar_events.ics_blob_hash), \
             etag = excluded.etag, revision = calendar_events.revision + 1, updated_at = excluded.updated_at \
         RETURNING revision",
    )
    .bind(id)
    .bind(event.calendar_id.as_uuid())
    .bind(event.series_master_id.map(|m| m.as_uuid()))
    .bind(event.remote_id.as_deref())
    .bind(event.ical_uid.trim())
    .bind(event.recurrence_id)
    .bind(&event.summary)
    .bind(event.description.as_deref())
    .bind(event.location.as_deref())
    .bind(event.start_utc)
    .bind(event.end_utc)
    .bind(&event.start_tz)
    .bind(&event.end_tz)
    .bind(event.is_all_day)
    .bind(event.rrule.as_deref())
    .bind(event.status.as_str())
    .bind(event.show_as.as_str())
    .bind(event.visibility.as_str())
    .bind(event.organizer.as_deref().map(normalize_address))
    .bind(event.my_response.as_str())
    .bind(i64::from(event.sequence))
    .bind(event.online_meeting_url.as_deref())
    .bind(event.source_message_id.map(|m| m.as_uuid()))
    .bind(event.ics_blob.as_ref().map(|h| h.as_bytes().to_vec()))
    .bind(event.etag.as_deref())
    .bind(ctx.now)
    .fetch_one(&mut *conn)
    .await
    .map_err(db_err("etkinlik kaydetme"))?;

    for sql in [
        "DELETE FROM event_attendees WHERE event_id = ?",
        "DELETE FROM event_recurrence_dates WHERE event_id = ?",
        "DELETE FROM event_categories WHERE event_id = ?",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *conn).await.map_err(db_err("etkinlik ayrıntıları silme"))?;
    }
    for attendee in &event.attendees {
        let normalized = normalize_address(&attendee.address);
        if normalized.is_empty() {
            continue;
        }
        sqlx::query(
            "INSERT INTO event_attendees (event_id, address_normalized, address, display_name, role, partstat, rsvp, \
                                          is_organizer) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (event_id, address_normalized) DO UPDATE SET partstat = excluded.partstat, \
                 is_organizer = MAX(event_attendees.is_organizer, excluded.is_organizer)",
        )
        .bind(id)
        .bind(&normalized)
        .bind(attendee.address.trim())
        .bind(attendee.display_name.as_deref())
        .bind(attendee.role.as_str())
        .bind(attendee.status.as_str())
        .bind(attendee.rsvp)
        .bind(attendee.is_organizer)
        .execute(&mut *conn)
        .await
        .map_err(db_err("katılımcı"))?;
    }
    for (kind, values) in [("rdate", &event.rdates), ("exdate", &event.exdates)] {
        for value in values {
            sqlx::query(
                "INSERT INTO event_recurrence_dates (event_id, kind, value_utc) VALUES (?, ?, ?) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(kind)
            .bind(value)
            .execute(&mut *conn)
            .await
            .map_err(db_err("tekrar tarihi"))?;
        }
    }
    link_categories(
        conn,
        "INSERT INTO event_categories (event_id, category_id) SELECT ?1, id FROM categories \
         WHERE id = ?2 AND account_id = ?3 ON CONFLICT DO NOTHING",
        id,
        account,
        &event.categories,
    )
    .await?;

    Ok(Applied::new(
        WriteOutcome::Count(u64::try_from(revision).unwrap_or(0)),
        vec![
            SystemEvent::CalendarChanged { calendar_id: event.calendar_id, event_ids: vec![event.id] },
            dirty(Some(account)),
        ],
    ))
}

pub(in crate::db::ops) async fn delete_event(conn: &mut SqliteConnection, id: EventId) -> DomainResult<Applied> {
    let calendar: Option<uuid::Uuid> = sqlx::query_scalar("DELETE FROM calendar_events WHERE id = ? RETURNING calendar_id")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("etkinlik silme"))?;
    let Some(calendar) = calendar.map(CalendarId::from_uuid) else {
        return Ok(Applied::new(WriteOutcome::Count(0), Vec::new()));
    };
    let account = calendar_account(conn, calendar).await?;
    Ok(Applied::new(
        WriteOutcome::Count(1),
        vec![SystemEvent::CalendarChanged { calendar_id: calendar, event_ids: vec![id] }, dirty(Some(account))],
    ))
}

/// Serinin (ana kayıt + istisnaları) oluşum önbelleğini baştan yazar.
pub(in crate::db::ops) async fn replace_instances(
    conn: &mut SqliteConnection,
    master: EventId,
    instances: &[EventInstance],
) -> DomainResult<Applied> {
    if instances.len() > MAX_INSTANCES_PER_SERIES {
        return Err(DomainError::Validation(format!(
            "seri başına en fazla {MAX_INSTANCES_PER_SERIES} oluşum önbelleğe alınır"
        )));
    }
    let calendar: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT calendar_id FROM calendar_events WHERE id = ? AND series_master_id IS NULL")
            .bind(master.as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err("seri takvimi"))?;
    let Some(calendar) = calendar else {
        return Err(DomainError::NotFound { entity: "calendar_event", id: master.to_string() });
    };
    sqlx::query(
        "DELETE FROM event_instances WHERE event_id = ?1 \
            OR event_id IN (SELECT id FROM calendar_events WHERE series_master_id = ?1)",
    )
    .bind(master.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("oluşum önbelleği silme"))?;
    let mut written = 0_u64;
    for instance in instances {
        if instance.end_utc < instance.start_utc {
            return Err(DomainError::Validation("oluşum bitişi başlangıçtan önce".into()));
        }
        let result = sqlx::query(
            "INSERT INTO event_instances (event_id, calendar_id, occurrence_start, occurrence_end, show_as) \
             SELECT id, calendar_id, ?2, ?3, ?4 FROM calendar_events \
              WHERE id = ?1 AND (id = ?5 OR series_master_id = ?5) \
             ON CONFLICT (event_id, occurrence_start) DO UPDATE SET occurrence_end = excluded.occurrence_end, \
                 show_as = excluded.show_as",
        )
        .bind(instance.event_id.as_uuid())
        .bind(instance.start_utc)
        .bind(instance.end_utc)
        .bind(instance.show_as.as_str())
        .bind(master.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("oluşum önbelleği"))?;
        written += result.rows_affected();
    }
    Ok(Applied::new(
        WriteOutcome::Count(written),
        vec![SystemEvent::CalendarChanged { calendar_id: CalendarId::from_uuid(calendar), event_ids: vec![master] }],
    ))
}
