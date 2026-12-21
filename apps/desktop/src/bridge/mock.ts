// Demo arka ucu: ui-bridge sözleşmesini tarayıcıda uygular (Tauri gerekmez).
// Veriler sabit tohumla üretilir; sanal kaydırmayı göstermek için Gelen
// Kutusu'nda 20.000 ileti vardır. Yanıt ve olay biçimi Rust tarafıyla aynıdır.

import type {
  FollowUpView, ReminderView,
  AccountStatus, AccountSummary, BackupScheduleDto, CalendarView, Command, Envelope, FolderView, MessageSummary, MessageView, OccurrenceView,
  RuleDto, ShortcutAction, ShortcutContext, UiEvent,
} from "./contract";

const HOUR = 3_600_000;
const DAY = 24 * HOUR;

function rng(seed: number) {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const uuid = (n: number, tag: number) => `0190${tag.toString(16).padStart(4, "0")}-0000-7000-8000-${n.toString(16).padStart(12, "0")}`;

const accounts: AccountSummary[] = [
  { id: uuid(1, 1), kind: "imap_smtp", display_name: "Şirket", email_address: "deniz@firma.com.tr" },
  { id: uuid(2, 1), kind: "pop3_smtp", display_name: "Kişisel", email_address: "deniz@ornek.com" },
];

const folderDefs: [number, string, FolderView["role"], string | null][] = [
  [1, "Gelen Kutusu", "inbox", null],
  [2, "Taslaklar", "drafts", null],
  [3, "Gönderilmiş Öğeler", "sent", null],
  [4, "Arşiv", "archive", null],
  [5, "Projeler", "custom", null],
  [6, "Bütçe 2027", "custom", "Projeler"],
  [7, "Silinmiş Öğeler", "trash", null],
  [8, "PST: Arşiv 2019", "custom", null],
];

const senders: [string, string][] = [
  ["Ayşe Yılmaz", "ayse.yilmaz@firma.com.tr"], ["Mehmet Kaya", "mehmet@tedarikci.com"], ["Zeynep Demir", "zeynep@firma.com.tr"],
  ["Muhasebe", "muhasebe@firma.com.tr"], ["Can Öztürk", "can.ozturk@musteri.com"], ["GitHub", "noreply@github.com"],
  ["Elif Şahin", "elif@firma.com.tr"], ["Banka", "bilgi@banka.com.tr"], ["Burak Arslan", "burak@ajans.com"],
];
const subjects = [
  "Haftalık durum toplantısı notları", "Fatura #{n} onay bekliyor", "Re: Teklif revizyonu", "Sözleşme taslağı ekte",
  "Bütçe 2027 — son rakamlar", "Sunucu bakım duyurusu", "İLT: Müşteri geri bildirimi", "Yarın öğle yemeği?",
  "Pull request #{n} birleştirildi", "Hesap özetiniz hazır", "Proje zaman çizelgesi güncellendi", "Toplantı daveti: Planlama",
];
const snippets = [
  "Merhaba, ekteki dosyayı inceleyip dönüş yapabilir misiniz? Cuma gününe kadar onay gerekiyor.",
  "Geçen haftaki görüşmemize istinaden güncel fiyat listesini paylaşıyorum.",
  "Toplantıda konuşulan maddeler ve sorumluların listesi aşağıdadır.",
  "Sistem bakımı nedeniyle cumartesi 02:00–04:00 arası erişim olmayacaktır.",
];

interface Stored extends MessageSummary { remoteImages: number }

const now = Date.now();
const folders = new Map<string, FolderView[]>();
const messages = new Map<string, Stored[]>();

for (const [ai, account] of accounts.entries()) {
  const list: FolderView[] = [];
  const byName = new Map<string, string>();
  for (const [n, name, role, parent] of folderDefs) {
    if (ai === 1 && n > 4) continue;
    const id = uuid(n, 0x100 + ai);
    byName.set(name, id);
    list.push({
      id, account_id: account.id, parent_id: parent ? byName.get(parent) ?? null : null, name, role,
      unread: 0, total: 0, is_remote: !name.startsWith("PST"),
    });
  }
  folders.set(account.id, list);
  for (const folder of list) {
    const count = folder.role === "inbox" ? (ai === 0 ? 20_000 : 340) : folder.role === "trash" ? 12 : folder.role === "drafts" ? 3 : 180;
    const random = rng(folder.id.length * 7919 + count + ai);
    const items: Stored[] = [];
    let at = now - 20 * 60_000;
    for (let i = 0; i < count; i++) {
      at -= Math.floor(random() * 3 * HOUR) + 60_000;
      const [name, address] = senders[Math.floor(random() * senders.length)]!;
      const subject = subjects[Math.floor(random() * subjects.length)]!.replace("{n}", String(1000 + i));
      const read = i > 6 && random() > 0.12;
      items.push({
        id: uuid(i + 1, 0x200 + list.indexOf(folder) + ai * 16), account_id: account.id, folder_id: folder.id,
        thread_id: uuid(i + 1, 0x300), subject, snippet: snippets[Math.floor(random() * snippets.length)]!,
        from: { name, address }, received_at: at,
        flags: { read, flagged: random() > 0.94, answered: random() > 0.8, forwarded: false, draft: folder.role === "drafts" },
        has_attachments: random() > 0.75, importance: random() > 0.95 ? "high" : "normal", has_pending_changes: false,
        remoteImages: random() > 0.6 ? 1 + Math.floor(random() * 3) : 0,
      });
    }
    messages.set(folder.id, items);
  }
}

function recount(folder: FolderView) {
  const items = messages.get(folder.id) ?? [];
  folder.total = items.length;
  folder.unread = items.reduce((n, m) => n + (m.flags.read ? 0 : 1), 0);
}
for (const list of folders.values()) list.forEach(recount);

function findMessage(id: string): Stored | undefined {
  for (const items of messages.values()) {
    const found = items.find((m) => m.id === id);
    if (found) return found;
  }
  return undefined;
}

const escapeHtml = (s: string) => s.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

function body(m: Stored, allowRemote: boolean): MessageView {
  const images = Array.from({ length: m.remoteImages }, (_, i) =>
    allowRemote
      ? `<div class="olr-m-banner" style="background:#e8eef7;border-radius:6px;padding:18px;margin:12px 0;color:#36507a">Harici görsel ${i + 1} (izin verildi)</div>`
      : "",
  ).join("");
  // ui-bridge HtmlSanitizer çıktısının biçimi: kapsam sınıfıyla sarılmış, betiksiz.
  const html = `<div class="olr-mail"><style>.olr-mail p{margin:0 0 12px}.olr-mail table{border-collapse:collapse}.olr-mail td{border:1px solid #d5dae1;padding:6px 10px}</style>
<p>Merhaba Deniz,</p><p>${escapeHtml(m.snippet)}</p>${images}
<table><tr><td>Kalem</td><td>Tutar</td></tr><tr><td>Lisans</td><td>12.400 TL</td></tr><tr><td>Destek</td><td>3.150 TL</td></tr></table>
<p style="margin-top:16px">Saygılarımla,<br>${escapeHtml(m.from?.name ?? "")}</p>
<p><a href="https://ornek.com/rapor">Raporu görüntüle</a></p></div>`;
  const attachments = m.has_attachments
    ? [{ id: uuid(1, 0x700), filename: "Fiyat listesi 2027.xlsx", content_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", content_id: null, inline: false, size_bytes: 48_213 },
       { id: uuid(2, 0x700), filename: "Sözleşme taslağı.pdf", content_type: "application/pdf", content_id: null, inline: false, size_bytes: 312_904 }]
    : [];
  return { summary: m, html, text: null, blocked_remote_images: allowRemote ? 0 : m.remoteImages, truncated: false, attachments,
    recipients: { from: m.from ? [m.from] : [], reply_to: [], to: [{ name: "Deniz Kaya", address: "deniz@firma.com.tr" }], cc: m.has_attachments ? [{ name: "Zeynep Demir", address: "zeynep@firma.com.tr" }] : [] } };
}

const calendars: CalendarView[] = [
  { id: uuid(1, 0x400), account_id: accounts[0]!.id, name: "Takvim", color: "#2f6fd0" },
  { id: uuid(2, 0x400), account_id: accounts[0]!.id, name: "PST: Arşiv 2019", color: "#2f8f5b" },
];

function startOfWeek(t: number) {
  const d = new Date(t);
  d.setHours(0, 0, 0, 0);
  d.setDate(d.getDate() - ((d.getDay() + 6) % 7));
  return d.getTime();
}

let occurrences: OccurrenceView[] = (() => {
  const out: OccurrenceView[] = [];
  const random = rng(42);
  for (let week = -2; week <= 3; week++) {
    const monday = startOfWeek(now) + week * 7 * DAY;
    for (let day = 0; day < 5; day++) {
      const base = monday + day * DAY;
      out.push({ calendar_id: calendars[0]!.id, event_id: uuid(week * 100 + day + 500, 0x500), start: base + 9.5 * HOUR, end: base + 9.75 * HOUR, summary: "Günlük kısa toplantı", location: "Teams", all_day: false, show_as: "busy" });
      if (random() > 0.4) {
        const h = 11 + Math.floor(random() * 5);
        out.push({ calendar_id: calendars[0]!.id, event_id: uuid(week * 100 + day + 600, 0x500), start: base + h * HOUR, end: base + (h + 1.5) * HOUR, summary: ["Müşteri görüşmesi", "Bütçe incelemesi", "Tasarım değerlendirmesi", "1:1 Zeynep"][Math.floor(random() * 4)]!, location: random() > 0.5 ? "Toplantı Odası 3" : null, all_day: false, show_as: "busy" });
        out.push({ calendar_id: calendars[1]!.id, event_id: uuid(week * 100 + day + 700, 0x500), start: base + (h + 0.5) * HOUR, end: base + (h + 1) * HOUR, summary: "Eski seri (PST)", location: null, all_day: false, show_as: "tentative" });
      }
    }
    out.push({ calendar_id: calendars[0]!.id, event_id: uuid(week + 800, 0x500), start: monday + 2 * DAY, end: monday + 3 * DAY, summary: "Fuar — İstanbul", location: "Lütfi Kırdar", all_day: true, show_as: "oof" });
  }
  const thursday = startOfWeek(now) + 3 * DAY;
  out.push({ calendar_id: calendars[0]!.id, event_id: "invite", start: thursday + 14 * HOUR, end: thursday + 15 * HOUR, summary: "Davet: Planlama 2027 (yanıt bekliyor)", location: "Teams", all_day: false, show_as: "tentative" });
  return out;
})();

const SHORTCUTS: [ShortcutContext, string, ShortcutAction][] = [
  ["global", "ctrl+n", "new_message"], ["global", "f9", "sync_now"], ["global", "ctrl+e", "focus_search"],
  ["global", "ctrl+1", "go_mail"], ["global", "ctrl+2", "go_calendar"], ["global", "g i", "go_inbox"],
  ["message_list", "ctrl+r", "reply"], ["message_list", "ctrl+shift+r", "reply_all"], ["message_list", "ctrl+f", "forward"],
  ["message_list", "delete", "delete"], ["message_list", "ctrl+q", "mark_read"], ["message_list", "ctrl+u", "mark_unread"],
  ["message_list", "insert", "toggle_flag"], ["message_list", "arrowdown", "next_item"], ["message_list", "arrowup", "previous_item"],
  ["calendar", "alt+h", "today"], ["calendar", "ctrl+n", "new_appointment"],
];
let pendingChord: { key: string; at: number } | null = null;

function resolveShortcut(context: ShortcutContext, chord: string): ShortcutAction | null {
  const key = chord.toLowerCase().replace(/\s+/g, "");
  const find = (k: string) =>
    SHORTCUTS.find(([c, keys]) => c === context && keys === k)?.[2] ?? SHORTCUTS.find(([c, keys]) => c === "global" && keys === k)?.[2] ?? null;
  if (pendingChord && Date.now() - pendingChord.at < 1500) {
    const combined = find(`${pendingChord.key} ${key}`);
    pendingChord = null;
    if (combined) return combined;
  }
  const direct = find(key);
  if (direct) return direct;
  if (SHORTCUTS.some(([, keys]) => keys.startsWith(`${key} `))) pendingChord = { key, at: Date.now() };
  return null;
}

const listeners = new Set<(e: UiEvent) => void>();
const emit = (e: UiEvent) => queueMicrotask(() => listeners.forEach((l) => l(e)));

const statuses = new Map<string, AccountStatus>(accounts.map((a) => [a.id, { account_id: a.id, state: "idle", detail: null }]));
let rules: RuleDto[] = [
  { id: uuid(1, 0x800), account_id: null, name: "Faturalar → Muhasebe", enabled: true, match_any: false, stop_processing: false, priority: 0,
    conditions: [{ field: "subject", operator: "contains", value: "fatura", negate: false }],
    actions: [{ type: "move_to_folder", folder_id: uuid(4, 0x100) }, { type: "mark_read" }] },
  { id: uuid(2, 0x800), account_id: null, name: "GitHub bildirimleri", enabled: false, match_any: false, stop_processing: true, priority: 1,
    conditions: [{ field: "from", operator: "contains", value: "github.com", negate: false }],
    actions: [{ type: "move_to_folder", folder_id: uuid(5, 0x100) }] },
];
let backup: BackupScheduleDto | null = null;
let nextId = 50_000;
let jobs = 0;

let googleClient: string | null = null;
let microsoftClient: string | null = null;
const meetingConnected = { google_meet: false, teams: false };
let backupPass = false;

/** Gönder/Al ilerlemesini taklit eder (ilerleme panelinde görünsün). */
function simulateProgress(accountId: string) {
  const plan: [string, number][] = [["Gelen Kutusu", 120], ["[Gmail]/Tüm Postalar", 1850], ["Gönderilmiş Öğeler", 64]];
  let step = 0;
  for (const [folder, total] of plan) {
    for (let done = 0; done <= total; done += Math.max(1, Math.round(total / 6))) {
      const d = Math.min(done, total);
      setTimeout(() => emit({ event: "sync_progress", data: { account_id: accountId, folder, done: d, total, remaining: folder.includes("Tüm") ? 4200 : 0 } }), 150 * step++);
    }
    setTimeout(() => emit({ event: "sync_progress", data: { account_id: accountId, folder, done: total, total, remaining: folder.includes("Tüm") ? 4200 : 0 } }), 150 * step++);
  }
}

function fail(code: string, message: string): never {
  throw { code, message };
}

function folderOf(accountId: string, role: FolderView["role"]) {
  return (folders.get(accountId) ?? []).find((f) => f.role === role);
}

function encodeCursor(m: MessageSummary) {
  return `v1.${m.received_at}.${m.id.replace(/-/g, "")}`;
}

// Takip (bayrak + son tarih + anımsatıcı) ve çalan anımsatıcılar.
const followUps = new Map<string, FollowUpView>();
const reminders = new Map<string, ReminderView>();
let reminderSeq = 0;

function flagMessage(id: string, flagged: boolean) {
  const m = findMessage(id);
  if (!m) return;
  m.flags.flagged = flagged;
  emit({ event: "changed", data: { type: "folder_changed", folder_id: m.folder_id, inserted: [], updated: [id], removed: [] } });
}

function scheduleReminder(id: string, view: FollowUpView) {
  if (!view.reminder_at) return;
  const m = findMessage(id);
  const reminderId = uuid(++reminderSeq, 0x900);
  reminders.set(reminderId, { reminder_id: reminderId, title: m?.subject ?? "Takip", due_at: view.due_at, message_id: id, location: null });
  // Demo: anımsatıcı birkaç saniye sonra çalar.
  setTimeout(() => {
    if (followUps.get(id)?.reminder_at !== view.reminder_at) return;
    emit({ event: "changed", data: { type: "reminder_fired", reminder_id: reminderId, target: { kind: "task", id }, occurrence_start: view.due_at } });
  }, 4000);
}

function dispatch(command: Command): unknown {
  switch (command.cmd) {
    case "list_accounts":
      return { kind: "accounts", data: accounts };
    case "list_folders":
      return { kind: "folders", data: folders.get(command.args.account_id) ?? [] };
    case "list_messages": {
      const items = messages.get(command.args.folder_id) ?? [];
      const limit = Math.min(command.args.limit ?? 100, 500);
      let start = 0;
      if (command.args.cursor) {
        const match = /^v1\.(-?\d+)\.([0-9a-f]{32})$/.exec(command.args.cursor);
        if (!match) throw { code: "invalid", message: "geçersiz sayfa imleci" };
        start = items.findIndex((m) => encodeCursor(m) === command.args.cursor) + 1;
      }
      const page = items.slice(start, start + limit);
      const last = page[page.length - 1];
      return { kind: "messages", data: { items: page, next: start + limit < items.length && last ? encodeCursor(last) : null } };
    }
    case "open_message": {
      const m = findMessage(command.args.message_id);
      if (!m) throw { code: "not_found", message: "e-posta bulunamadı" };
      return { kind: "message", data: body(m, command.args.allow_remote_images ?? false) };
    }
    case "set_flags": {
      const touched = new Map<string, string[]>();
      for (const id of command.args.message_ids) {
        const m = findMessage(id);
        if (!m) continue;
        if (command.args.change.read !== undefined) m.flags.read = command.args.change.read;
        if (command.args.change.flagged !== undefined) m.flags.flagged = command.args.change.flagged;
        if (command.args.change.flagged === false) followUps.delete(id);
        touched.set(m.folder_id, [...(touched.get(m.folder_id) ?? []), id]);
      }
      for (const [folderId, ids] of touched) {
        for (const list of folders.values()) list.filter((f) => f.id === folderId).forEach(recount);
        emit({ event: "changed", data: { type: "folder_changed", folder_id: folderId, inserted: [], updated: ids, removed: [] } });
      }
      return { kind: "done" };
    }
    case "inspect_outlook_autocomplete":
      return { kind: "autocomplete_sources", data: [{ path: command.args.path, kind: "roamcache", entries: 42, modified_at: Date.now() }] };
    case "scan_outlook_autocomplete":
      return { kind: "autocomplete_sources", data: [] };
    case "import_outlook_autocomplete":
      return { kind: "count", data: 0 };
    case "suggest_recipients": {
      const q = command.args.query.toLowerCase();
      const people = [{ name: "Deniz Kaya", address: "deniz@firma.com.tr" }, { name: "Zeynep Demir", address: "zeynep@firma.com.tr" }];
      return { kind: "recipients", data: q ? people.filter((p) => p.address.startsWith(q) || p.name.toLowerCase().includes(q)) : [] };
    }
    case "mark_folder_read": {
      const list = messages.get(command.args.folder_id) ?? [];
      const ids = list.filter((m) => !m.flags.read).map((m) => m.id);
      for (const m of list) m.flags.read = true;
      const folder = [...folders.values()].flat().find((f) => f.id === command.args.folder_id);
      if (folder) recount(folder);
      emit({ event: "changed", data: { type: "folder_changed", folder_id: command.args.folder_id, inserted: [], updated: ids, removed: [] } });
      return { kind: "count", data: ids.length };
    }
    case "move_messages": {
      for (const id of command.args.message_ids) {
        const m = findMessage(id);
        if (!m) continue;
        const from = m.folder_id;
        messages.set(from, (messages.get(from) ?? []).filter((x) => x.id !== id));
        m.folder_id = command.args.folder_id;
        messages.set(m.folder_id, [m, ...(messages.get(m.folder_id) ?? [])].sort((a, b) => b.received_at - a.received_at));
        for (const list of folders.values()) list.forEach(recount);
        emit({ event: "changed", data: { type: "folder_changed", folder_id: from, inserted: [], updated: [], removed: [id] } });
        emit({ event: "changed", data: { type: "folder_changed", folder_id: m.folder_id, inserted: [id], updated: [], removed: [] } });
      }
      return { kind: "done" };
    }
    case "search": {
      const words = command.args.query.toLocaleLowerCase("tr").split(/\s+/).filter(Boolean);
      const text = words.filter((w) => !/^(is|has):/.test(w)).join(" ");
      const all = [...messages.values()].flat().filter((m) =>
        (!words.includes("is:unread") || !m.flags.read) && (!words.includes("has:attachment") || m.has_attachments)
        && `${m.subject} ${m.snippet} ${m.from?.name}`.toLocaleLowerCase("tr").includes(text));
      const offset = command.args.offset ?? 0;
      const limit = command.args.limit ?? 100;
      return { kind: "search_results", data: { items: all.slice(offset, offset + limit), has_more: all.length > offset + limit } };
    }
    case "list_calendars":
      return { kind: "calendars", data: calendars };
    case "calendar_range": {
      const { from, to } = command.args;
      return { kind: "occurrences", data: occurrences.filter((o) => o.end > from && o.start < to) };
    }
    case "respond_invitation": {
      const removed = command.args.response === "decline";
      occurrences = occurrences.flatMap((o) =>
        o.event_id !== command.args.event_id ? [o] : removed ? [] : [{ ...o, summary: o.summary.replace(" (yanıt bekliyor)", ""), show_as: command.args.response === "accept" ? "busy" : "tentative" }],
      );
      emit({ event: "changed", data: { type: "calendar_changed", calendar_id: calendars[0]!.id, event_ids: [command.args.event_id] } });
      return { kind: "invitation_sent", data: { message_id: uuid(9999, 0x600), removed_from_calendar: removed } };
    }
    case "find_availability":
      return { kind: "availability", data: command.args.attendees.map((address) => ({ address, busy: [], unknown: "demo" })) };
    case "resolve_shortcut":
      return { kind: "shortcut", data: resolveShortcut(command.args.context, command.args.chord) };
    case "account_statuses":
      return { kind: "account_statuses", data: [...statuses.values()] };
    case "test_account":
    case "add_account": {
      const { draft } = command.args;
      if (!draft.incoming.host || !draft.smtp.host) fail("invalid", "Gelen posta sunucusu ve portu gerekli");
      if (command.args.password.length < 3) fail("auth_required", "IMAP oturum açma reddedildi: kullanıcı adı veya parola hatalı");
      if (command.cmd === "test_account") return { kind: "done" };
      const id = uuid(++nextId, 1);
      accounts.push({ id, kind: draft.kind, display_name: draft.display_name || draft.email_address, email_address: draft.email_address });
      folders.set(id, (["inbox", "drafts", "sent", "trash"] as const).map((role, i) => ({
        id: uuid(nextId * 10 + i, 0x150), account_id: id, parent_id: null, role, unread: 0, total: 0, is_remote: true,
        name: { inbox: "Gelen Kutusu", drafts: "Taslaklar", sent: "Gönderilmiş Öğeler", trash: "Silinmiş Öğeler" }[role],
      })));
      for (const f of folders.get(id) ?? []) messages.set(f.id, []);
      statuses.set(id, { account_id: id, state: "syncing", detail: null });
      emit({ event: "resync" });
      setTimeout(() => {
        statuses.set(id, { account_id: id, state: "idle", detail: null });
        emit({ event: "account_status", data: statuses.get(id)! });
      }, 1500);
      return { kind: "account_added", data: { account_id: id } };
    }
    case "get_google_client":
      return { kind: "google_client", data: { client_id: googleClient, configured: googleClient !== null } };
    case "save_google_client":
      if (!command.args.client.client_id.trim().endsWith(".apps.googleusercontent.com")) fail("invalid", "istemci kimliği “….apps.googleusercontent.com” ile bitmeli");
      googleClient = command.args.client.client_id.trim();
      return { kind: "done" };
    case "daily_stats": {
      const { from, to } = command.args;
      const counts = (account_id: string | null) => ({ account_id, total: 0, read: 0, unread: 0, unanswered: 0, answered: 0, bulk: 0, deleted: 0 });
      const total = counts(null);
      const per = new Map<string, ReturnType<typeof counts>>();
      const unread_items = [], unanswered_items = [];
      for (const a of accounts) {
        for (const f of folders.get(a.id) ?? []) {
          if (!["inbox", "custom", "archive", "trash"].includes(f.role)) continue;
          for (const m of messages.get(f.id) ?? []) {
            if (m.received_at < from || m.received_at >= to) continue;
            const c = per.get(a.id) ?? counts(a.id);
            per.set(a.id, c);
            const bulk = /noreply|bülten|bulten/i.test(m.from?.address ?? "");
            for (const x of [total, c]) {
              x.total++; if (m.flags.read) x.read++; else x.unread++;
              if (f.role === "trash") x.deleted++; else if (bulk) x.bulk++; else if (m.flags.answered) x.answered++; else x.unanswered++;
            }
            const item = { message_id: m.id, account_id: a.id, subject: m.subject, from: m.from?.name ?? m.from?.address ?? "", received_at: m.received_at, is_read: m.flags.read, answered: m.flags.answered };
            if (!m.flags.read && f.role !== "trash") unread_items.push(item);
            if (!m.flags.answered && !bulk && f.role !== "trash") unanswered_items.push(item);
          }
        }
      }
      const desc = (x: { received_at: number }, y: { received_at: number }) => y.received_at - x.received_at;
      return { kind: "daily_stats", data: { from, to, total, accounts: [...per.values()], unread_items: unread_items.sort(desc).slice(0, 200), unanswered_items: unanswered_items.sort(desc).slice(0, 200) } };
    }
    case "meeting_status":
      return { kind: "meeting_status", data: {
        google: { available: true, connected: meetingConnected.google_meet },
        teams: { available: microsoftClient !== null, connected: meetingConnected.teams },
        microsoft_client_id: microsoftClient,
      } };
    case "save_microsoft_client": {
      const id = command.args.client_id.trim();
      if (id && !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id)) fail("invalid", "uygulama (istemci) kimliği GUID biçiminde olmalı");
      microsoftClient = id || null;
      meetingConnected.teams = false;
      return { kind: "done" };
    }
    case "open_meeting_url":
      window.open(command.args.url, "_blank", "noopener");
      return { kind: "done" };
    case "disconnect_meeting":
      meetingConnected[command.args.provider] = false;
      return { kind: "done" };
    case "create_meeting": {
      const { provider, request } = command.args;
      if (provider === "teams" && !microsoftClient) fail("invalid", "Teams için önce Dosya → Hesaplar'da Microsoft uygulama kimliğini girin");
      if (!request.subject.trim()) fail("invalid", "toplantı konusu boş olamaz");
      if (request.end <= request.start) fail("invalid", "bitiş saati başlangıçtan sonra olmalı");
      meetingConnected[provider] = true;
      const event_id = uuid(nextId++, 0x700);
      const join_url = provider === "google_meet" ? "https://meet.google.com/abc-defg-hij" : "https://teams.microsoft.com/l/meetup-join/19%3ameeting_demo";
      occurrences = [...occurrences, { calendar_id: calendars[0]!.id, event_id, start: request.start, end: request.end, summary: request.subject.trim(), location: join_url, all_day: false, show_as: "busy" }];
      emit({ event: "changed", data: { type: "calendar_changed", calendar_id: calendars[0]!.id, event_ids: [event_id] } });
      return { kind: "meeting_created", data: { join_url, web_link: provider === "google_meet" ? "https://calendar.google.com/calendar/r" : "https://outlook.office.com/calendar", event_id } };
    }
    case "add_google_account": {
      if (!googleClient) fail("invalid", "Google ile oturum açma için önce Ayarlar → Hesaplar'da Google istemci kimliğini girin");
      return dispatch({ cmd: "add_account", args: { password: "google", draft: {
        kind: "imap_smtp", display_name: command.args.display_name, email_address: command.args.email, username: command.args.email,
        incoming: { host: "imap.gmail.com", port: 993, security: "tls" }, smtp: { host: "smtp.gmail.com", port: 465, security: "tls" },
        pop3: { leave_on_server: true, delete_after_days: null } } } });
    }
    case "account_settings": {
      const a = accounts.find((x) => x.id === command.args.account_id);
      if (!a) return { kind: "account_settings", data: null };
      const domain = a.email_address.split("@")[1];
      return { kind: "account_settings", data: {
        incoming: { host: `${a.kind === "pop3_smtp" ? "pop" : "imap"}.${domain}`, port: a.kind === "pop3_smtp" ? 995 : 993, security: "tls" },
        smtp: { host: `smtp.${domain}`, port: 587, security: "start_tls" }, username: a.email_address,
        pop3: { leave_on_server: true, delete_after_days: null }, local_only: false } };
    }
    case "remove_account": {
      const index = accounts.findIndex((x) => x.id === command.args.account_id);
      if (index >= 0) accounts.splice(index, 1);
      statuses.delete(command.args.account_id);
      emit({ event: "resync" });
      return { kind: "done" };
    }
    case "sync_now":
      for (const st of statuses.values()) {
        if (command.args.account_id && st.account_id !== command.args.account_id) continue;
        st.state = "syncing";
        emit({ event: "account_status", data: { ...st } });
        simulateProgress(st.account_id);
        setTimeout(() => { st.state = "idle"; emit({ event: "account_status", data: { ...st } }); }, 1200);
      }
      return { kind: "done" };
    case "send_message": {
      const { draft } = command.args;
      if ([...draft.to, ...draft.cc, ...draft.bcc].filter((x) => x.trim()).length === 0) fail("invalid", "en az bir alıcı girin");
      const bad = [...draft.to, ...draft.cc, ...draft.bcc].find((x) => x.trim() && !/^[^@\s<]+@[^@\s>]+\.[^@\s>]+$/.test(x.replace(/^.*</, "").replace(/>.*$/, "").trim()));
      if (bad) fail("invalid", `geçersiz adres: ${bad}`);
      const sent = folderOf(draft.account_id, "sent");
      if (!sent) fail("not_found", "Gönderilmiş Öğeler yok");
      const account = accounts.find((a) => a.id === draft.account_id)!;
      const m: Stored = {
        id: uuid(++nextId, 0x900), account_id: draft.account_id, folder_id: sent.id, thread_id: uuid(nextId, 0x901),
        subject: draft.subject || "(konu yok)", snippet: draft.body_text.slice(0, 120), from: { name: account.display_name, address: account.email_address },
        received_at: Date.now(), flags: { read: true, flagged: false, answered: false, forwarded: false, draft: false },
        has_attachments: draft.attachments.length > 0 || !!draft.forward_of, importance: "normal", has_pending_changes: false, remoteImages: 0,
      };
      messages.set(sent.id, [m, ...(messages.get(sent.id) ?? [])]);
      recount(sent);
      emit({ event: "changed", data: { type: "folder_changed", folder_id: sent.id, inserted: [m.id], updated: [], removed: [] } });
      return { kind: "message_queued", data: { message_id: m.id } };
    }
    case "list_rules":
      return { kind: "rules", data: rules };
    case "save_rule": {
      const rule = command.args.rule;
      if (!rule.name.trim()) fail("invalid", "kurala bir ad verin");
      if (rule.actions.length === 0) fail("invalid", "en az bir eylem seçin");
      const id = rule.id ?? uuid(++nextId, 0x800);
      rules = [...rules.filter((r) => r.id !== id), { ...rule, id }].sort((a, b) => a.priority - b.priority);
      return { kind: "rule_saved", data: { rule_id: id } };
    }
    case "delete_rule":
      rules = rules.filter((r) => r.id !== command.args.rule_id);
      return { kind: "done" };
    case "get_backup_schedule":
      return { kind: "backup_schedule", data: backup };
    case "save_backup_schedule":
      if (command.args.schedule.enabled && !command.args.schedule.target_dir.trim()) fail("invalid", "otomatik yedek için bir yedek klasörü seçin");
      if (command.args.schedule.enabled && !backupPass && !command.args.passphrase) fail("invalid", "otomatik yedek için bir yedek parolası belirleyin");
      if (command.args.passphrase) backupPass = true;
      backup = { ...command.args.schedule, next_run_at: Date.now() + command.args.schedule.interval_hours * 3_600_000 };
      return { kind: "done" };
    case "run_backup_now": {
      if (!backup) fail("invalid", "önce yedek ayarını kaydedin");
      const file = `${backup.target_dir}\\outlookrust-auto-20261215-101500.olrbak`;
      backup = { ...backup, last_run_at: Date.now(), last_status: "ok", last_file: file };
      return { kind: "backup_created", data: { path: file } };
    }
    case "import_pst": {
      const job = ++jobs;
      const file_name = command.args.path.split(/[\\/]/).pop() ?? "arsiv.pst";
      const total = 2_480;
      let processed = 0;
      const tick = setInterval(() => {
        processed = Math.min(total, processed + 310);
        const finished = processed >= total;
        emit({ event: "import_progress", data: { job_id: job, file_name, processed, known_total: total, finished, error: null,
          summary: finished ? "2.214 e-posta, 148 takvim öğesi, 96 kişi, 3 kişi grubu, 17 görev, 2 not aktarıldı; 0 öğe önceden aktarılmıştı, 4 uyarı." : null } });
        if (finished) clearInterval(tick);
      }, 400);
      return { kind: "import_started", data: { job_id: job } };
    }
    case "cancel_import":
      return { kind: "done" };
    case "save_attachment":
      return { kind: "done" };
    case "create_folder": {
      const list = folders.get(command.args.account_id) ?? [];
      const name = command.args.name.trim();
      if (!name) fail("invalid", "klasör adı boş olamaz");
      const id = uuid(++reminderSeq, 0xa00);
      list.push({ id, account_id: command.args.account_id, parent_id: command.args.parent_id ?? null, name, role: "custom", unread: 0, total: 0, is_remote: false });
      folders.set(command.args.account_id, list);
      messages.set(id, []);
      emit({ event: "changed", data: { type: "folder_tree_changed", account_id: command.args.account_id } });
      return { kind: "folder_created", data: { folder_id: id } };
    }
    case "rename_folder":
    case "delete_folder": {
      for (const [account, list] of folders) {
        const f = list.find((x) => x.id === command.args.folder_id);
        if (!f) continue;
        if (f.role !== "custom") fail("invalid", "sistem klasörleri değiştirilemez");
        if (command.cmd === "rename_folder") f.name = command.args.name.trim() || f.name;
        else {
          const gone = new Set([f.id]);
          for (let changed = true; changed;) { changed = false; for (const x of list) if (x.parent_id && gone.has(x.parent_id) && !gone.has(x.id)) { gone.add(x.id); changed = true; } }
          folders.set(account, list.filter((x) => !gone.has(x.id)));
        }
        emit({ event: "changed", data: { type: "folder_tree_changed", account_id: account } });
      }
      return { kind: "done" };
    }
    case "get_follow_up":
      return { kind: "follow_up", data: followUps.get(command.args.message_id) ?? null };
    case "set_follow_up": {
      const view: FollowUpView = { due_at: command.args.due_at, reminder_at: command.args.reminder_at && command.args.reminder_at > Date.now() ? command.args.reminder_at : null, completed: false };
      followUps.set(command.args.message_id, view);
      flagMessage(command.args.message_id, true);
      scheduleReminder(command.args.message_id, view);
      return { kind: "follow_up", data: view };
    }
    case "complete_follow_up":
    case "clear_follow_up":
      for (const id of command.args.message_ids) {
        if (command.cmd === "clear_follow_up") followUps.delete(id);
        else { const f = followUps.get(id); if (f) followUps.set(id, { ...f, completed: true, reminder_at: null }); }
        flagMessage(id, false);
      }
      return { kind: "done" };
    case "list_follow_ups":
      return { kind: "follow_ups", data: [...followUps.entries()].filter(([, f]) => !f.completed).flatMap(([id, f]) => {
        const m = findMessage(id);
        return m ? [{ message: m, due_at: f.due_at }] : [];
      }).sort((a, b) => (a.due_at ?? Infinity) - (b.due_at ?? Infinity)) };
    case "reminder_info":
      return { kind: "reminder", data: reminders.get(command.args.reminder_id) ?? null };
    case "snooze_reminder": {
      const r = reminders.get(command.args.reminder_id);
      if (r) setTimeout(() => emit({ event: "changed", data: { type: "reminder_fired", reminder_id: r.reminder_id, target: { kind: "task", id: r.message_id ?? "" }, occurrence_start: r.due_at } }), 6000);
      return { kind: "done" };
    }
    case "dismiss_reminder":
      return { kind: "done" };
  }
}

export function mockTransport() {
  return {
    async call(request: string): Promise<string> {
      let envelope: Envelope;
      try {
        envelope = { ok: true, data: dispatch(JSON.parse(request) as Command) as { kind: string; data?: unknown } };
      } catch (error) {
        envelope = { ok: false, error: error as { code: "invalid"; message: string } };
      }
      // Gerçek IPC gibi eşzamansız.
      await new Promise((r) => setTimeout(r, 0));
      return JSON.stringify(envelope);
    },
    listen(handler: (e: UiEvent) => void) {
      listeners.add(handler);
      return () => listeners.delete(handler);
    },
  };
}
