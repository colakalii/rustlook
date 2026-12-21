//! [`Command`] → [`Reply`] yürütücüsü.
//!
//! Okumalar okuma havuzundan, yazmalar tek yazıcı aktörden geçer. HTML
//! temizleme CPU yoğun olduğu için `spawn_blocking` içinde yapılır.

use super::contract::{
    AvailabilityView, BackupScheduleDto, BridgeError, CalendarView, Command, ContactGroupView, ErrorCode, InvitationResponse,
    FollowUpItem, FollowUpView, MessageView, OccurrenceView, RecipientView, Reply, ReminderView,
};
use super::pagination::{self, CursorPage};
use crate::runtime::AppRuntime;
use rustlook_core::ids::{FolderId, MessageId};
use rustlook_core::model::BackupSchedule;
use pim_core::itip::Response;
use pim_core::store;
use security_vault::html::{HtmlPolicy, HtmlSanitizer, RemoteContent};
use std::sync::Arc;
use storage_sync::backup::schedule::BackupScheduler;

/// Satır içi görsel başına üst sınır.
const MAX_INLINE_IMAGE: u64 = 3 * 1024 * 1024;
/// İleti başına satır içi görsellerin toplam üst sınırı.
const MAX_INLINE_TOTAL: u64 = 12 * 1024 * 1024;

fn normalize_cid(cid: &str) -> String {
    cid.trim().trim_start_matches("cid:").trim_matches(|c| c == '<' || c == '>').to_ascii_lowercase()
}

/// Okuma bölmesinde gösterilecek en büyük gövde.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

type BridgeResult = Result<Reply, BridgeError>;

fn flagged(on: bool) -> rustlook_core::model::FlagChange {
    rustlook_core::model::FlagChange { flagged: Some(on), ..Default::default() }
}

fn follow_up_view(f: pim_core::follow_up::FollowUp) -> FollowUpView {
    FollowUpView { due_at: f.due_at, reminder_at: f.reminder_at, completed: f.completed }
}

impl AppRuntime {
    /// UI isteğini yürütür.
    ///
    /// # Errors
    /// [`BridgeError`] (sınıflandırılmış, Türkçe açıklamalı).
    pub async fn dispatch(&self, command: Command) -> BridgeResult {
        match command {
            Command::ListAccounts => Ok(Reply::Accounts(self.storage.read().accounts().await?)),
            Command::ListFolders { account_id } => Ok(Reply::Folders(self.storage.read().folder_tree(account_id).await?)),
            Command::ListMessages { folder_id, cursor, limit } => {
                let cursor = cursor.as_deref().map(pagination::decode).transpose()?;
                let page = self.storage.read().list_messages(folder_id, cursor.as_ref(), limit).await?;
                Ok(Reply::Messages(CursorPage::from(page)))
            }
            Command::OpenMessage { message_id, allow_remote_images } => self.open_message(message_id, allow_remote_images).await,
            Command::SetFlags { message_ids, change } => {
                if change.flagged == Some(false) {
                    // Bayrak kalkınca takip ve anımsatıcısı da kalkar (Outlook gibi).
                    for id in &message_ids {
                        self.follow_ups.clear(*id).await?;
                    }
                }
                self.storage.writer().set_flags(message_ids, change).await?;
                Ok(Reply::Done)
            }
            Command::CreateFolder { account_id, parent_id, name } => {
                let folder_id = self.accounts.create_folder(account_id, parent_id, &name).await?;
                Ok(Reply::FolderCreated { folder_id })
            }
            Command::RenameFolder { folder_id, name } => {
                self.accounts.rename_folder(folder_id, &name).await?;
                Ok(Reply::Done)
            }
            Command::DeleteFolder { folder_id } => {
                self.accounts.delete_folder(folder_id).await?;
                Ok(Reply::Done)
            }
            Command::GetFollowUp { message_id } => Ok(Reply::FollowUp(self.follow_ups.get(message_id).await?.map(follow_up_view))),
            Command::SetFollowUp { message_id, due_at, reminder_at } => {
                let follow = self.follow_ups.set(message_id, due_at, reminder_at).await?;
                self.storage.writer().set_flags(vec![message_id], flagged(true)).await?;
                Ok(Reply::FollowUp(Some(follow_up_view(follow))))
            }
            Command::CompleteFollowUp { message_ids } => {
                for id in &message_ids {
                    self.follow_ups.complete(*id).await?;
                }
                self.storage.writer().set_flags(message_ids, flagged(false)).await?;
                Ok(Reply::Done)
            }
            Command::ClearFollowUp { message_ids } => {
                for id in &message_ids {
                    self.follow_ups.clear(*id).await?;
                }
                self.storage.writer().set_flags(message_ids, flagged(false)).await?;
                Ok(Reply::Done)
            }
            Command::ListFollowUps => {
                let mut items = Vec::new();
                for (id, due_at) in self.follow_ups.open_items().await? {
                    // Silinmiş e-postanın takibi listede gösterilmez.
                    if let Ok(message) = self.storage.read().message_summary(id).await {
                        items.push(FollowUpItem { message, due_at });
                    }
                }
                Ok(Reply::FollowUps(items))
            }
            Command::ReminderInfo { reminder_id } => Ok(Reply::Reminder(self.follow_ups.reminder_info(reminder_id).await?.map(|r| ReminderView {
                reminder_id: r.reminder_id,
                title: r.title,
                due_at: r.due_at,
                message_id: r.message_id,
                location: r.location,
            }))),
            Command::SnoozeReminder { reminder_id, minutes } => {
                self.follow_ups.snooze(reminder_id, minutes).await?;
                Ok(Reply::Done)
            }
            Command::DismissReminder { reminder_id } => {
                self.follow_ups.dismiss(reminder_id).await?;
                Ok(Reply::Done)
            }
            Command::ScanOutlookAutocomplete => Ok(Reply::AutocompleteSources(
                tokio::task::spawn_blocking(crate::app::autocomplete::scan)
                    .await
                    .map_err(|e| rustlook_core::DomainError::Validation(format!("tarama: {e}")))?,
            )),
            Command::InspectOutlookAutocomplete { path } => Ok(Reply::AutocompleteSources(vec![
                tokio::task::spawn_blocking(move || crate::app::autocomplete::inspect(std::path::Path::new(&path)))
                    .await
                    .map_err(|e| rustlook_core::DomainError::Validation(format!("dosya: {e}")))??,
            ])),
            Command::ImportOutlookAutocomplete { path, account_id } => Ok(Reply::Count(
                crate::app::autocomplete::import(&self.storage, account_id, std::path::Path::new(&path)).await?,
            )),
            Command::SuggestRecipients { account_id, query, limit } => Ok(Reply::Recipients(
                crate::app::autocomplete::suggest(&self.storage, account_id, &query, limit.clamp(1, 50) as usize)
                    .await?
                    .into_iter()
                    .map(|e| RecipientView { name: e.name, address: e.address })
                    .collect(),
            )),
            Command::MarkFolderRead { folder_id } => {
                let ids = self.storage.read().unread_in_folder(folder_id).await?;
                let count = ids.len() as u64;
                for chunk in ids.chunks(500) {
                    self.storage
                        .writer()
                        .set_flags(chunk.to_vec(), rustlook_core::model::FlagChange { read: Some(true), ..Default::default() })
                        .await?;
                }
                Ok(Reply::Count(count))
            }
            Command::MoveMessages { message_ids, folder_id } => {
                self.storage.writer().move_messages(message_ids, folder_id).await?;
                Ok(Reply::Done)
            }
            Command::Search { query, account_ids, folder_ids, offset, limit } => self.search(query, account_ids, folder_ids, offset, limit).await,
            Command::ListCalendars => Ok(Reply::Calendars(
                store::calendars(&self.storage)
                    .await?
                    .into_iter()
                    .map(|c| CalendarView { id: c.id, account_id: c.account_id, name: c.name, color: c.color })
                    .collect(),
            )),
            Command::CalendarRange { calendar_ids, from, to } => {
                let ids = if calendar_ids.is_empty() {
                    store::calendars(&self.storage).await?.into_iter().map(|c| c.id).collect()
                } else {
                    calendar_ids
                };
                let occurrences = self.calendar.occurrences(&ids, from, to).await?;
                Ok(Reply::Occurrences(
                    occurrences
                        .into_iter()
                        .map(|o| OccurrenceView {
                            calendar_id: o.calendar_id,
                            event_id: o.event_id,
                            start: o.start_utc,
                            end: o.end_utc,
                            summary: o.summary,
                            location: o.location,
                            all_day: o.is_all_day,
                            show_as: o.show_as,
                        })
                        .collect(),
                ))
            }
            Command::RespondInvitation { event_id, response, comment } => {
                let response = match response {
                    InvitationResponse::Accept => Response::Accept,
                    InvitationResponse::Tentative => Response::Tentative,
                    InvitationResponse::Decline => Response::Decline,
                };
                let sent = self.itip.respond_and_send(event_id, response, comment.as_deref()).await?;
                Ok(Reply::InvitationSent { message_id: sent.message_id, removed_from_calendar: sent.response.removed_from_calendar })
            }
            Command::FindAvailability { account_id, attendees, from, to } => {
                let result = self.availability.lookup(account_id, &attendees, from, to).await?;
                Ok(Reply::Availability(
                    result
                        .into_iter()
                        .map(|a| AvailabilityView {
                            address: a.address,
                            busy: a.busy.iter().map(|p| (p.start, p.end, p.show_as)).collect(),
                            unknown: a.unknown,
                        })
                        .collect(),
                ))
            }
            Command::ListContactGroups { address_book_id } => Ok(Reply::ContactGroups(
                self.groups
                    .list(address_book_id)
                    .await?
                    .into_iter()
                    .map(|g| ContactGroupView { id: g.id, name: g.name, member_count: g.member_count })
                    .collect(),
            )),
            Command::ExpandContactGroup { group_id } => Ok(Reply::Recipients(
                self.groups
                    .expand(group_id)
                    .await?
                    .into_iter()
                    .map(|r| RecipientView { name: r.display_name, address: r.address })
                    .collect(),
            )),
            Command::GetBackupSchedule => {
                let schedule = self.storage.read().backup_schedule().await?;
                Ok(Reply::BackupSchedule(schedule.map(|s| self.backup_dto(&s))))
            }
            Command::SaveBackupSchedule { schedule, passphrase } => {
                let current = self.storage.read().backup_schedule().await?;
                let record = BackupSchedule {
                    enabled: schedule.enabled,
                    interval_hours: schedule.interval_hours,
                    target_dir: schedule.target_dir,
                    keep_count: schedule.keep_count,
                    secret_ref: "backup/passphrase".into(),
                    last_run_at: current.as_ref().and_then(|c| c.last_run_at),
                    last_status: current.as_ref().and_then(|c| c.last_status),
                    last_error: current.as_ref().and_then(|c| c.last_error.clone()),
                    last_file: current.and_then(|c| c.last_file),
                };
                self.backups.configure(record, passphrase.as_deref()).await?;
                Ok(Reply::Done)
            }
            Command::RunBackupNow => {
                let done = self.backups.run_now().await?;
                Ok(Reply::BackupCreated { path: done.path.display().to_string() })
            }
            Command::AccountStatuses => Ok(Reply::AccountStatuses(self.accounts.statuses())),
            Command::TestAccount { draft, password } => {
                self.accounts.test(&draft, &rustlook_core::secret::Secret::from_text(&password)).await?;
                Ok(Reply::Done)
            }
            Command::AddAccount { draft, password } => {
                let account_id = self.accounts.add(draft, rustlook_core::secret::Secret::from_text(&password)).await?;
                Ok(Reply::AccountAdded { account_id })
            }
            Command::GetGoogleClient => {
                let client = self.accounts.google_client().await?;
                Ok(Reply::GoogleClient {
                    configured: client.is_some(),
                    client_id: client.map(|c| c.client_id),
                })
            }
            Command::SaveGoogleClient { client } => {
                self.accounts.save_google_client(client).await?;
                Ok(Reply::Done)
            }
            Command::DailyStats { from, to } => Ok(Reply::DailyStats(crate::app::daily_stats::daily_stats(&self.storage, from, to).await?)),
            Command::MeetingStatus => Ok(Reply::MeetingStatus(self.accounts.meeting_status().await?)),
            Command::SaveMicrosoftClient { client_id } => {
                self.accounts.save_microsoft_client(&client_id).await?;
                Ok(Reply::Done)
            }
            Command::OpenMeetingUrl { url } => {
                self.accounts.open_meeting_url(&url)?;
                Ok(Reply::Done)
            }
            Command::DisconnectMeeting { provider } => {
                self.accounts.disconnect_meeting(provider).await?;
                Ok(Reply::Done)
            }
            Command::CreateMeeting { provider, account_id, request } => self.create_meeting(provider, account_id, request).await,
            Command::AddGoogleAccount { display_name, email } => {
                let account_id = self.accounts.add_google(display_name, email).await?;
                Ok(Reply::AccountAdded { account_id })
            }
            Command::AccountSettings { account_id } => Ok(Reply::AccountSettings(self.accounts.settings(account_id).await?)),
            Command::RemoveAccount { account_id } => {
                self.accounts.remove(account_id).await?;
                Ok(Reply::Done)
            }
            Command::SyncNow { account_id } => {
                self.accounts.sync_now(account_id).await;
                Ok(Reply::Done)
            }
            Command::SendMessage { draft } => Ok(Reply::MessageQueued { message_id: self.mailer.send(&draft).await? }),
            Command::ListRules => Ok(Reply::Rules(self.rules.list().await?)),
            Command::SaveRule { rule } => Ok(Reply::RuleSaved { rule_id: self.rules.save(rule).await? }),
            Command::DeleteRule { rule_id } => {
                self.rules.delete(rule_id).await?;
                Ok(Reply::Done)
            }
            Command::ImportPst { path, account_id } => {
                let account = match account_id {
                    Some(id) => id,
                    None => self.accounts.local_account().await?,
                };
                Ok(Reply::ImportStarted { job_id: self.pst.start(std::path::PathBuf::from(path), account)? })
            }
            Command::SaveAttachment { message_id, attachment_id, path } => self.save_attachment(message_id, attachment_id, &path).await,
            Command::CancelImport { job_id } => {
                self.pst.cancel(job_id);
                Ok(Reply::Done)
            }
            Command::ResolveShortcut { context, chord } => {
                let now = self.clock.now_ms();
                let action = self.shortcuts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).press(context, &chord, now);
                Ok(Reply::Shortcut(action))
            }
        }
    }

    /// `olr-blob:t{n}` belirteçlerini ekin `data:` URL'siyle değiştirir.
    async fn inline_images(&self, mut html: String, attachments: &[storage_sync::db::account_reads::AttachmentInfo]) -> String {
        use base64::Engine as _;
        use tokio::io::AsyncReadExt as _;
        let mut budget: u64 = MAX_INLINE_TOTAL;
        for (i, attachment) in attachments.iter().enumerate() {
            let token = format!("\"olr-blob:t{i}\"");
            if !html.contains(&token) {
                continue;
            }
            let Some(hash) = attachment.blob else { continue };
            if !attachment.content_type.starts_with("image/") || attachment.size_bytes > MAX_INLINE_IMAGE || attachment.size_bytes > budget {
                continue;
            }
            let Ok(reader) = self.storage.blobs().open_reader(&hash).await else { continue };
            let mut bytes = Vec::new();
            if reader.take(MAX_INLINE_IMAGE + 1).read_to_end(&mut bytes).await.is_err() || bytes.len() as u64 > MAX_INLINE_IMAGE {
                continue;
            }
            budget = budget.saturating_sub(bytes.len() as u64);
            let mime: String = attachment.content_type.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '+' | '-' | '.')).collect();
            let url = format!("\"data:{mime};base64,{}\"", base64::engine::general_purpose::STANDARD.encode(&bytes));
            html = html.replace(&token, &url);
        }
        html
    }

    /// Toplantıyı sağlayıcıda oluşturur, sonra yerel takvime kaydeder (yerel
    /// kayıt başarısız olsa da toplantı bağlantısı döner).
    async fn create_meeting(
        &self,
        provider: mail_protocols::meetings::MeetingProvider,
        account_id: Option<rustlook_core::ids::AccountId>,
        request: mail_protocols::meetings::MeetingRequest,
    ) -> BridgeResult {
        let hint = match account_id {
            Some(account) => store::account_address(&self.storage, account).await.ok(),
            None => None,
        };
        let created = self.accounts.create_meeting(provider, &request, hint.as_deref()).await?;
        let event_id = match self.save_meeting_locally(account_id, &request, &created).await {
            Ok(id) => id,
            Err(error) => {
                tracing::warn!(%error, "toplantı yerel takvime eklenemedi");
                None
            }
        };
        Ok(Reply::MeetingCreated { join_url: created.join_url, web_link: created.web_link, event_id })
    }

    async fn save_meeting_locally(
        &self,
        account_id: Option<rustlook_core::ids::AccountId>,
        request: &mail_protocols::meetings::MeetingRequest,
        created: &mail_protocols::meetings::MeetingCreated,
    ) -> Result<Option<rustlook_core::ids::EventId>, rustlook_core::DomainError> {
        use rustlook_core::model::{AttendeeRole, AttendeeStatus, EventAttendee, EventRecord, EventStatus, EventVisibility, MyResponse, ShowAs};
        // Hesap seçilmediyse ilk hesap; hesabın takvimi yoksa (IMAP/POP
        // hesaplarında sunucu takvimi yok) yerel "Takvim" oluşturulur.
        let account = match account_id {
            Some(account) => Some(account),
            None => self.storage.read().accounts().await?.first().map(|a| a.id),
        };
        let Some(account) = account else { return Ok(None) };
        let calendar = match store::default_calendar(&self.storage, account).await? {
            Some(id) => id,
            None => {
                let id = rustlook_core::ids::CalendarId::new();
                self.storage
                    .writer()
                    .upsert_calendar(rustlook_core::model::NewCalendar {
                        id,
                        account_id: account,
                        remote_id: None,
                        name: "Takvim".into(),
                        color: None,
                        timezone: "UTC".into(),
                        is_default: true,
                        can_edit: true,
                    })
                    .await?;
                id
            }
        };
        let request = request.validated()?;
        let id = rustlook_core::ids::EventId::new();
        let join = &created.join_url;
        let description = match &request.description {
            Some(text) => format!("{text}\n\nToplantıya katıl: {join}"),
            None => format!("Toplantıya katıl: {join}"),
        };
        let record = EventRecord {
            id,
            calendar_id: calendar,
            series_master_id: None,
            remote_id: Some(created.remote_id.clone()),
            ical_uid: created.ical_uid.clone().unwrap_or_else(|| format!("{id}@rustlook")),
            recurrence_id: None,
            summary: request.subject.clone(),
            description: Some(description),
            location: request.location.clone().or_else(|| Some(join.clone())),
            start_utc: request.start,
            end_utc: request.end,
            start_tz: "UTC".into(),
            end_tz: "UTC".into(),
            is_all_day: false,
            rrule: None,
            rdates: Vec::new(),
            exdates: Vec::new(),
            status: EventStatus::Confirmed,
            show_as: ShowAs::Busy,
            visibility: EventVisibility::Public,
            organizer: created.organizer.clone(),
            my_response: MyResponse::Organizer,
            sequence: 0,
            online_meeting_url: Some(join.clone()),
            source_message_id: None,
            ics_blob: None,
            etag: None,
            attendees: request
                .attendees
                .iter()
                .map(|address| EventAttendee {
                    address: address.clone(),
                    display_name: None,
                    role: AttendeeRole::Required,
                    status: AttendeeStatus::NeedsAction,
                    rsvp: true,
                    is_organizer: false,
                })
                .collect(),
            categories: Vec::new(),
        };
        self.calendar.save_event(record).await?;
        Ok(Some(id))
    }

    async fn save_attachment(&self, message_id: MessageId, attachment_id: rustlook_core::ids::AttachmentId, path: &str) -> BridgeResult {
        let attachment = self
            .storage
            .read()
            .attachments(message_id)
            .await?
            .into_iter()
            .find(|a| a.id == attachment_id)
            .ok_or_else(|| BridgeError::new(ErrorCode::NotFound, "ek bulunamadı"))?;
        let hash = attachment.blob.ok_or_else(|| BridgeError::new(ErrorCode::Unavailable, "ek henüz indirilmedi"))?;
        let mut reader = self.storage.blobs().open_reader(&hash).await?;
        let target = std::path::PathBuf::from(path);
        let partial = target.with_extension("olr-partial");
        let mut file = tokio::fs::File::create(&partial).await.map_err(|e| rustlook_core::DomainError::io("ek kaydı", &e))?;
        tokio::io::copy(&mut reader, &mut file).await.map_err(|e| rustlook_core::DomainError::io("ek kaydı", &e))?;
        file.sync_all().await.map_err(|e| rustlook_core::DomainError::io("ek kaydı", &e))?;
        drop(file);
        tokio::fs::rename(&partial, &target).await.map_err(|e| rustlook_core::DomainError::io("ek kaydı", &e))?;
        Ok(Reply::Done)
    }

    /// JSON isteğini yürütür ve JSON yanıt üretir (Tauri `invoke` köprüsü).
    /// Yanıt: `{"ok": true, "data": Reply}` veya `{"ok": false, "error": BridgeError}`.
    pub async fn dispatch_json(&self, request: &str) -> String {
        let result = match serde_json::from_str::<Command>(request) {
            Ok(command) => self.dispatch(command).await,
            Err(e) => Err(BridgeError::new(ErrorCode::Invalid, format!("geçersiz istek: {e}"))),
        };
        let envelope = match result {
            Ok(reply) => serde_json::json!({ "ok": true, "data": reply }),
            Err(error) => serde_json::json!({ "ok": false, "error": error }),
        };
        envelope.to_string()
    }

    fn backup_dto(&self, s: &BackupSchedule) -> BackupScheduleDto {
        BackupScheduleDto {
            enabled: s.enabled,
            interval_hours: s.interval_hours,
            target_dir: s.target_dir.clone(),
            keep_count: s.keep_count,
            last_run_at: s.last_run_at,
            last_status: s.last_status,
            last_error: s.last_error.clone(),
            last_file: s.last_file.clone(),
            next_run_at: BackupScheduler::next_due(s, self.clock.now_ms()),
        }
    }

    async fn open_message(&self, id: MessageId, allow_remote: bool) -> BridgeResult {
        let summary = self.storage.read().message_summary(id).await?;
        let envelope = self
            .storage
            .read()
            .message_envelope(id)
            .await?
            .ok_or_else(|| BridgeError::new(ErrorCode::NotFound, "e-posta bulunamadı"))?;
        let mut attachments = self.storage.read().attachments(id).await?;
        let mut view = MessageView { summary, html: None, text: None, blocked_remote_images: 0, truncated: false, attachments: Vec::new(), recipients: self.storage.read().message_recipients(id).await? };
        if let Some(hash) = envelope.body_html_blob {
            // Satır içi görseller (`cid:`) belirteçle işaretlenir, temizlikten
            // sonra `data:` URL'ye çevrilir (sınırlı boyutta).
            let tokens: std::collections::HashMap<String, String> = attachments
                .iter()
                .enumerate()
                .filter_map(|(i, a)| a.content_id.as_ref().map(|cid| (normalize_cid(cid), format!("t{i}"))))
                .collect();
            let (mut html, truncated) = store::read_blob_text(&self.storage, &hash, MAX_BODY_BYTES).await?;
            // Apple Mail gövdeyi eklerin etrafında parçalara böler: adsız ek
            // HTML parçaları gövdenin devamıdır, ek değildir.
            let mut continuation = Vec::new();
            for (i, attachment) in attachments.iter().enumerate() {
                if attachment.filename.is_none() && attachment.content_type == "text/html" {
                    if let Some(part) = attachment.blob {
                        let (more, _) = store::read_blob_text(&self.storage, &part, MAX_BODY_BYTES).await?;
                        html.push_str(&more);
                    }
                    continuation.push(i);
                }
            }
            let policy = HtmlPolicy { remote_images: if allow_remote { RemoteContent::Allow } else { RemoteContent::Block }, ..HtmlPolicy::default() };
            let sanitized = tokio::task::spawn_blocking(move || {
                let resolver: Arc<dyn security_vault::html::CidResolver> = Arc::new(move |cid: &str| tokens.get(&normalize_cid(cid)).cloned());
                HtmlSanitizer::new(policy).sanitize(&html, resolver)
            })
            .await
            .map_err(|e| BridgeError::new(ErrorCode::Internal, format!("temizleme görevi: {e}")))??;
            view.blocked_remote_images = sanitized.report.blocked_remote_images;
            // Yalnızca gövdede gerçekten gösterilen görseller "satır içi" sayılır;
            // gerisi (kullanılmayan `cid` görselleri dahil) ek listesinde görünür.
            for (i, attachment) in attachments.iter_mut().enumerate() {
                attachment.inline = continuation.contains(&i) || sanitized.html.contains(&format!("\"olr-blob:t{i}\""));
            }
            // Gövdedeki U+FFFD (aracının bozduğu bölünmez boşluk) "�" değil boşluk görünsün.
            view.html = Some(self.inline_images(sanitized.html, &attachments).await.replace('\u{fffd}', "\u{a0}"));
            view.truncated = truncated;
        } else if let Some(hash) = envelope.body_text_blob {
            let (mut text, truncated) = store::read_blob_text(&self.storage, &hash, MAX_BODY_BYTES).await?;
            for attachment in &mut attachments {
                attachment.inline = false;
                if attachment.filename.is_none()
                    && attachment.content_type == "text/plain"
                    && let Some(part) = attachment.blob
                {
                    let (more, _) = store::read_blob_text(&self.storage, &part, MAX_BODY_BYTES).await?;
                    text.push('\n');
                    text.push_str(&more);
                    attachment.inline = true;
                }
            }
            view.text = Some(text.replace('\u{fffd}', "\u{a0}"));
            view.truncated = truncated;
        }
        view.attachments = attachments;
        Ok(Reply::Message(Box::new(view)))
    }

    async fn search(
        &self,
        query: String,
        accounts: Vec<rustlook_core::ids::AccountId>,
        folders: Vec<FolderId>,
        offset: usize,
        limit: u32,
    ) -> BridgeResult {
        let engine = self.search.as_ref().ok_or_else(|| BridgeError::new(ErrorCode::Unavailable, "arama dizini açık değil"))?;
        let accounts = if accounts.is_empty() { self.storage.read().accounts().await?.into_iter().map(|a| a.id).collect() } else { accounts };
        let request = search_engine::SearchRequest {
            folders,
            query,
            accounts,
            // Posta listesi gibi en yeniden eskiye (liste başlığı "Tarihe göre ↓").
            sort: Some(search_engine::SortOrder::NewestFirst),
            offset,
            limit: usize::try_from(limit.clamp(1, 500)).unwrap_or(100),
            context: search_engine::QueryContext { now_ms: self.clock.now_ms(), utc_offset_minutes: 180 },
        };
        let page = engine.search(request).await?;
        let mut items = Vec::with_capacity(page.hits.len());
        for hit in &page.hits {
            match self.storage.read().message_summary(hit.message_id).await {
                Ok(summary) => items.push(summary),
                // Dizin henüz silinmeyi görmediyse sonuç atlanır.
                Err(rustlook_core::DomainError::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Reply::SearchResults { items, has_more: page.has_more })
    }
}
