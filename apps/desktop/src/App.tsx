// Ana pencere, Outlook masaüstü düzeninde: başlık çubuğu, şerit (Dosya /
// Giriş / Gönder-Al / Klasör / Görünüm), solda klasör bölmesi ve altta
// Posta/Takvim/Görevler gezinmesi, ortada ileti listesi, sağda (veya altta)
// okuma bölmesi, en altta durum çubuğu.

import { useCallback, useEffect, useRef, useState } from "react";
import { AutocompleteImport } from "./components/AutocompleteImport";
import {
  Archive, ArrowLeft, Ban, CalendarCheck, CalendarDays, ChevronLeft, ChevronRight, ExternalLink, Filter, Flag, FlagOff, FolderInput,
  FolderPen, FolderPlus, FolderX, Forward, Inbox, ListChecks, ListTodo, Mail, MailCheck, MailOpen, MailPlus, Paperclip, PanelBottom,
  PanelLeft, PanelRight, RefreshCw, Reply, ReplyAll, RotateCcw, Search, Star, Timer, Trash2, X, CheckCircle2, Bell, CalendarClock, Video, Users,
} from "lucide-react";
import { call, onEvent } from "./bridge/client";
import type { FolderView, MeetingProvider, MessageSummary, ShortcutAction, ShortcutContext } from "./bridge/contract";
import { CalendarWeek, startOfWeek } from "./components/CalendarWeek";
import { DRAG_TYPE, FolderPane, MoveDialog, deleteFolderAsk, markFolderRead, type FolderDialog } from "./components/FolderPane";
import { ContextMenu, PromptDialog, type MenuItem } from "./components/ContextMenu";
import { MessageList } from "./components/MessageList";
import { Reader } from "./components/Reader";
import { AccountWizard } from "./components/AccountWizard";
import { Compose, type ComposeMode, type ComposeRequest } from "./components/Compose";
import { Settings, type SettingsTab } from "./components/Settings";
import { SyncStatus } from "./components/SyncStatus";
import { Reminders } from "./components/Reminders";
import { MiniMonth } from "./components/MiniMonth";
import { MeetingDialog } from "./components/MeetingDialog";
import { TitleBar } from "./components/TitleBar";
import { Big, Drop, Group, RibbonBar, RibbonTabs, Small, Stack, type DropItem } from "./components/Ribbon";
import { clearFollowUp, completeFollowUp, dueText, FollowUpDialog, QUICK_LABEL, setQuick, type QuickFlag } from "./components/FollowUp";
import { checkShareUpdate, openMessageWindow, shellSettings } from "./bridge/native";
import { useQuery } from "./bridge/useQuery";
import type { AccountSummary, FollowUpItem, FollowUpView, MessageView } from "./bridge/contract";

import { LOCALE, tx } from "./i18n";
type View = "mail" | "calendar" | "settings";
type ReadingPane = "right" | "bottom" | "off";
type ListFilter = "all" | "unread";
type RibbonTabId = "home" | "sendreceive" | "folder" | "view";

interface Layout { readingPane: ReadingPane; folderPane: boolean; ribbonCollapsed: boolean; favorites: string[] | null }
const LAYOUT_KEY = "rustlook.layout";
const DEFAULT_LAYOUT: Layout = { readingPane: "right", folderPane: true, ribbonCollapsed: false, favorites: null };
function loadLayout(): Layout {
  try { return { ...DEFAULT_LAYOUT, ...(JSON.parse(localStorage.getItem(LAYOUT_KEY) ?? "{}") as Partial<Layout>) }; } catch { return DEFAULT_LAYOUT; }
}

function chordOf(e: KeyboardEvent): string | null {
  if (["Control", "Shift", "Alt", "Meta"].includes(e.key)) return null;
  const parts = [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", e.metaKey && "Meta"].filter(Boolean) as string[];
  const key = e.key === " " ? "Space" : e.key.length === 1 ? e.key.toUpperCase() : e.key;
  return [...parts, key].join("+");
}

/** Metin düzenleme kısayolları (Windows'taki karşılıklarıyla). */

/** Metin düzenleme kısayolları (Windows'taki karşılıklarıyla). */
const NATIVE_EDIT_CHORDS = new Set([
  "Ctrl+C", "Ctrl+V", "Ctrl+X", "Ctrl+A", "Ctrl+Z", "Ctrl+Y", "Ctrl+Shift+Z", "Ctrl+Shift+V",
  "Ctrl+Insert", "Shift+Insert", "Shift+Delete", "Ctrl+Backspace", "Ctrl+Delete",
  "Ctrl+ArrowLeft", "Ctrl+ArrowRight", "Ctrl+Shift+ArrowLeft", "Ctrl+Shift+ArrowRight", "Ctrl+Home", "Ctrl+End", "Ctrl+Shift+Home", "Ctrl+Shift+End",
]);
/** Arama kutusundayken de çalışan kısayollar. */
/** Arama kutusundayken de çalışan kısayollar. */
const GLOBAL_WHILE_EDITING = new Set(["Ctrl+F1", "Ctrl+1", "Ctrl+2", "Ctrl+N"]);

const errorText = (e: unknown) => String(e instanceof Error ? e.message : e);

type SearchScope = "folder" | "account" | "all";
const SCOPE_LABEL: Record<SearchScope, string> = {
  folder: tx("Geçerli klasörde"),
  account: tx("Geçerli posta kutusunda"),
  all: tx("Tüm posta kutularında"),
};

function popOut(m: MessageSummary) {
  void openMessageWindow(m.id, m.subject);
}

async function folderByRole(accountId: string, role: string): Promise<FolderView | undefined> {
  const folders: FolderView[] = await call({ cmd: "list_folders", args: { account_id: accountId } });
  return folders.find((f) => f.role === role);
}

async function moveToTrash(m: MessageSummary) {
  const trash = await folderByRole(m.account_id, "trash");
  if (trash && trash.id !== m.folder_id) await call({ cmd: "move_messages", args: { message_ids: [m.id], folder_id: trash.id } });
}

const shortTime = (ms: number) => {
  const d = new Date(ms);
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString(LOCALE, { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString(LOCALE, { day: "2-digit", month: "short" });
};

/** Arama, filtre ve "Takip edilenler" için sabit (sanal olmayan) liste. */

/** Arama, filtre ve "Takip edilenler" için sabit (sanal olmayan) liste. */
function StaticList({ items, selected, onSelect, onMenu, empty, due }: {
  items: MessageSummary[]; selected: string | null; onSelect: (m: MessageSummary) => void;
  onMenu: (m: MessageSummary, x: number, y: number) => void; empty: string; due?: Record<string, number | null>;
}) {
  return (
    <div className="message-list static" role="listbox" aria-label={tx("İletiler")}>
      {items.length === 0 && <div className="empty">{empty}</div>}
      {items.map((m) => {
        const d = due?.[m.id];
        return (
          <div key={m.id} role="option" aria-selected={m.id === selected}
            className={`row static${m.flags.read ? "" : " unread"}${m.id === selected ? " selected" : ""}${d != null && d < Date.now() ? " overdue" : ""}`}
            onClick={() => onSelect(m)} onDoubleClick={() => popOut(m)}
            onContextMenu={(e) => { e.preventDefault(); onMenu(m, e.clientX, e.clientY); }}
            draggable onDragStart={(e) => { e.dataTransfer.setData(DRAG_TYPE, JSON.stringify([m.id])); e.dataTransfer.effectAllowed = "move"; }}>
            <div className="row-top">
              <span className="from">{m.from?.name ?? m.from?.address ?? tx("(gönderen yok)")}</span>
              <span className="marks">
                {m.has_attachments && <Paperclip size={13} className="mark" aria-label={tx("Ek var")} />}
                {m.flags.flagged && <Flag size={13} className="mark flag" aria-label={tx("Bayraklı")} />}
                {m.importance === "high" && <span className="mark high" title={tx("Yüksek önem")}>!</span>}
              </span>
              <span className="time">{due ? dueText(d ?? null) : shortTime(m.received_at)}</span>
            </div>
            <div className="subject">{m.subject || tx("(konu yok)")}</div>
            <div className="snippet">{m.snippet}</div>
          </div>
        );
      })}
    </div>
  );
}

export function App() {
  const [view, setView] = useState<View>(() => (__DEMO__ && location.hash === "#calendar" ? "calendar" : "mail"));
  const [ribbonTab, setRibbonTab] = useState<RibbonTabId>("home");
  const [ribbonPeek, setRibbonPeek] = useState(false);
  const [layout, setLayoutState] = useState<Layout>(loadLayout);
  const setLayout = useCallback((change: Partial<Layout>) => setLayoutState((l) => {
    const next = { ...l, ...change };
    localStorage.setItem(LAYOUT_KEY, JSON.stringify(next));
    return next;
  }), []);
  const [folder, setFolder] = useState<FolderView | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [week, setWeek] = useState(() => startOfWeek(Date.now()));
  const [toast, setToast] = useState<string | null>(null);
  const [compose, setCompose] = useState<ComposeRequest | null>(null);
  const [meeting, setMeeting] = useState<MeetingProvider | null>(null);
  const [wizard, setWizard] = useState(false);
  const [tab, setTab] = useState<SettingsTab>("accounts");
  const { data: accounts, error: startupError, reload: reloadAccounts } = useQuery({ query: "none" }, () => call({ cmd: "list_accounts" }), []);
  const accountList: AccountSummary[] = accounts ?? [];
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<MessageSummary[] | null>(null);
  const [searchScope, setSearchScope] = useState<SearchScope>(() => {
    const saved = localStorage.getItem("rustlook.searchScope");
    return saved === "account" || saved === "all" ? saved : "folder";
  });
  const [filter, setFilter] = useState<ListFilter>("all");
  const [filtered, setFiltered] = useState<MessageSummary[] | null>(null);
  const [follows, setFollows] = useState<FollowUpItem[] | null>(null);
  const [menu, setMenu] = useState<{ m: MessageSummary; x: number; y: number } | null>(null);
  const [moving, setMoving] = useState<MessageSummary | null>(null);
  const [custom, setCustom] = useState<{ ids: string[]; current: FollowUpView | null; reminder: boolean } | null>(null);
  const [folderDialog, setFolderDialog] = useState<FolderDialog | null>(null);
  const [syncPanel, setSyncPanel] = useState(false);
  const items = useRef<MessageSummary[]>([]);
  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const setItems = useCallback((list: MessageSummary[]) => {
    items.current = list;
    // Demo: "#open" ilk iletiyi açar (ekran görüntüsü için).
    if (__DEMO__ && location.hash === "#open" && list[0]) {
      location.hash = "";
      setSelected(list[0].id);
    }
  }, []);

  // İlk açılış: ilk hesabın Gelen Kutusu.
  useEffect(() => {
    if (folder && accountList.some((a) => a.id === folder.account_id)) return;
    const account = accountList[0];
    if (!account) {
      setFolder(null);
      return;
    }
    void call({ cmd: "list_folders", args: { account_id: account.id } }).then((folders) =>
      setFolder(folders.find((f) => f.role === "inbox") ?? folders[0] ?? null),
    );
  }, [accounts, folder]); // eslint-disable-line react-hooks/exhaustive-deps

  // Sık Kullanılanlar ilk kez: ilk hesabın Gelen Kutusu, Gönderilmiş, Taslaklar, Silinmiş (Outlook varsayılanı).
  useEffect(() => {
    const first = accountList[0];
    if (layout.favorites !== null || !first) return;
    void call({ cmd: "list_folders", args: { account_id: first.id } }).then((folders) => {
      const ids = ["inbox", "sent", "drafts", "trash"].map((r) => folders.find((f) => f.role === r)?.id).filter((x): x is string => !!x);
      setLayout({ favorites: ids });
    }).catch(() => undefined);
  }, [accounts, layout.favorites, setLayout]); // eslint-disable-line react-hooks/exhaustive-deps

  // Demo: ekran görüntüleri için "#settings-<sekme>", "#wizard", "#compose", "#tab-<şerit>".
  useEffect(() => {
    if (!__DEMO__) return;
    const hash = location.hash.slice(1);
    if (hash.startsWith("settings-")) { setTab(hash.slice(9) as SettingsTab); setView("settings"); }
    if (hash.startsWith("tab-")) setRibbonTab(hash.slice(4) as RibbonTabId);
    if (hash === "wizard") setWizard(true);
    if (hash === "compose") setCompose({ mode: "new", source: null, to: "Ayşe Yılmaz <ayse.yilmaz@firma.com.tr>" });
  }, []);

  // Hesap eklenince/kaldırılınca (ör. Ayarlar'dan) listeyi tazele.
  useEffect(() => onEvent((e) => {
    if (e.event === "account_status" && !accountList.some((a) => a.id === e.data.account_id)) reloadAccounts();
  }), [accountList, reloadAccounts]);

  const openCompose = useCallback(async (mode: ComposeMode, messageId?: string | null) => {
    let source: MessageView | null = null;
    if (mode !== "new") {
      if (!messageId) return;
      source = await call({ cmd: "open_message", args: { message_id: messageId } });
    }
    setCompose({ mode, source, accountId: folder?.account_id ?? null });
  }, [folder]);

  useEffect(() => onEvent((e) => {
    if (e.event === "notification") setToast(tx("{0}: {1}", e.data.title, e.data.body));
  }), []);

  // Açılışta ağ klasöründe yeni sürüm var mı? (Ayarlar → Genel'den kapatılabilir.)
  const [update, setUpdate] = useState<string | null>(null);
  useEffect(() => {
    if (__DEMO__) return;
    const timer = setTimeout(() => {
      void shellSettings()
        .then((s) => (s.check_on_start && s.update_share ? checkShareUpdate() : null))
        .then((found) => { if (found?.newer) setUpdate(found.version); })
        .catch(() => undefined);
    }, 5000);
    return () => clearTimeout(timer);
  }, []);
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 4000);
    return () => clearTimeout(t);
  }, [toast]);

  const select = useCallback((m: MessageSummary) => {
    setSelected(m.id);
    if (!m.flags.read) void call({ cmd: "set_flags", args: { message_ids: [m.id], change: { read: true } } });
  }, []);

  // "Takip edilenler" görünümü: açıkken bayrak/takip değişikliklerinde tazelenir.
  const showingFollows = follows !== null;
  const loadFollows = useCallback(() => void call({ cmd: "list_follow_ups" }).then(setFollows).catch((e) => setToast(errorText(e))), []);
  useEffect(() => {
    if (!showingFollows) return;
    return onEvent((e) => {
      if (e.event === "resync" || (e.event === "changed" && ["tasks_changed", "folder_changed"].includes(e.data.type))) loadFollows();
    });
  }, [showingFollows, loadFollows]);

  // "Okunmamış" filtresi: geçerli klasörün okunmamış iletileri (arama dizininden).
  const loadUnread = useCallback(async (f: FolderView) => {
    try {
      const reply = await call({ cmd: "search", args: { query: "is:unread", account_ids: [f.account_id], folder_ids: [f.id], limit: 500 } });
      setFiltered(reply.items);
    } catch (e) {
      setToast(errorText(e));
      setFiltered([]);
    }
  }, []);
  useEffect(() => {
    if (filter !== "unread" || !folder) { setFiltered(null); return; }
    void loadUnread(folder);
    return onEvent((e) => {
      if (e.event === "resync" || (e.event === "changed" && e.data.type === "folder_changed")) void loadUnread(folder);
    });
  }, [filter, folder, loadUnread]);

  const visible = results ?? follows?.map((f) => f.message) ?? filtered ?? items.current;
  const currentMessage = visible.find((m) => m.id === selected) ?? null;

  const perform = useCallback(
    async (action: ShortcutAction) => {
      const list = results ?? follows?.map((f) => f.message) ?? filtered ?? items.current;
      const index = list.findIndex((m) => m.id === selected);
      const current = list[index];
      switch (action) {
        case "new_message": return void openCompose("new");
        case "reply": return void openCompose("reply", selected);
        case "reply_all": return void openCompose("reply_all", selected);
        case "forward": return void openCompose("forward", selected);
        case "sync_now":
          await call({ cmd: "sync_now", args: {} });
          return setToast(tx("Gönder/Al başlatıldı."));
        case "delete":
          if (current) await moveToTrash(current);
          return;
        case "go_mail": return setView("mail");
        case "go_calendar": return setView("calendar");
        case "today": return setWeek(startOfWeek(Date.now()));
        case "focus_search": return searchRef.current?.focus();
        case "next_item": { const m = list[Math.min(list.length - 1, index + 1)]; if (m) { select(m); listRef.current?.focus(); } return; }
        case "previous_item": { const m = list[Math.max(0, index - 1)]; if (m) select(m); return; }
        case "mark_read":
        case "mark_unread":
          if (current) await call({ cmd: "set_flags", args: { message_ids: [current.id], change: { read: action === "mark_read" } } });
          return;
        case "toggle_flag":
          if (current) {
            if (current.flags.flagged) await clearFollowUp([current.id]);
            else await setQuick([current.id], "today");
          }
          return;
        default:
          return;
      }
    },
    [results, follows, filtered, selected, select, openCompose],
  );

  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement;
      if (compose || wizard) return;
      if (e.key === "Escape" && view === "settings") { setView("mail"); return; }
      const editing = ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) || target.isContentEditable;
      if (e.ctrlKey && e.key === "F1") { e.preventDefault(); setLayout({ ribbonCollapsed: !layout.ribbonCollapsed }); return; }
      if (editing && !e.ctrlKey && !e.altKey && e.key !== "F9") return;
      if (e.key === "Enter" && !editing && !e.ctrlKey && !e.altKey && !e.shiftKey && view === "mail" && selected) {
        const m = (results ?? follows?.map((f) => f.message) ?? filtered ?? items.current).find((x) => x.id === selected);
        if (m) { e.preventDefault(); popOut(m); return; }
      }
      const chord = chordOf(e);
      if (!chord) return;
      // Kopyala/yapıştır/kes/tümünü seç/geri al: tarayıcının kendi işi, engellenmez.
      if (NATIVE_EDIT_CHORDS.has(chord)) return;
      // Bir alana yazarken Ctrl kısayolları alanın kendisine bırakılır.
      if (editing && e.ctrlKey && !GLOBAL_WHILE_EDITING.has(chord)) return;
      const context: ShortcutContext = view === "calendar" ? "calendar" : "message_list";
      void call({ cmd: "resolve_shortcut", args: { context, chord } }).then((action) => {
        if (action) void perform(action);
      });
      if (e.ctrlKey || ["ArrowDown", "ArrowUp", "Delete", "Insert", "F9", "F3"].includes(e.key)) e.preventDefault();
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [view, perform, compose, wizard, selected, results, follows, filtered, layout.ribbonCollapsed, setLayout]);

  async function openCustom(ids: string[], reminder: boolean) {
    const first = ids[0];
    const current = first ? await call({ cmd: "get_follow_up", args: { message_id: first } }).catch(() => null) : null;
    setCustom({ ids, current, reminder });
  }

  async function runSearch(q: string, mode: SearchScope = searchScope) {
    try {
      const f = folder;
      const args = mode === "folder" && f ? { query: q, account_ids: [f.account_id], folder_ids: [f.id], limit: 500 }
        : mode === "account" && f ? { query: q, account_ids: [f.account_id], limit: 500 }
        : { query: q, limit: 500 };
      const reply = await call({ cmd: "search", args });
      setResults(reply.items);
      setFollows(null);
    } catch (err) {
      setToast(errorText(err));
    }
  }

  function search(e: React.FormEvent) {
    e.preventDefault();
    if (!query.trim()) return setResults(null);
    void runSearch(query);
  }

  function changeScope(mode: SearchScope) {
    setSearchScope(mode);
    localStorage.setItem("rustlook.searchScope", mode);
    if (results && query.trim()) void runSearch(query, mode);
  }

  async function moveCurrentTo(role: "junk" | "inbox" | "archive") {
    const m = currentMessage;
    if (!m) return;
    const target = await folderByRole(m.account_id, role);
    const names = { junk: tx("Önemsiz E-posta"), inbox: tx("Gelen Kutusu"), archive: tx("Arşiv") };
    if (!target) return setToast(tx("Bu hesapta {0} klasörü yok.", names[role]));
    if (target.id === m.folder_id) return setToast(tx("İleti zaten {0} klasöründe.", target.name));
    try {
      await call({ cmd: "move_messages", args: { message_ids: [m.id], folder_id: target.id } });
      setToast(tx("İleti “{0}” klasörüne taşındı.", target.name));
    } catch (e) {
      setToast(errorText(e));
    }
  }

  function chooseFolder(f: FolderView) {
    setFolder(f); setSelected(null); setResults(null); setFollows(null); setFilter("all"); setQuery("");
    setView("mail");
  }
  function showFollowUps() {
    setResults(null); setSelected(null); setFilter("all"); loadFollows(); setView("mail");
  }
  function clearFilters() {
    setFilter("all"); setResults(null); setFollows(null); setQuery("");
  }
  function toggleFavorite(f: FolderView) {
    const favs = layout.favorites ?? [];
    setLayout({ favorites: favs.includes(f.id) ? favs.filter((x) => x !== f.id) : [...favs, f.id] });
  }

  const followItems = (ids: string[], flagged: boolean): DropItem[] => [
    ...(Object.keys(QUICK_LABEL) as QuickFlag[]).map((q): DropItem => ({ label: QUICK_LABEL[q], icon: Flag, onClick: () => void setQuick(ids, q) })),
    null,
    { label: tx("Özel…"), icon: CalendarClock, onClick: () => void openCustom(ids, false) },
    { label: tx("Anımsatıcı ekle…"), icon: Bell, onClick: () => void openCustom(ids, true) },
    null,
    { label: tx("Tamamlandı olarak işaretle"), icon: CheckCircle2, onClick: () => void completeFollowUp(ids), disabled: !flagged },
    { label: tx("Bayrağı kaldır"), icon: FlagOff, onClick: () => void clearFollowUp(ids), disabled: !flagged },
  ];

  const sel = !!currentMessage;
  const isCustom = folder?.role === "custom";
  const accountOf = (id: string | undefined) => accountList.find((a) => a.id === id);
  const listTitle = results ? tx("Arama sonuçları") : follows ? tx("Takip edilenler") : folder?.name ?? "";
  const title = view === "calendar"
    ? tx("Takvim - Rustlook")
    : view === "settings" ? tx("Hesap ve Seçenekler - Rustlook")
      : `${listTitle}${folder ? ` - ${accountOf(folder.account_id)?.email_address ?? ""}` : ""} - Rustlook`;

  const showRibbon = view !== "settings";
  const ribbonOpen = !layout.ribbonCollapsed || ribbonPeek;
  const tabs = view === "calendar"
    ? [{ id: "home", label: tx("Giriş") }, { id: "sendreceive", label: tx("Gönder/Al") }, { id: "view", label: tx("Görünüm") }]
    : [{ id: "home", label: tx("Giriş") }, { id: "sendreceive", label: tx("Gönder/Al") }, { id: "folder", label: tx("Klasör") }, { id: "view", label: tx("Görünüm") }];
  const activeTab = view === "calendar" && ribbonTab === "folder" ? "home" : ribbonTab;
  const syncAll = () => void perform("sync_now");

  const meetingGroup = (
    <Group label={tx("Toplantılar")}>
      <Big icon={Video} label={tx("Google Meet\nToplantısı")} onClick={() => setMeeting("google_meet")} title={tx("Google Takvim'de Meet bağlantılı toplantı oluştur ve davet gönder")} />
      <Big icon={Users} label={tx("Teams\nToplantısı")} onClick={() => setMeeting("teams")} title={tx("Microsoft 365'te Teams toplantısı oluştur ve davet gönder")} />
    </Group>
  );

  const ribbonBody = (
    <RibbonBar key={`${activeTab}-${view}`}>
      {activeTab === "home" && view === "mail" && (
        <>
          <Group label={tx("Yeni")}>
            <Big icon={MailPlus} label={tx("Yeni E-posta")} onClick={() => void openCompose("new")} disabled={accountList.length === 0} title={tx("Yeni E-posta (Ctrl+N)")} />
            <Drop big icon={Inbox} label={tx("Yeni Öğeler")} items={[
              { label: tx("E-posta İletisi"), icon: Mail, onClick: () => void openCompose("new"), disabled: accountList.length === 0 },
              { label: tx("Klasör…"), icon: FolderPlus, onClick: () => folder && setFolderDialog({ kind: "new", account: folder.account_id, parent: null }), disabled: !folder },
              null,
              { label: tx("Google Meet Toplantısı…"), icon: Video, onClick: () => setMeeting("google_meet") },
              { label: tx("Teams Toplantısı…"), icon: Users, onClick: () => setMeeting("teams") },
            ]} />
          </Group>
          {meetingGroup}
          <Group label={tx("Sil")}>
            <Stack>
              <Drop icon={Ban} label={tx("Önemsiz")} disabled={!sel} items={[
                { label: tx("Önemsiz E-posta klasörüne taşı"), icon: Ban, onClick: () => void moveCurrentTo("junk") },
                { label: tx("Önemsiz Değil (Gelen Kutusu'na taşı)"), icon: Inbox, onClick: () => void moveCurrentTo("inbox") },
              ]} />
            </Stack>
            <Big icon={Trash2} label={tx("Sil")} onClick={() => void perform("delete")} disabled={!sel} title={tx("Sil (Delete)")} />
            <Big icon={Archive} label={tx("Arşivle")} onClick={() => void moveCurrentTo("archive")} disabled={!sel} title={tx("Arşiv klasörüne taşı")} />
          </Group>
          <Group label={tx("Yanıtla")}>
            <Big icon={Reply} label={tx("Yanıtla")} onClick={() => void openCompose("reply", selected)} disabled={!sel} title={tx("Yanıtla (Ctrl+R)")} />
            <Big icon={ReplyAll} label={tx("Tümünü\nYanıtla")} onClick={() => void openCompose("reply_all", selected)} disabled={!sel} title={tx("Tümünü Yanıtla (Ctrl+Shift+R)")} />
            <Big icon={Forward} label={tx("İlet")} onClick={() => void openCompose("forward", selected)} disabled={!sel} title={tx("İlet (Ctrl+F)")} />
          </Group>
          <Group label={tx("Taşı")}>
            <Big icon={FolderInput} label={tx("Taşı")} onClick={() => currentMessage && setMoving(currentMessage)} disabled={!sel} title={tx("Başka bir klasöre taşı")} />
            <Stack>
              <Small icon={ExternalLink} label={tx("Yeni pencerede aç")} onClick={() => currentMessage && popOut(currentMessage)} disabled={!sel} title={tx("İletiyi ayrı pencerede aç (Enter)")} />
            </Stack>
          </Group>
          <Group label={tx("Etiketler")}>
            <Stack>
              <Small icon={currentMessage?.flags.read === false ? MailOpen : Mail} label={tx("Okunmadı/Okundu")}
                onClick={() => currentMessage && void call({ cmd: "set_flags", args: { message_ids: [currentMessage.id], change: { read: !currentMessage.flags.read } } })}
                disabled={!sel} title={tx("Okundu/okunmadı işaretle (Ctrl+Q / Ctrl+U)")} />
              <Drop icon={Flag} label={tx("İzle")} tone="#c2410c" disabled={!sel} items={currentMessage ? followItems([currentMessage.id], currentMessage.flags.flagged) : []} />
            </Stack>
          </Group>
          <Group label={tx("Bul")}>
            <Stack>
              <Small icon={Search} label={tx("Posta kutusunda ara")} onClick={() => searchRef.current?.focus()} title={tx("Ara (Ctrl+E)")} />
              <Drop icon={Filter} label={tx("E-postayı Filtrele")} disabled={!folder} items={[
                { label: tx("Okunmamış"), icon: MailCheck, checked: filter === "unread" && !results && !follows, onClick: () => { setResults(null); setFollows(null); setFilter("unread"); } },
                { label: tx("Ekleri Olan"), icon: Paperclip, onClick: () => { setFilter("all"); setQuery("has:attachment"); if (folder) void runSearch("has:attachment", "folder"); } },
                { label: tx("Takip İçin Bayraklı"), icon: Flag, checked: !!follows, onClick: showFollowUps },
                null,
                { label: tx("Filtreyi Kaldır"), icon: X, onClick: clearFilters },
              ]} />
            </Stack>
          </Group>
          <Group label={tx("Gönder/Al")}>
            <Big icon={RefreshCw} label={tx("Tüm Klasörleri\nGönder/Al")} onClick={syncAll} title={tx("Tüm Klasörleri Gönder/Al (F9)")} />
          </Group>
        </>
      )}
      {activeTab === "home" && view === "calendar" && (
        <>
          {meetingGroup}
          <Group label={tx("Git")}>
            <Big icon={CalendarCheck} label={tx("Bugün")} onClick={() => setWeek(startOfWeek(Date.now()))} title={tx("Bu haftaya git")} />
            <Stack>
              <Small icon={ChevronLeft} label={tx("Önceki hafta")} onClick={() => setWeek(week - 7 * 86_400_000)} />
              <Small icon={ChevronRight} label={tx("Sonraki hafta")} onClick={() => setWeek(week + 7 * 86_400_000)} />
            </Stack>
          </Group>
          <Group label={tx("Gönder/Al")}>
            <Big icon={RefreshCw} label={tx("Tüm Klasörleri\nGönder/Al")} onClick={syncAll} title="F9" />
          </Group>
        </>
      )}
      {activeTab === "sendreceive" && (
        <>
          <Group label={tx("Gönder ve Al")}>
            <Big icon={RefreshCw} label={tx("Tüm Klasörleri\nGönder/Al")} onClick={syncAll} title={tx("Tüm Klasörleri Gönder/Al (F9)")} />
            <Stack>
              <Small icon={RefreshCw} label={tx("Bu Hesabı Gönder/Al")} disabled={!folder}
                onClick={() => folder && void call({ cmd: "sync_now", args: { account_id: folder.account_id } }).then(() => setToast(tx("Gönder/Al başlatıldı.")))} />
            </Stack>
          </Group>
          <Group label={tx("İndir")}>
            <Big icon={ListChecks} label={tx("İlerlemeyi\nGöster")} onClick={() => setSyncPanel(!syncPanel)} active={syncPanel} />
          </Group>
          <Group label={tx("Tercihler")}>
            <Big icon={Timer} label={tx("Otomatik\nGönder/Al")} onClick={() => { setTab("general"); setView("settings"); }} title={tx("Gönder/Al aralığı (Seçenekler → Genel)")} />
          </Group>
        </>
      )}
      {activeTab === "folder" && view === "mail" && (
        <>
          <Group label={tx("Yeni")}>
            <Big icon={FolderPlus} label={tx("Yeni Klasör")} disabled={!folder} onClick={() => folder && setFolderDialog({ kind: "new", account: folder.account_id, parent: folder })} title={tx("Seçili klasörün altında yeni klasör")} />
          </Group>
          <Group label={tx("Eylemler")}>
            <Stack>
              <Small icon={FolderPen} label={tx("Klasörü Yeniden Adlandır")} disabled={!isCustom} onClick={() => folder && setFolderDialog({ kind: "rename", folder })} />
              <Small icon={FolderX} label={tx("Klasörü Sil")} disabled={!isCustom} onClick={() => folder && void deleteFolderAsk(folder, setToast)} />
            </Stack>
          </Group>
          <Group label={tx("Temizle")}>
            <Big icon={MailCheck} label={tx("Tümünü Okundu\nİşaretle")} disabled={!folder} onClick={() => folder && void markFolderRead(folder, setToast)} />
          </Group>
          <Group label={tx("Sık Kullanılanlar")}>
            <Big icon={Star} label={tx("Sık Kullanılanlarda\nGöster")} disabled={!folder} active={!!folder && (layout.favorites ?? []).includes(folder.id)}
              onClick={() => folder && toggleFavorite(folder)} />
          </Group>
        </>
      )}
      {activeTab === "view" && (
        <>
          <Group label={tx("Düzen")}>
            <Drop big icon={PanelLeft} label={tx("Klasör Bölmesi")} items={[
              { label: tx("Normal"), checked: layout.folderPane, onClick: () => setLayout({ folderPane: true }) },
              { label: tx("Kapalı"), checked: !layout.folderPane, onClick: () => setLayout({ folderPane: false }) },
            ]} />
            {view === "mail" && (
              <Drop big icon={layout.readingPane === "bottom" ? PanelBottom : PanelRight} label={tx("Okuma Bölmesi")} items={[
                { label: tx("Sağ"), checked: layout.readingPane === "right", onClick: () => setLayout({ readingPane: "right" }) },
                { label: "Alt", checked: layout.readingPane === "bottom", onClick: () => setLayout({ readingPane: "bottom" }) },
                { label: tx("Kapalı"), checked: layout.readingPane === "off", onClick: () => setLayout({ readingPane: "off" }) },
              ]} />
            )}
          </Group>
          <Group label={tx("Geçerli Görünüm")}>
            <Big icon={RotateCcw} label={tx("Görünümü\nSıfırla")} onClick={() => setLayout({ readingPane: "right", folderPane: true, ribbonCollapsed: false })} />
          </Group>
          {view === "mail" && (
            <Group label={tx("Pencere")}>
              <Big icon={ExternalLink} label={tx("Yeni Pencerede\nAç")} disabled={!sel} onClick={() => currentMessage && popOut(currentMessage)} />
            </Group>
          )}
        </>
      )}
    </RibbonBar>
  );

  const onMessageMenu = (m: MessageSummary, x: number, y: number) => { select(m); setMenu({ m: { ...m, flags: { ...m.flags, read: true } }, x, y }); };
  const listInfo = view !== "mail" ? undefined
    : results || follows || filtered ? tx("Öğeler: {0}", visible.length.toLocaleString(LOCALE))
      : folder ? tx("Öğeler: {0}{1}", folder.total.toLocaleString(LOCALE), folder.unread ? tx("     Okunmamış: {0}", folder.unread.toLocaleString(LOCALE)) : "") : undefined;

  const navBar = (
    <nav className="module-nav" aria-label={tx("Modüller")}>
      <button className={view === "mail" && !follows ? "active" : ""} onClick={() => { setFollows(null); setView("mail"); }} title={tx("Posta (Ctrl+1)")} aria-label={tx("Posta")}><Mail size={20} strokeWidth={1.6} /></button>
      <button className={view === "calendar" ? "active" : ""} onClick={() => setView("calendar")} title={tx("Takvim (Ctrl+2)")} aria-label={tx("Takvim")}><CalendarDays size={20} strokeWidth={1.6} /></button>
      <button className={view === "mail" && follows ? "active" : ""} onClick={showFollowUps} title={tx("Görevler: takip için bayraklanmış iletiler")} aria-label={tx("Görevler")}><ListTodo size={20} strokeWidth={1.6} /></button>
    </nav>
  );

  return (
    <div className={`app${showRibbon ? "" : " backstage-open"}${showRibbon && !ribbonOpen ? " ribbon-min" : ""}`}>
      <TitleBar title={title} quick={(
        <>
          <button onClick={syncAll} title={tx("Tüm Klasörleri Gönder/Al (F9)")} aria-label={tx("Tüm Klasörleri\nGönder/Al")}><RefreshCw size={14} /></button>
          <button onClick={() => void openCompose("new")} disabled={accountList.length === 0} title={tx("Yeni E-posta (Ctrl+N)")} aria-label={tx("Yeni E-posta")}><MailPlus size={14} /></button>
        </>
      )} />
      {showRibbon && (
        <div className="ribbon" onMouseLeave={() => setRibbonPeek(false)}>
          <RibbonTabs tabs={tabs} active={activeTab} onTab={(id) => { setRibbonTab(id as RibbonTabId); if (layout.ribbonCollapsed) setRibbonPeek(true); }}
            onFile={() => setView("settings")} collapsed={layout.ribbonCollapsed}
            onToggle={() => { setLayout({ ribbonCollapsed: !layout.ribbonCollapsed }); setRibbonPeek(false); }} />
          {ribbonOpen && ribbonBody}
        </div>
      )}
      {startupError && accounts === undefined ? (
        <main className="welcome">
          <div className="welcome-card">
            <h1>{tx("Bir sorun var")}</h1>
            <p>{startupError}</p>
            <p className="muted">{tx("Ayrıntılar: %APPDATA%\\com.outlookrust.desktop\\logs\\rustlook.log")}</p>
            <div className="welcome-actions"><button className="primary" onClick={reloadAccounts}>{tx("Yeniden dene")}</button></div>
          </div>
        </main>
      ) : view === "settings" ? (
        <div className="backstage">
          <button className="backstage-back" onClick={() => setView("mail")} title={tx("Geri (Esc)")} aria-label={tx("Geri")}><ArrowLeft size={22} /></button>
          <Settings tab={tab} onTab={setTab} onAddAccount={() => setWizard(true)} toast={setToast} />
        </div>
      ) : view === "mail" && accountList.length === 0 && accounts !== undefined ? (
        <main className="welcome">
          <div className="welcome-card">
            <h1>{tx("Rustlook'a hoş geldiniz")}</h1>
            <p>{tx("Başlamak için bir e-posta hesabı ekleyin ya da eski Outlook PST dosyalarınızı içe aktarın. İkisini de sonra yapabilirsiniz.")}</p>
            <div className="welcome-actions">
              <button className="primary" onClick={() => setWizard(true)}>{tx("E-posta hesabı ekle")}</button>
              <button onClick={() => { setTab("import"); setView("settings"); }}>{tx("PST dosyası içe aktar")}</button>
            </div>
          </div>
        </main>
      ) : (
        <main className={`workspace${layout.folderPane ? "" : " no-folders"}`}>
          {layout.folderPane && (
            <aside className="nav-pane">
              {view === "mail" ? (
                <FolderPane
                  selected={showingFollows || results ? null : folder?.id ?? null}
                  onSelect={chooseFolder}
                  followActive={showingFollows}
                  onFollowUps={showFollowUps}
                  toast={setToast}
                  onDialog={setFolderDialog}
                  favorites={layout.favorites ?? []}
                  onToggleFavorite={toggleFavorite}
                />
              ) : (
                <MiniMonth weekStart={week} onWeek={setWeek} />
              )}
              {navBar}
            </aside>
          )}
          {view === "mail" ? (
            <div className={`mail reading-${layout.readingPane}`}>
              <section className="list-pane">
                <form className="list-search" onSubmit={search} role="search">
                  <input ref={searchRef} value={query} onChange={(e) => { setQuery(e.target.value); if (!e.target.value) setResults(null); }}
                    placeholder={tx("{0} ara (Ctrl+E)", SCOPE_LABEL[searchScope])} aria-label={tx("Ara")} />
                  <select className="search-scope" value={searchScope} onChange={(e) => changeScope(e.target.value as SearchScope)}
                    title={tx("Arama kapsamı")} aria-label={tx("Arama kapsamı")}>
                    <option value="folder">{tx("Geçerli klasör")}</option>
                    <option value="account">{tx("Geçerli posta kutusu")}</option>
                    <option value="all">{tx("Tüm posta kutuları")}</option>
                  </select>
                  {results ? (
                    <button type="button" onClick={() => { setResults(null); setQuery(""); }} title={tx("Aramayı kapat")} aria-label={tx("Aramayı kapat")}><X size={15} /></button>
                  ) : (
                    <button type="submit" title={tx("Ara")} aria-label={tx("Ara")}><Search size={15} /></button>
                  )}
                </form>
                <div className="list-head">
                  {results ? (
                    <span className="list-title">{tx("Arama sonuçları:")} {results.length.toLocaleString(LOCALE)}</span>
                  ) : follows ? (
                    <span className="list-title">{tx("Takip edilenler")}</span>
                  ) : (
                    <div className="list-filter" role="tablist" aria-label={tx("Filtre")}>
                      <button role="tab" aria-selected={filter === "all"} className={filter === "all" ? "active" : ""} onClick={() => setFilter("all")}>{tx("Tümü")}</button>
                      <button role="tab" aria-selected={filter === "unread"} className={filter === "unread" ? "active" : ""} onClick={() => setFilter("unread")}>{tx("Okunmamış")}</button>
                    </div>
                  )}
                  <span className="list-sort">{follows ? tx("Son tarihe göre") : tx("Tarihe göre")} ↓</span>
                </div>
                {follows ? (
                  <StaticList items={follows.map((f) => f.message)} selected={selected} onSelect={select} onMenu={(m, x, y) => setMenu({ m, x, y })}
                    due={Object.fromEntries(follows.map((f) => [f.message.id, f.due_at]))}
                    empty={tx("Takip için bayraklanmış ileti yok. Bir iletiye sağ tıklayıp “İzle” seçebilirsiniz.")} />
                ) : results ? (
                  <StaticList items={results} selected={selected} onSelect={select} onMenu={onMessageMenu} empty={tx("Sonuç bulunamadı.")} />
                ) : filtered ? (
                  <StaticList items={filtered} selected={selected} onSelect={select} onMenu={onMessageMenu} empty={tx("Bu klasörde okunmamış ileti yok.")} />
                ) : (
                  folder && <MessageList folderId={folder.id} total={folder.total} selected={selected} onSelect={select} listRef={listRef} onItems={setItems} onOpen={popOut}
                    onContext={onMessageMenu} />
                )}
              </section>
              {layout.readingPane !== "off" && <Reader messageId={selected} toast={setToast} tools={false} onReply={(a, id) => void openCompose(a, id)} />}
            </div>
          ) : (
            <CalendarWeek weekStart={week} onWeek={setWeek} />
          )}
          {!layout.folderPane && <div className="nav-floating">{navBar}</div>}
        </main>
      )}
      {update && (
        <div className="update-banner" role="status">
          Rustlook {update} {tx("hazır.")}
          <button className="primary" onClick={() => { setTab("update"); setView("settings"); setUpdate(null); }}>{tx("Güncellemeye git")}</button>
          <button className="ghost" onClick={() => setUpdate(null)} aria-label={tx("Kapat")}>✕</button>
        </div>
      )}
      <SyncStatus accounts={accountList} info={listInfo} open={syncPanel} onOpen={setSyncPanel} />
      {meeting && <MeetingDialog provider={meeting} accounts={accountList} accountId={folder?.account_id ?? null} onClose={() => setMeeting(null)} toast={setToast} />}
      {compose && <Compose request={compose} accounts={accountList} onClose={() => setCompose(null)} onSent={setToast} />}
      {!wizard && <AutocompleteImport accounts={accountList} toast={setToast} />}
      {wizard && <AccountWizard onClose={() => setWizard(false)} onAdded={(n) => { setToast(tx("“{0}” eklendi; iletiler indiriliyor.", n)); reloadAccounts(); setView("mail"); }} />}
      {menu && (
        <ContextMenu x={menu.x} y={menu.y} onClose={() => setMenu(null)} items={[
          [tx("Yeni pencerede aç"), () => popOut(menu.m)],
          null,
          [tx("Yanıtla"), () => void openCompose("reply", menu.m.id)],
          [tx("Tümünü yanıtla"), () => void openCompose("reply_all", menu.m.id)],
          [tx("İlet"), () => void openCompose("forward", menu.m.id)],
          null,
          [menu.m.flags.read ? tx("Okunmadı olarak işaretle") : tx("Okundu olarak işaretle"), () => void call({ cmd: "set_flags", args: { message_ids: [menu.m.id], change: { read: !menu.m.flags.read } } })],
          null,
          ...(Object.keys(QUICK_LABEL) as QuickFlag[]).map((q): MenuItem => [tx("İzle: {0}", QUICK_LABEL[q]), () => void setQuick([menu.m.id], q)]),
          [tx("İzle: Özel…"), () => void openCustom([menu.m.id], false)],
          [tx("Anımsatıcı ekle…"), () => void openCustom([menu.m.id], true)],
          ...(menu.m.flags.flagged ? [
            [tx("Tamamlandı olarak işaretle"), () => void completeFollowUp([menu.m.id])] as MenuItem,
            [tx("Bayrağı kaldır"), () => void clearFollowUp([menu.m.id])] as MenuItem,
          ] : []),
          null,
          [tx("Taşı…"), () => setMoving(menu.m)],
          [tx("Önemsiz E-posta'ya taşı"), () => void folderByRole(menu.m.account_id, "junk").then((j) => j
            ? call({ cmd: "move_messages", args: { message_ids: [menu.m.id], folder_id: j.id } }).then(() => setToast(tx("İleti “{0}” klasörüne taşındı.", j.name)))
            : setToast(tx("Bu hesapta Önemsiz E-posta klasörü yok."))).catch((e) => setToast(errorText(e)))],
          [tx("Sil"), () => void moveToTrash(menu.m)],
        ]} />
      )}
      {moving && (
        <MoveDialog accountId={moving.account_id} current={moving.folder_id} onClose={() => setMoving(null)}
          onMove={(f) => void call({ cmd: "move_messages", args: { message_ids: [moving.id], folder_id: f.id } })
            .then(() => setToast(tx("İleti “{0}” klasörüne taşındı.", f.name)))
            .catch((e) => setToast(errorText(e)))} />
      )}
      {folderDialog?.kind === "new" && (
        <PromptDialog title={folderDialog.parent ? tx("“{0}” altında yeni klasör", folderDialog.parent.name) : tx("Yeni klasör")} label={tx("Klasör adı")} ok={tx("Oluştur")}
          onClose={() => setFolderDialog(null)}
          onOk={async (name) => {
            try {
              await call({ cmd: "create_folder", args: { account_id: folderDialog.account, parent_id: folderDialog.parent?.id ?? null, name } });
              setToast(tx("“{0}” klasörü oluşturuldu.", name));
            } catch (e) {
              throw new Error(errorText(e));
            }
          }} />
      )}
      {folderDialog?.kind === "rename" && (
        <PromptDialog title={tx("Klasörü yeniden adlandır")} label={tx("Yeni ad")} initial={folderDialog.folder.name} ok={tx("Kaydet")}
          onClose={() => setFolderDialog(null)}
          onOk={async (name) => {
            try {
              await call({ cmd: "rename_folder", args: { folder_id: folderDialog.folder.id, name } });
              if (folder?.id === folderDialog.folder.id) setFolder({ ...folder, name });
            } catch (e) {
              throw new Error(errorText(e));
            }
          }} />
      )}
      {custom && <FollowUpDialog ids={custom.ids} current={custom.current} withReminder={custom.reminder} onClose={() => setCustom(null)} toast={setToast} />}
      <Reminders onOpen={(id) => { setView("mail"); setSelected(id); }} toast={setToast} />
      {toast && <div className="toast" role="status">{toast}</div>}
    </div>
  );
}
