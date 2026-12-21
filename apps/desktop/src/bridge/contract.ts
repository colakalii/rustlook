// ui-bridge/src/bridge/contract.rs ile birebir. Rust tarafı değişirse burası da değişir.

export type Uuid = string;
export type ShowAs = "free" | "tentative" | "busy" | "oof" | "working_elsewhere";
export type FolderRole = "inbox" | "sent" | "drafts" | "outbox" | "trash" | "junk" | "archive" | "all" | "custom";
export type AccountKind = "imap_smtp" | "pop3_smtp" | "graph" | "ews";
export type ShortcutContext = "global" | "message_list" | "reader" | "calendar" | "compose";
export type ShortcutAction =
  | "new_message" | "reply" | "reply_all" | "forward" | "delete" | "mark_read" | "mark_unread" | "toggle_flag"
  | "sync_now" | "focus_search" | "go_mail" | "go_calendar" | "go_contacts" | "go_tasks" | "go_inbox"
  | "next_item" | "previous_item" | "open_item" | "send" | "today" | "new_appointment";

export interface AccountSummary { id: Uuid; kind: AccountKind; display_name: string; email_address: string }
export interface FolderView {
  id: Uuid; account_id: Uuid; parent_id: Uuid | null; name: string; role: FolderRole;
  unread: number; total: number; is_remote: boolean;
}
export interface EmailAddress { name: string | null; address: string }
export interface MessageSummary {
  id: Uuid; account_id: Uuid; folder_id: Uuid; thread_id: Uuid; subject: string; snippet: string;
  from: EmailAddress | null; received_at: number;
  flags: { read: boolean; flagged: boolean; answered: boolean; forwarded: boolean; draft: boolean };
  has_attachments: boolean; importance: "low" | "normal" | "high"; has_pending_changes: boolean;
}
export interface CursorPage<T> { items: T[]; next: string | null }
export interface AttachmentInfo {
  id: Uuid; filename: string | null; content_type: string; content_id: string | null; inline: boolean; size_bytes: number;
}
export interface MessageView {
  summary: MessageSummary; html: string | null; text: string | null; blocked_remote_images: number; truncated: boolean;
  attachments: AttachmentInfo[];
  recipients: { from: EmailAddress[]; reply_to: EmailAddress[]; to: EmailAddress[]; cc: EmailAddress[] };
}
export type Security = "tls" | "start_tls" | "plain";
export interface Endpoint { host: string; port: number; security: Security }
export interface Pop3Policy { leave_on_server: boolean; delete_after_days: number | null }
export interface AccountDraft {
  kind: "imap_smtp" | "pop3_smtp"; display_name: string; email_address: string; username: string;
  incoming: Endpoint; smtp: Endpoint; pop3: Pop3Policy; pop3_since?: number | null;
}
export interface MailServerSettings {
  incoming: Endpoint | null; smtp: Endpoint | null; username: string; pop3: Pop3Policy; local_only: boolean;
  oauth?: string | null; pop3_since?: number | null;
}
export interface GoogleClient { client_id: string; client_secret: string }
export interface DailyCounts { account_id: Uuid | null; total: number; read: number; unread: number; unanswered: number; answered: number; bulk: number; deleted: number }
export interface DailyItem { message_id: Uuid; account_id: Uuid; subject: string; from: string; received_at: number; is_read: boolean; answered: boolean }
export interface DailyStats { from: number; to: number; total: DailyCounts; accounts: DailyCounts[]; unread_items: DailyItem[]; unanswered_items: DailyItem[] }
export type MeetingProvider = "google_meet" | "teams";
export interface MeetingRequest { subject: string; start: number; end: number; attendees: string[]; description?: string | null; location?: string | null }
export interface MeetingProviderStatus { available: boolean; connected: boolean }
export interface MeetingStatus { google: MeetingProviderStatus; teams: MeetingProviderStatus; microsoft_client_id: string | null }
export interface MeetingCreated { join_url: string; web_link: string | null; event_id: Uuid | null }
export interface SyncProgressView { account_id: Uuid; folder: string; done: number; total: number; remaining: number }
export type AccountState = "connecting" | "syncing" | "idle" | "offline" | "auth_required" | "local" | "unsupported" | "stopped";
export interface AccountStatus { account_id: Uuid; state: AccountState; detail: string | null }
export interface ComposeDraft {
  account_id: Uuid; to: string[]; cc: string[]; bcc: string[]; subject: string; body_text: string; body_html?: string | null;
  reply_to?: Uuid | null; forward_of?: Uuid | null; attachments: string[];
}
export interface ConditionDto { field: string; operator: string; value: string | null; negate: boolean }
export type ActionDto =
  | { type: "move_to_folder"; folder_id: Uuid } | { type: "copy_to_folder"; folder_id: Uuid } | { type: "delete" }
  | { type: "mark_read" } | { type: "flag" } | { type: "forward_to"; addresses: string[] } | { type: "auto_reply"; body: string }
  | { type: "notify"; text: string | null };
export interface RuleDto {
  id?: Uuid | null; account_id?: Uuid | null; name: string; outgoing?: boolean; enabled: boolean; match_any: boolean; stop_processing: boolean;
  priority: number; conditions: ConditionDto[]; actions: ActionDto[];
}
export interface BackupScheduleDto {
  enabled: boolean; interval_hours: number; target_dir: string; keep_count: number;
  last_run_at?: number | null; last_status?: "ok" | "failed" | null; last_error?: string | null; last_file?: string | null; next_run_at?: number | null;
}
export interface ImportProgressView {
  job_id: number; file_name: string; processed: number; known_total: number; finished: boolean; error: string | null; summary: string | null;
}
export interface CalendarView { id: Uuid; account_id: Uuid; name: string; color: string | null }
export interface OccurrenceView {
  calendar_id: Uuid; event_id: Uuid; start: number; end: number; summary: string;
  location: string | null; all_day: boolean; show_as: ShowAs;
}
export interface AvailabilityView { address: string; busy: [number, number, ShowAs][]; unknown: string | null }
export interface FlagChange { read?: boolean; flagged?: boolean }
export interface FollowUpView { due_at: number | null; reminder_at: number | null; completed: boolean }
export interface FollowUpItem { message: MessageSummary; due_at: number | null }
export interface ReminderView { reminder_id: Uuid; title: string; due_at: number | null; message_id: Uuid | null; location: string | null }
export type InvitationResponse = "accept" | "tentative" | "decline";

/** Bilgisayarda bulunan Outlook otomatik tamamlama dosyası. */
export interface AutocompleteSource { path: string; kind: "roamcache" | "nk2"; entries: number; modified_at: number | null }

export type Command =
  | { cmd: "list_accounts" }
  | { cmd: "list_folders"; args: { account_id: Uuid } }
  | { cmd: "list_messages"; args: { folder_id: Uuid; cursor?: string | null; limit?: number } }
  | { cmd: "open_message"; args: { message_id: Uuid; allow_remote_images?: boolean } }
  | { cmd: "set_flags"; args: { message_ids: Uuid[]; change: FlagChange } }
  | { cmd: "mark_folder_read"; args: { folder_id: Uuid } }
  | { cmd: "scan_outlook_autocomplete" }
  | { cmd: "inspect_outlook_autocomplete"; args: { path: string } }
  | { cmd: "import_outlook_autocomplete"; args: { path: string; account_id: Uuid } }
  | { cmd: "suggest_recipients"; args: { account_id?: Uuid | null; query: string; limit?: number } }
  | { cmd: "move_messages"; args: { message_ids: Uuid[]; folder_id: Uuid } }
  | { cmd: "search"; args: { query: string; account_ids?: Uuid[]; folder_ids?: Uuid[]; offset?: number; limit?: number } }
  | { cmd: "list_calendars" }
  | { cmd: "calendar_range"; args: { calendar_ids?: Uuid[]; from: number; to: number } }
  | { cmd: "respond_invitation"; args: { event_id: Uuid; response: InvitationResponse; comment?: string | null } }
  | { cmd: "find_availability"; args: { account_id: Uuid; attendees: string[]; from: number; to: number } }
  | { cmd: "resolve_shortcut"; args: { context: ShortcutContext; chord: string } }
  | { cmd: "get_backup_schedule" }
  | { cmd: "save_backup_schedule"; args: { schedule: BackupScheduleDto; passphrase?: string | null } }
  | { cmd: "run_backup_now" }
  | { cmd: "account_statuses" }
  | { cmd: "test_account"; args: { draft: AccountDraft; password: string } }
  | { cmd: "add_account"; args: { draft: AccountDraft; password: string } }
  | { cmd: "get_google_client" }
  | { cmd: "save_google_client"; args: { client: GoogleClient } }
  | { cmd: "add_google_account"; args: { display_name: string; email: string } }
  | { cmd: "daily_stats"; args: { from: number; to: number } }
  | { cmd: "meeting_status" }
  | { cmd: "save_microsoft_client"; args: { client_id: string } }
  | { cmd: "open_meeting_url"; args: { url: string } }
  | { cmd: "disconnect_meeting"; args: { provider: MeetingProvider } }
  | { cmd: "create_meeting"; args: { provider: MeetingProvider; account_id?: Uuid | null; request: MeetingRequest } }
  | { cmd: "account_settings"; args: { account_id: Uuid } }
  | { cmd: "remove_account"; args: { account_id: Uuid } }
  | { cmd: "sync_now"; args: { account_id?: Uuid | null } }
  | { cmd: "send_message"; args: { draft: ComposeDraft } }
  | { cmd: "list_rules" }
  | { cmd: "save_rule"; args: { rule: RuleDto } }
  | { cmd: "delete_rule"; args: { rule_id: Uuid } }
  | { cmd: "import_pst"; args: { path: string; account_id?: Uuid | null } }
  | { cmd: "cancel_import"; args: { job_id: number } }
  | { cmd: "save_attachment"; args: { message_id: Uuid; attachment_id: Uuid; path: string } }
  | { cmd: "create_folder"; args: { account_id: Uuid; parent_id?: Uuid | null; name: string } }
  | { cmd: "rename_folder"; args: { folder_id: Uuid; name: string } }
  | { cmd: "delete_folder"; args: { folder_id: Uuid } }
  | { cmd: "get_follow_up"; args: { message_id: Uuid } }
  | { cmd: "set_follow_up"; args: { message_id: Uuid; due_at: number | null; reminder_at: number | null } }
  | { cmd: "complete_follow_up"; args: { message_ids: Uuid[] } }
  | { cmd: "clear_follow_up"; args: { message_ids: Uuid[] } }
  | { cmd: "list_follow_ups" }
  | { cmd: "reminder_info"; args: { reminder_id: Uuid } }
  | { cmd: "snooze_reminder"; args: { reminder_id: Uuid; minutes: number } }
  | { cmd: "dismiss_reminder"; args: { reminder_id: Uuid } };

// Komut → yanıt verisi eşlemesi (tip güvenliği için).
export interface ReplyFor {
  list_accounts: AccountSummary[];
  list_folders: FolderView[];
  list_messages: CursorPage<MessageSummary>;
  open_message: MessageView;
  set_flags: null;
  mark_folder_read: number;
  scan_outlook_autocomplete: AutocompleteSource[];
  inspect_outlook_autocomplete: AutocompleteSource[];
  import_outlook_autocomplete: number;
  suggest_recipients: { name: string | null; address: string }[];
  move_messages: null;
  search: { items: MessageSummary[]; has_more: boolean };
  list_calendars: CalendarView[];
  calendar_range: OccurrenceView[];
  respond_invitation: { message_id: Uuid; removed_from_calendar: boolean };
  find_availability: AvailabilityView[];
  resolve_shortcut: ShortcutAction | null;
  get_backup_schedule: BackupScheduleDto | null;
  save_backup_schedule: null;
  run_backup_now: { path: string };
  account_statuses: AccountStatus[];
  test_account: null;
  add_account: { account_id: Uuid };
  get_google_client: { client_id: string | null; configured: boolean };
  save_google_client: null;
  add_google_account: { account_id: Uuid };
  daily_stats: DailyStats;
  meeting_status: MeetingStatus;
  save_microsoft_client: null;
  open_meeting_url: null;
  disconnect_meeting: null;
  create_meeting: MeetingCreated;
  account_settings: MailServerSettings | null;
  remove_account: null;
  sync_now: null;
  send_message: { message_id: Uuid };
  list_rules: RuleDto[];
  save_rule: { rule_id: Uuid };
  delete_rule: null;
  import_pst: { job_id: number };
  cancel_import: null;
  save_attachment: null;
  create_folder: { folder_id: Uuid };
  rename_folder: null;
  delete_folder: null;
  get_follow_up: FollowUpView | null;
  set_follow_up: FollowUpView | null;
  complete_follow_up: null;
  clear_follow_up: null;
  list_follow_ups: FollowUpItem[];
  reminder_info: ReminderView | null;
  snooze_reminder: null;
  dismiss_reminder: null;
}

export type ErrorCode = "invalid" | "not_found" | "auth_required" | "network" | "unavailable" | "internal";
export interface BridgeError { code: ErrorCode; message: string }
export type Envelope = { ok: true; data: { kind: string; data?: unknown } } | { ok: false; error: BridgeError };

export type SystemEvent =
  | { type: "folder_changed"; folder_id: Uuid; inserted: Uuid[]; updated: Uuid[]; removed: Uuid[] }
  | { type: "folder_tree_changed"; account_id: Uuid }
  | { type: "messages_ingested"; account_id: Uuid; message_ids: Uuid[] }
  | { type: "calendar_changed"; calendar_id: Uuid; event_ids: Uuid[] }
  | { type: "reminder_fired"; reminder_id: Uuid; target: { kind: "event" | "task"; id: Uuid }; occurrence_start: number | null }
  | { type: string; [key: string]: unknown };

export type UiEvent =
  | { event: "changed"; data: SystemEvent }
  | { event: "resync" }
  | { event: "account_status"; data: AccountStatus }
  | { event: "import_progress"; data: ImportProgressView }
  | { event: "sync_progress"; data: SyncProgressView }
  | { event: "notification"; data: { message_id: Uuid; title: string; body: string } };
