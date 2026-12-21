//! Takvim/kişi/görev/not kayıtlarından arama belgesi (`storage-sync` okuma havuzu).

use crate::document::{DocKind, ItemDocument};
use crate::html_text::html_to_text;
use crate::ports::DocRef;
use rustlook_core::{DomainError, DomainResult};
use sqlx::Row;
use storage_sync::Storage;

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> DomainError {
    move |e| DomainError::Storage { context, message: e.to_string(), transient: false }
}

fn get<'r, T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>>(
    row: &'r sqlx::sqlite::SqliteRow,
    name: &'static str,
) -> DomainResult<T> {
    row.try_get(name).map_err(db(name))
}

fn join(parts: impl IntoIterator<Item = Option<String>>) -> String {
    parts.into_iter().flatten().filter(|p| !p.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

/// Öğe belgesini yükler; kayıt yoksa `None`.
///
/// # Errors
/// Depolama hatası.
pub(crate) async fn load(storage: &Storage, doc: DocRef) -> DomainResult<Option<ItemDocument>> {
    let pool = storage.read().pool();
    match doc.kind {
        DocKind::Event => {
            let Some(row) = sqlx::query(
                "SELECT summary, description, location, organizer_address, start_utc FROM calendar_events WHERE id = ?",
            )
            .bind(doc.id)
            .fetch_optional(pool)
            .await
            .map_err(db("aranacak etkinlik"))?
            else {
                return Ok(None);
            };
            let people: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT address, display_name FROM event_attendees WHERE event_id = ? AND is_organizer = 0",
            )
            .bind(doc.id)
            .fetch_all(pool)
            .await
            .map_err(db("aranacak katılımcılar"))?;
            Ok(Some(ItemDocument {
                kind: DocKind::Event,
                title: get(&row, "summary")?,
                body: join([get(&row, "description")?, get(&row, "location")?]),
                from: get::<Option<String>>(&row, "organizer_address")?.unwrap_or_default(),
                people: people.into_iter().map(|(a, n)| n.map_or_else(|| a.clone(), |n| format!("{n} <{a}>"))).collect(),
                date_ms: Some(get(&row, "start_utc")?),
            }))
        }
        DocKind::Contact => {
            let Some(row) =
                sqlx::query("SELECT display_name, company, job_title, notes, updated_at FROM contacts WHERE id = ?")
                    .bind(doc.id)
                    .fetch_optional(pool)
                    .await
                    .map_err(db("aranacak kişi"))?
            else {
                return Ok(None);
            };
            let emails: Vec<String> =
                sqlx::query_scalar("SELECT address FROM contact_emails WHERE contact_id = ? ORDER BY is_primary DESC")
                    .bind(doc.id)
                    .fetch_all(pool)
                    .await
                    .map_err(db("aranacak e-postalar"))?;
            let phones: Vec<String> = sqlx::query_scalar("SELECT number FROM contact_phones WHERE contact_id = ? ORDER BY position")
                .bind(doc.id)
                .fetch_all(pool)
                .await
                .map_err(db("aranacak telefonlar"))?;
            let mut body = join([get(&row, "company")?, get(&row, "job_title")?, get(&row, "notes")?]);
            for phone in phones {
                body.push('\n');
                body.push_str(&phone);
            }
            Ok(Some(ItemDocument {
                kind: DocKind::Contact,
                title: get(&row, "display_name")?,
                body,
                from: emails.first().cloned().unwrap_or_default(),
                people: emails.into_iter().skip(1).collect(),
                date_ms: Some(get(&row, "updated_at")?),
            }))
        }
        DocKind::Task => {
            let Some(row) = sqlx::query("SELECT title, body, due_at, updated_at FROM tasks WHERE id = ?")
                .bind(doc.id)
                .fetch_optional(pool)
                .await
                .map_err(db("aranacak görev"))?
            else {
                return Ok(None);
            };
            Ok(Some(ItemDocument {
                kind: DocKind::Task,
                title: get(&row, "title")?,
                body: get::<Option<String>>(&row, "body")?.unwrap_or_default(),
                from: String::new(),
                people: Vec::new(),
                date_ms: Some(get::<Option<i64>>(&row, "due_at")?.unwrap_or(get(&row, "updated_at")?)),
            }))
        }
        DocKind::Note => {
            let Some(row) = sqlx::query("SELECT title, body_format, body, updated_at FROM notes WHERE id = ?")
                .bind(doc.id)
                .fetch_optional(pool)
                .await
                .map_err(db("aranacak not"))?
            else {
                return Ok(None);
            };
            let body: String = get(&row, "body")?;
            let body = if get::<String>(&row, "body_format")? == "html" { html_to_text(&body, 1024 * 1024) } else { body };
            Ok(Some(ItemDocument {
                kind: DocKind::Note,
                title: get(&row, "title")?,
                body,
                from: String::new(),
                people: Vec::new(),
                date_ms: Some(get(&row, "updated_at")?),
            }))
        }
        DocKind::Message | DocKind::Attachment => Ok(None),
    }
}
