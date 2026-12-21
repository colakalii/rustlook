// Ayrı ileti penceresi (Outlook'ta iletiye çift tıklama): üstte şerit
// (Yanıtla, Tümünü yanıtla, İlet, Sil, Taşı, Önemsiz, Okunmadı, Takip,
// Yazdır, Önceki/Sonraki), altında okuma bölmesi.

import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowDown, ArrowUp, Ban, CheckCircle2, Flag, FlagOff, FolderInput, Forward, Mail, MailOpen, Printer, Reply, ReplyAll, Trash2 } from "lucide-react";
import { call, onEvent } from "../bridge/client";
import type { AccountSummary, FolderView, MessageSummary, MessageView } from "../bridge/contract";
import { windowAction } from "../bridge/native";
import { Compose, type ComposeMode, type ComposeRequest } from "./Compose";
import { MoveDialog } from "./FolderPane";
import { clearFollowUp, completeFollowUp, QUICK_LABEL, setQuick, type QuickFlag } from "./FollowUp";
import { Big, Drop, Group, RibbonBar, RibbonTabs, Small, Stack, type DropItem } from "./Ribbon";
import { TitleBar } from "./TitleBar";
import { Reader } from "./Reader";

import { tx } from "../i18n";
/** Klasördeki komşu ileti (en çok 2.000 ileti taranır). */

/** Klasördeki komşu ileti (en çok 2.000 ileti taranır). */
async function neighbour(m: MessageSummary, step: 1 | -1): Promise<MessageSummary | null> {
  let cursor: string | null = null;
  let previous: MessageSummary | null = null;
  for (let page = 0; page < 10; page += 1) {
    const reply: { items: MessageSummary[]; next: string | null } = await call({
      cmd: "list_messages", args: { folder_id: m.folder_id, limit: 200, ...(cursor ? { cursor } : {}) },
    });
    const items = reply.items;
    const at = items.findIndex((x) => x.id === m.id);
    if (at >= 0) {
      if (step === -1) return at > 0 ? items[at - 1] ?? null : previous;
      if (at + 1 < items.length) return items[at + 1] ?? null;
      if (!reply.next) return null;
      const more: { items: MessageSummary[] } = await call({ cmd: "list_messages", args: { folder_id: m.folder_id, limit: 1, cursor: reply.next } });
      return more.items[0] ?? null;
    }
    previous = items[items.length - 1] ?? previous;
    if (!reply.next) return null;
    cursor = reply.next;
  }
  return null;
}

async function folderByRole(accountId: string, role: string): Promise<FolderView | undefined> {
  const folders: FolderView[] = await call({ cmd: "list_folders", args: { account_id: accountId } });
  return folders.find((f) => f.role === role);
}

export function MessageWindow({ initialId }: { initialId: string }) {
  const [id, setId] = useState(initialId);
  const [summary, setSummary] = useState<MessageSummary | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [compose, setCompose] = useState<ComposeRequest | null>(null);
  const [accounts, setAccounts] = useState<AccountSummary[]>([]);
  const [moving, setMoving] = useState(false);
  const leaving = useRef<string | null>(null);

  useEffect(() => { void call({ cmd: "list_accounts" }).then(setAccounts).catch(() => undefined); }, []);
  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 4000);
    return () => window.clearTimeout(t);
  }, [toast]);
  useEffect(() => {
    document.title = summary ? `${summary.subject || tx("(konu yok)")} - Rustlook` : "Rustlook";
  }, [summary]);
  // Outlook gibi: açılan ileti okundu olur.
  useEffect(() => {
    if (summary && !summary.flags.read && summary.id === id) {
      void call({ cmd: "set_flags", args: { message_ids: [id], change: { read: true } } }).catch(() => undefined);
    }
  }, [summary, id]);
  // İleti başka yerden silinirse pencere kapanır.
  useEffect(() => onEvent((e) => {
    if (e.event === "changed" && e.data.type === "folder_changed" && (e.data as { removed?: string[] }).removed?.includes(id) && leaving.current !== id) void windowAction("close");
  }), [id]);

  const reply = useCallback(async (mode: ComposeMode) => {
    const source: MessageView = await call({ cmd: "open_message", args: { message_id: id } });
    setCompose({ mode, source, accountId: source.summary.account_id });
  }, [id]);

  /** Taşıdıktan sonra Outlook gibi sonraki iletiye geçer; yoksa pencere kapanır. */

  /** Taşıdıktan sonra Outlook gibi sonraki iletiye geçer; yoksa pencere kapanır. */
  const moveTo = useCallback(async (folder: FolderView) => {
    if (!summary) return;
    const m = summary;
    const next = (await neighbour(m, 1)) ?? (await neighbour(m, -1));
    leaving.current = m.id;
    await call({ cmd: "move_messages", args: { message_ids: [m.id], folder_id: folder.id } });
    if (next) setId(next.id);
    else await windowAction("close");
  }, [summary]);

  const remove = useCallback(async () => {
    if (!summary) return;
    const trash = await folderByRole(summary.account_id, "trash");
    if (!trash || trash.id === summary.folder_id) return setToast(tx("Silinmiş Öğeler klasörü bulunamadı."));
    await moveTo(trash);
  }, [summary, moveTo]);

  const junk = useCallback(async () => {
    if (!summary) return;
    const folder = await folderByRole(summary.account_id, "junk");
    if (!folder) return setToast(tx("Bu hesapta Önemsiz E-posta klasörü yok."));
    if (folder.id === summary.folder_id) {
      const inbox = await folderByRole(summary.account_id, "inbox");
      if (inbox) { await moveTo(inbox); setToast(tx("İleti Gelen Kutusu'na taşındı (önemsiz değil).")); }
      return;
    }
    await moveTo(folder);
  }, [summary, moveTo]);

  const go = useCallback(async (step: 1 | -1) => {
    if (!summary) return;
    const m = await neighbour(summary, step);
    if (m) setId(m.id);
    else setToast(step === 1 ? tx("Bu klasörde sonraki ileti yok.") : tx("Bu klasörde önceki ileti yok."));
  }, [summary]);

  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (compose || moving) return;
      const target = e.target as HTMLElement;
      if (["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) || target.isContentEditable) return;
      const key = e.key.toLowerCase();
      if (e.key === "Escape") void windowAction("close");
      else if (e.ctrlKey && e.shiftKey && key === "r") void reply("reply_all");
      else if (e.ctrlKey && key === "r") void reply("reply");
      else if (e.ctrlKey && key === "f") void reply("forward");
      else if (e.ctrlKey && key === "p") void window.print();
      else if (e.key === "Delete") void remove();
      else if ((e.ctrlKey && e.key === ".") || (e.altKey && e.key === "ArrowDown")) void go(1);
      else if ((e.ctrlKey && e.key === ",") || (e.altKey && e.key === "ArrowUp")) void go(-1);
      else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [compose, moving, reply, remove, go]);

  const read = summary?.flags.read ?? true;
  const ids = summary ? [summary.id] : [];
  const flagged = summary?.flags.flagged ?? false;
  const followItems: DropItem[] = [
    ...(Object.keys(QUICK_LABEL) as QuickFlag[]).map((q): DropItem => ({ label: QUICK_LABEL[q], icon: Flag, onClick: () => void setQuick(ids, q) })),
    null,
    { label: tx("Tamamlandı olarak işaretle"), icon: CheckCircle2, onClick: () => void completeFollowUp(ids), disabled: !flagged },
    { label: tx("Bayrağı kaldır"), icon: FlagOff, onClick: () => void clearFollowUp(ids), disabled: !flagged },
  ];
  return (
    <div className="msg-window">
      <TitleBar title={summary ? tx("{0} - İleti", summary.subject || tx("(konu yok)")) : tx("Yükleniyor…")} />
      <div className="ribbon">
        <RibbonTabs tabs={[{ id: "message", label: tx("İleti") }]} active="message" onTab={() => undefined} onFile={() => undefined}
          collapsed={false} onToggle={() => undefined} />
        <RibbonBar>
          <Group label={tx("Sil")}>
            <Stack>
              <Small icon={Ban} label={tx("Önemsiz")} onClick={() => void junk()} disabled={!summary} title={tx("Önemsiz E-posta klasörüne taşı")} />
            </Stack>
            <Big icon={Trash2} label={tx("Sil")} onClick={() => void remove()} disabled={!summary} title={tx("Sil (Delete)")} />
          </Group>
          <Group label={tx("Yanıtla")}>
            <Big icon={Reply} label={tx("Yanıtla")} onClick={() => void reply("reply")} disabled={!summary} title={tx("Yanıtla (Ctrl+R)")} />
            <Big icon={ReplyAll} label={tx("Tümünü\nYanıtla")} onClick={() => void reply("reply_all")} disabled={!summary} title={tx("Tümünü Yanıtla (Ctrl+Shift+R)")} />
            <Big icon={Forward} label={tx("İlet")} onClick={() => void reply("forward")} disabled={!summary} title={tx("İlet (Ctrl+F)")} />
          </Group>
          <Group label={tx("Taşı")}>
            <Big icon={FolderInput} label={tx("Taşı")} onClick={() => setMoving(true)} disabled={!summary} title={tx("Başka bir klasöre taşı")} />
          </Group>
          <Group label={tx("Etiketler")}>
            <Stack>
              <Small icon={read ? Mail : MailOpen} label={read ? tx("Okunmadı İşaretle") : tx("Okundu İşaretle")} disabled={!summary}
                onClick={() => summary && void call({ cmd: "set_flags", args: { message_ids: [summary.id], change: { read: !read } } })} />
              <Drop icon={Flag} label={tx("İzle")} tone="#c2410c" disabled={!summary} items={followItems} />
            </Stack>
          </Group>
          <Group label={tx("Yazdır")}>
            <Big icon={Printer} label={tx("Yazdır")} onClick={() => window.print()} disabled={!summary} title={tx("Yazdır (Ctrl+P)")} />
          </Group>
          <Group label={tx("Gezinti")}>
            <Big icon={ArrowUp} label={tx("Önceki\nÖğe")} onClick={() => void go(-1)} disabled={!summary} title={tx("Önceki ileti (Ctrl+,)")} />
            <Big icon={ArrowDown} label={tx("Sonraki\nÖğe")} onClick={() => void go(1)} disabled={!summary} title={tx("Sonraki ileti (Ctrl+.)")} />
          </Group>
        </RibbonBar>
      </div>
      <main className="msg-body">
        <Reader messageId={id} toast={setToast} tools={false} onSummary={setSummary} />
      </main>
      {compose && <Compose request={compose} accounts={accounts} onClose={() => setCompose(null)} onSent={setToast} />}
      {moving && summary && (
        <MoveDialog accountId={summary.account_id} current={summary.folder_id} onClose={() => setMoving(false)}
          onMove={(f) => void moveTo(f).catch((e) => setToast(String(e instanceof Error ? e.message : e)))} />
      )}
      {toast && <div className="toast" role="status">{toast}</div>}
    </div>
  );
}
