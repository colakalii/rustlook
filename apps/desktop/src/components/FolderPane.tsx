import { useCallback, useEffect, useState } from "react";
import type { LucideIcon } from "lucide-react";
import { Archive, ChevronDown, ChevronRight, FileText, Flag, Folder, Inbox, Mails, Send, ShieldAlert, Trash2, Upload } from "lucide-react";
import { BridgeFailure, call, onEvent } from "../bridge/client";
import type { AccountStatus, AccountSummary, FolderView } from "../bridge/contract";
import { confirmAction } from "../bridge/native";
import { STATE_LABEL } from "./Settings";
import { useQuery } from "../bridge/useQuery";
import { ContextMenu, type MenuItem } from "./ContextMenu";

import { LOCALE, tx } from "../i18n";
export const ORDER: Record<string, number> = { inbox: 0, drafts: 1, sent: 2, outbox: 3, archive: 4, custom: 5, junk: 6, trash: 7, all: 8 };

/** Sürükle-bırak ile taşınan iletilerin veri türü. */

/** Sürükle-bırak ile taşınan iletilerin veri türü. */
export const DRAG_TYPE = "application/x-rustlook-messages";

const message = (e: unknown) => (e instanceof BridgeFailure ? e.message : String(e));

/** Klasörleri ağaç sırasıyla (girintili) düzleştirir. */

/** Klasörleri ağaç sırasıyla (girintili) düzleştirir. */
export function flatten(list: FolderView[]): { folder: FolderView; depth: number }[] {
  const sorted = [...list].sort((a, b) => (ORDER[a.role] ?? 9) - (ORDER[b.role] ?? 9) || a.name.localeCompare(b.name, LOCALE));
  const out: { folder: FolderView; depth: number }[] = [];
  const seen = new Set<string>();
  const walk = (parent: string | null, depth: number) => {
    for (const f of sorted.filter((x) => (x.parent_id ?? null) === parent)) {
      if (seen.has(f.id)) continue;
      seen.add(f.id);
      out.push({ folder: f, depth });
      walk(f.id, depth + 1);
    }
  };
  walk(null, 0);
  // Üstü listede olmayan (yetim) klasörler de görünsün.
  for (const f of sorted) if (!seen.has(f.id)) out.push({ folder: f, depth: 0 });
  return out;
}

/** Klasör işlemi penceresi (şeritten veya sağ tıktan açılır; App çizer). */

/** Klasör işlemi penceresi (şeritten veya sağ tıktan açılır; App çizer). */
export type FolderDialog = { kind: "new"; account: string; parent: FolderView | null } | { kind: "rename"; folder: FolderView };

const ICON: Record<string, LucideIcon> = {
  inbox: Inbox, drafts: FileText, sent: Send, outbox: Upload, archive: Archive, junk: ShieldAlert, trash: Trash2, all: Mails,
};
export const folderIcon = (role: string): LucideIcon => ICON[role] ?? Folder;

// Daraltılmış klasör/hesap düğümleri bu makinede hatırlanır.
const COLLAPSED_KEY = "rustlook.collapsed";
function loadCollapsed(): Set<string> {
  try { return new Set(JSON.parse(localStorage.getItem(COLLAPSED_KEY) ?? "[]") as string[]); } catch { return new Set(); }
}

/** Klasörü siler (onaylı). */

/** Klasörü siler (onaylı). */
export async function deleteFolderAsk(f: FolderView, toast: (t: string) => void) {
  const text = f.is_remote
    ? tx("“{0}” klasörü ve alt klasörleri sunucudan da silinsin mi?", f.name)
    : tx("“{0}” klasörü ve alt klasörleri silinsin mi? İçindeki iletiler Silinmiş Öğeler'e taşınır.", f.name);
  if (!(await confirmAction(text))) return;
  try {
    await call({ cmd: "delete_folder", args: { folder_id: f.id } });
    toast(tx("“{0}” silindi.", f.name));
  } catch (e) {
    toast(message(e));
  }
}

/** Klasördeki tüm iletileri okundu işaretler. */

/** Klasördeki tüm iletileri okundu işaretler. */
export async function markFolderRead(f: FolderView, toast: (t: string) => void) {
  try {
    const n = await call({ cmd: "mark_folder_read", args: { folder_id: f.id } });
    toast(n ? tx("{0} ileti okundu işaretlendi.", n.toLocaleString(LOCALE)) : tx("Okunmamış ileti yok."));
  } catch (e) {
    toast(message(e));
  }
}

interface PaneProps {
  selected: string | null;
  onSelect: (f: FolderView) => void;
  toast: (t: string) => void;
  onDialog: (d: FolderDialog) => void;
  favorites: string[];
  onToggleFavorite: (f: FolderView) => void;
}

function FolderRow({ f, depth, selected, hasChildren, collapsed, onToggle, onSelect, onMenu, toast, label }: {
  f: FolderView; depth: number; selected: boolean; hasChildren: boolean; collapsed: boolean; onToggle: () => void;
  onSelect: () => void; onMenu: (x: number, y: number) => void; toast: (t: string) => void; label?: string;
}) {
  const [over, setOver] = useState(false);
  const Icon = folderIcon(f.role);
  async function drop(e: React.DragEvent) {
    e.preventDefault();
    setOver(false);
    const ids = JSON.parse(e.dataTransfer.getData(DRAG_TYPE) || "[]") as string[];
    if (!ids.length) return;
    try {
      await call({ cmd: "move_messages", args: { message_ids: ids, folder_id: f.id } });
      toast(tx("{0} “{1}” klasörüne taşındı.", ids.length === 1 ? tx("İleti") : tx("{0} ileti", ids.length), f.name));
    } catch (err) {
      toast(message(err));
    }
  }
  const count = f.role === "drafts" || f.role === "outbox" ? f.total : f.unread;
  return (
    <li>
      <div
        className={`folder${selected ? " active" : ""}${f.unread ? " has-unread" : ""}${over ? " drop" : ""}`}
        style={{ paddingLeft: 6 + depth * 14 }}
        role="treeitem" aria-selected={selected} aria-expanded={hasChildren ? !collapsed : undefined} tabIndex={0}
        onClick={onSelect}
        onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onSelect(); } }}
        onContextMenu={(e) => { e.preventDefault(); onMenu(e.clientX, e.clientY); }}
        onDragOver={(e) => { if (e.dataTransfer.types.includes(DRAG_TYPE)) { e.preventDefault(); e.dataTransfer.dropEffect = "move"; setOver(true); } }}
        onDragLeave={() => setOver(false)}
        onDrop={(e) => void drop(e)}
        title={f.is_remote ? f.name : tx("{0} (yalnız bu bilgisayarda)", f.name)}
      >
        <span className="twisty" onClick={(e) => { if (hasChildren) { e.stopPropagation(); onToggle(); } }} aria-hidden>
          {hasChildren ? (collapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />) : null}
        </span>
        <Icon size={15} strokeWidth={1.75} className="folder-icon" aria-hidden />
        <span className="name">{label ?? f.name}</span>
        {count > 0 && <span className={`count${f.role === "drafts" || f.role === "outbox" ? " total" : ""}`}>{f.role === "drafts" || f.role === "outbox" ? `[${count.toLocaleString(LOCALE)}]` : count.toLocaleString(LOCALE)}</span>}
      </div>
    </li>
  );
}

function folderMenu(f: FolderView | null, account: string, p: PaneProps): MenuItem[] {
  return [
    [f ? tx("Yeni klasör (alt klasör)…") : tx("Yeni klasör…"), () => p.onDialog({ kind: "new", account, parent: f })],
    ...(f && f.role === "custom" ? [
      [tx("Klasörü yeniden adlandır…"), () => p.onDialog({ kind: "rename", folder: f })] as MenuItem,
      [tx("Klasörü sil"), () => void deleteFolderAsk(f, p.toast)] as MenuItem,
    ] : []),
    ...(f ? [
      null,
      [tx("Tümünü okundu olarak işaretle"), () => void markFolderRead(f, p.toast)] as MenuItem,
      [p.favorites.includes(f.id) ? tx("Sık Kullanılanlardan kaldır") : tx("Sık Kullanılanlarda göster"), () => p.onToggleFavorite(f)] as MenuItem,
    ] : []),
  ];
}

function AccountFolders({ account, status, pane, collapsed, toggle, onFolders }: {
  account: AccountSummary; status?: AccountStatus; pane: PaneProps; collapsed: Set<string>; toggle: (id: string) => void;
  onFolders: (account: string, list: FolderView[]) => void;
}) {
  const { data } = useQuery({ query: "folders", id: account.id }, () => call({ cmd: "list_folders", args: { account_id: account.id } }), [account.id]);
  useEffect(() => { if (data) onFolders(account.id, data); }, [data, account.id, onFolders]);
  const [menu, setMenu] = useState<{ x: number; y: number; folder: FolderView | null } | null>(null);
  const rows = flatten(data ?? []);
  const parents = new Set((data ?? []).map((f) => f.parent_id).filter((x): x is string => !!x));
  // Daraltılmış bir üst klasörün altındakiler gizlenir.
  const visible: typeof rows = [];
  let hideBelow: number | null = null;
  for (const r of rows) {
    if (hideBelow !== null && r.depth > hideBelow) continue;
    hideBelow = null;
    visible.push(r);
    if (collapsed.has(r.folder.id)) hideBelow = r.depth;
  }
  const closed = collapsed.has(account.id);
  return (
    <section className="account">
      <h2 title={`${account.display_name} — ${account.email_address}`} onClick={() => toggle(account.id)}
        onContextMenu={(e) => { e.preventDefault(); setMenu({ x: e.clientX, y: e.clientY, folder: null }); }}>
        {closed ? <ChevronRight size={14} aria-hidden /> : <ChevronDown size={14} aria-hidden />}
        <span className="account-name">{account.email_address}</span>
        {status && <span className={`dot state-${status.state}`} title={`${STATE_LABEL[status.state]}${status.detail ? `: ${status.detail}` : ""}`} aria-label={STATE_LABEL[status.state]} />}
      </h2>
      {!closed && (
        <ul role="tree">
          {visible.map(({ folder: f, depth }) => (
            <FolderRow key={f.id} f={f} depth={depth} selected={f.id === pane.selected} hasChildren={parents.has(f.id)}
              collapsed={collapsed.has(f.id)} onToggle={() => toggle(f.id)} onSelect={() => pane.onSelect(f)}
              onMenu={(x, y) => setMenu({ x, y, folder: f })} toast={pane.toast} />
          ))}
        </ul>
      )}
      {menu && <ContextMenu x={menu.x} y={menu.y} items={folderMenu(menu.folder, account.id, pane)} onClose={() => setMenu(null)} />}
    </section>
  );
}

export function FolderPane(props: PaneProps & { followActive?: boolean; onFollowUps?: () => void }) {
  const { followActive, onFollowUps, ...pane } = props;
  const { data } = useQuery({ query: "none" }, () => call({ cmd: "list_accounts" }), []);
  const [statuses, setStatuses] = useState<Record<string, AccountStatus>>({});
  const [collapsed, setCollapsed] = useState<Set<string>>(loadCollapsed);
  const [folders, setFolders] = useState<Record<string, FolderView[]>>({});
  const [favMenu, setFavMenu] = useState<{ x: number; y: number; folder: FolderView } | null>(null);
  useEffect(() => {
    void call({ cmd: "account_statuses" }).then((list) => setStatuses(Object.fromEntries(list.map((x) => [x.account_id, x]))));
    return onEvent((e) => {
      if (e.event === "account_status") setStatuses((s) => ({ ...s, [e.data.account_id]: e.data }));
    });
  }, []);
  const toggle = (id: string) => setCollapsed((c) => {
    const next = new Set(c);
    if (next.has(id)) next.delete(id); else next.add(id);
    localStorage.setItem(COLLAPSED_KEY, JSON.stringify([...next]));
    return next;
  });
  const onFolders = useCallback((account: string, list: FolderView[]) => setFolders((all) => ({ ...all, [account]: list })), []);
  const all = Object.values(folders).flat();
  const favs = pane.favorites.map((id) => all.find((f) => f.id === id)).filter((f): f is FolderView => !!f);
  const multi = (data ?? []).length > 1;
  const accountOf = (f: FolderView) => (data ?? []).find((a) => a.id === f.account_id);
  return (
    <nav className="folders" aria-label={tx("Klasörler")}>
      <section className="account favorites">
        <h2 onClick={() => toggle("favorites")}>
          {collapsed.has("favorites") ? <ChevronRight size={14} aria-hidden /> : <ChevronDown size={14} aria-hidden />}
          <span className="account-name">{tx("Sık Kullanılanlar")}</span>
        </h2>
        {!collapsed.has("favorites") && (
          <ul role="tree">
            {favs.map((f) => (
              <FolderRow key={f.id} f={f} depth={0} selected={f.id === pane.selected && !followActive} hasChildren={false} collapsed={false}
                onToggle={() => undefined} onSelect={() => pane.onSelect(f)} onMenu={(x, y) => setFavMenu({ x, y, folder: f })} toast={pane.toast}
                label={multi ? `${f.name} - ${accountOf(f)?.display_name ?? ""}` : undefined} />
            ))}
            {onFollowUps && (
              <li>
                <div className={`folder${followActive ? " active" : ""}`} role="treeitem" tabIndex={0} onClick={onFollowUps}
                  onKeyDown={(e) => { if (e.key === "Enter") onFollowUps(); }} title={tx("Takip için bayraklanmış tüm iletiler (son tarihe göre)")}>
                  <span className="twisty" aria-hidden />
                  <Flag size={15} strokeWidth={1.75} className="folder-icon flag-glyph" aria-hidden />
                  <span className="name">{tx("Takip edilenler")}</span>
                </div>
              </li>
            )}
            {favs.length === 0 && !onFollowUps && <li className="muted small fav-empty">{tx("Klasöre sağ tıklayıp “Sık Kullanılanlarda göster” seçin.")}</li>}
          </ul>
        )}
      </section>
      {(data ?? []).map((a) => (
        <AccountFolders key={a.id} account={a} status={statuses[a.id]} pane={pane} collapsed={collapsed} toggle={toggle} onFolders={onFolders} />
      ))}
      {favMenu && <ContextMenu x={favMenu.x} y={favMenu.y} items={folderMenu(favMenu.folder, favMenu.folder.account_id, pane)} onClose={() => setFavMenu(null)} />}
    </nav>
  );
}

/** "Klasöre taşı" penceresi: hesabın klasörleri arasından seçilir. */

/** "Klasöre taşı" penceresi: hesabın klasörleri arasından seçilir. */
export function MoveDialog({ accountId, current, onMove, onClose }: {
  accountId: string; current: string; onMove: (folder: FolderView) => void; onClose: () => void;
}) {
  const { data } = useQuery({ query: "folders", id: accountId }, () => call({ cmd: "list_folders", args: { account_id: accountId } }), [accountId]);
  const [filter, setFilter] = useState("");
  const rows = flatten(data ?? []).filter(({ folder }) =>
    folder.id !== current && folder.role !== "outbox" && folder.name.toLocaleLowerCase(LOCALE).includes(filter.toLocaleLowerCase(LOCALE)));
  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") onClose(); e.stopPropagation(); }}>
      <section className="dialog small" role="dialog" aria-label={tx("Klasöre taşı")}>
        <header className="dialog-head"><h2>{tx("Klasöre taşı")}</h2><button className="ghost" onClick={onClose} aria-label={tx("Kapat")}>✕</button></header>
        <div className="form">
          <input autoFocus placeholder={tx("Klasör ara")} value={filter} onChange={(e) => setFilter(e.target.value)} aria-label={tx("Klasör ara")} />
          <ul className="pick-list">
            {rows.map(({ folder, depth }) => (
              <li key={folder.id}><button style={{ paddingLeft: 10 + (filter ? 0 : depth * 14) }} onClick={() => { onMove(folder); onClose(); }}>{folder.name}</button></li>
            ))}
            {rows.length === 0 && <li className="muted">{tx("Klasör bulunamadı.")}</li>}
          </ul>
        </div>
      </section>
    </div>
  );
}
