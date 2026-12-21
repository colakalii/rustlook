// Okuma bölmesi. Gövde, çekirdekte temizlenmiş HTML'dir; yine de ikinci bir
// savunma katmanı olarak betiksiz `sandbox` iframe ve sıkı CSP içinde gösterilir.

import { useEffect, useRef, useState } from "react";
import { Forward, Reply, ReplyAll } from "lucide-react";
import { call, onEvent } from "../bridge/client";
import { BridgeFailure } from "../bridge/client";
import type { AttachmentInfo, EmailAddress, FollowUpView, MessageSummary, MessageView } from "../bridge/contract";
import { clearFollowUp, completeFollowUp, dueText, FollowUpMenu } from "./FollowUp";
import { openAttachment, pickFolder, pickSavePath } from "../bridge/native";
import { useQuery } from "../bridge/useQuery";

import { LOCALE, tx } from "../i18n";
// Ayrı yazılır: tek dosyalık derlemede üst belgenin CSP'si sanılmasın.
const CSP_HEADER = ["Content", "Security", "Policy"].join("-");

function document(html: string, allowRemote: boolean) {
  const img = allowRemote ? "data: olr-blob: https: http:" : "data: olr-blob:";
  return `<!doctype html><html><head><meta charset="utf-8">
<meta http-equiv="${CSP_HEADER}" content="default-src 'none'; img-src ${img}; style-src 'unsafe-inline'; font-src data:">
<base target="_blank"><style>html{color-scheme:light}body{margin:0;padding:4px 2px;font:14px/1.55 "Segoe UI",system-ui,sans-serif;color:#1d232b;overflow-wrap:anywhere}a{color:#1f5fbf}</style>
</head><body>${html}</body></html>`;
}

function size(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toLocaleString(LOCALE, { maximumFractionDigits: 1 })} MB`;
}

const people = (list: EmailAddress[]) => list.map((a) => a.name || a.address).join("; ");

function icon(a: AttachmentInfo) {
  const ext = (a.filename ?? "").split(".").pop()?.toLowerCase() ?? "";
  if (a.content_type.startsWith("image/")) return "🖼";
  if (ext === "pdf") return "📕";
  if (["doc", "docx", "rtf", "odt"].includes(ext)) return "📘";
  if (["xls", "xlsx", "csv", "ods"].includes(ext)) return "📗";
  if (["ppt", "pptx", "odp"].includes(ext)) return "📙";
  if (["zip", "rar", "7z", "gz"].includes(ext)) return "🗜";
  if (ext === "eml" || a.content_type === "message/rfc822") return "✉";
  return "📄";
}

function joinPath(dir: string, name: string) {
  const sep = dir.includes("\\") || /^[A-Za-z]:/.test(dir) ? "\\" : "/";
  return dir.replace(/[\\/]+$/, "") + sep + name.replace(/[<>:"/\\|?*\u0000-\u001f]/g, "_");
}

export type ReplyAction = "reply" | "reply_all" | "forward";

export function Reader({ messageId, toast, tools = true, onSummary, onReply }: {
  messageId: string | null; toast: (t: string) => void; tools?: boolean; onSummary?: (s: MessageSummary | null) => void;
  /** Verilirse başlıkta klasik Outlook'taki gibi Yanıtla / Tümünü yanıtla / İlet düğmeleri gösterilir. */
  /** Verilirse başlıkta klasik Outlook'taki gibi Yanıtla / Tümünü yanıtla / İlet düğmeleri gösterilir. */
  onReply?: (action: ReplyAction, messageId: string) => void;
}) {
  const [allowRemote, setAllowRemote] = useState(false);
  useEffect(() => setAllowRemote(false), [messageId]);
  const { data, error } = useQuery<MessageView | null>(
    messageId ? { query: "message", id: messageId } : { query: "none" },
    () => (messageId ? call({ cmd: "open_message", args: { message_id: messageId, allow_remote_images: allowRemote } }) : Promise.resolve(null)),
    [messageId, allowRemote],
  );
  const [follow, setFollow] = useState<FollowUpView | null>(null);
  useEffect(() => {
    if (!messageId) return setFollow(null);
    let live = true;
    const load = () => void call({ cmd: "get_follow_up", args: { message_id: messageId } }).then((f) => { if (live) setFollow(f); }).catch(() => undefined);
    load();
    const stop = onEvent((e) => {
      if (e.event === "resync" || (e.event === "changed" && ["tasks_changed", "reminders_changed", "folder_changed"].includes(e.data.type))) load();
    });
    return () => { live = false; stop(); };
  }, [messageId]);
  useEffect(() => { onSummary?.(data?.summary ?? null); }, [data, onSummary]);
  const frame = useRef<HTMLIFrameElement>(null);
  const [frameHeight, setFrameHeight] = useState(300);

  if (!messageId) return <div className="reader empty-reader">{tx("Okumak için bir e-posta seçin.")}</div>;
  if (error) return <div className="reader empty-reader">{tx("Açılamadı:")} {error}</div>;
  if (!data) return <div className="reader empty-reader">{tx("Yükleniyor…")}</div>;
  const { summary } = data;
  const files = data.attachments.filter((a) => !a.inline);
  const failed = (e: unknown) => toast(e instanceof BridgeFailure ? e.message : e instanceof Error ? e.message : String(e));
  async function openFile(a: AttachmentInfo) {
    try { await openAttachment(summary.id, a.id, a.filename ?? "ek"); } catch (e) { failed(e); }
  }
  async function saveOne(a: AttachmentInfo) {
    const path = await pickSavePath(a.filename ?? "ek");
    if (!path) return;
    try {
      await call({ cmd: "save_attachment", args: { message_id: summary.id, attachment_id: a.id, path } });
      toast(tx("Kaydedildi: {0}", path));
    } catch (e) { failed(e); }
  }
  async function saveAll() {
    const dir = await pickFolder(tx("Eklerin kaydedileceği klasör"));
    if (!dir) return;
    let saved = 0;
    const used = new Set<string>();
    for (const a of files) {
      let name = a.filename ?? "ek";
      for (let n = 2; used.has(name.toLowerCase()); n += 1) name = (a.filename ?? "ek").replace(/(\.[^.]*)?$/, ` (${n})$1`);
      used.add(name.toLowerCase());
      try { await call({ cmd: "save_attachment", args: { message_id: summary.id, attachment_id: a.id, path: joinPath(dir, name) } }); saved += 1; } catch (e) { failed(e); }
    }
    toast(tx("{0} ek kaydedildi: {1}", saved, dir));
  }
  return (
    <article className="reader anim-in" key={messageId}>
      <header>
        <h1>{summary.subject || tx("(konu yok)")}</h1>
        <div className="meta">
          <span className="avatar" aria-hidden>{(summary.from?.name ?? "?").slice(0, 1)}</span>
          <div>
            <div className="sender">{summary.from?.name} <span className="address">&lt;{summary.from?.address}&gt;</span></div>
            <div className="date">{new Date(summary.received_at).toLocaleString(LOCALE, { dateStyle: "full", timeStyle: "short" })}</div>
          </div>
          {onReply && <div className="reader-actions" role="toolbar" aria-label={tx("Yanıt")}>
            <button onClick={() => onReply("reply", summary.id)} title={tx("Yanıtla (Ctrl+R)")}><Reply size={16} aria-hidden />{tx("Yanıtla")}</button>
            <button onClick={() => onReply("reply_all", summary.id)} title={tx("Tümünü Yanıtla (Ctrl+Shift+R)")}><ReplyAll size={16} aria-hidden />{tx("Tümünü Yanıtla")}</button>
            <button onClick={() => onReply("forward", summary.id)} title={tx("İlet (Ctrl+F)")}><Forward size={16} aria-hidden />{tx("İlet")}</button>
          </div>}
          {tools && <div className="reader-tools">
            <button onClick={() => void call({ cmd: "set_flags", args: { message_ids: [summary.id], change: { read: !summary.flags.read } } })} title="Ctrl+Q / Ctrl+U">
              {summary.flags.read ? tx("Okunmadı işaretle") : tx("Okundu işaretle")}
            </button>
            <FollowUpMenu ids={[summary.id]} flagged={summary.flags.flagged} toast={toast} />
          </div>}
        </div>
        {(data.recipients.to.length > 0 || data.recipients.cc.length > 0) && (
          <div className="recipients">
            {data.recipients.to.length > 0 && <div><span>{tx("Kime:")}</span> {people(data.recipients.to)}</div>}
            {data.recipients.cc.length > 0 && <div><span>{tx("Bilgi:")}</span> {people(data.recipients.cc)}</div>}
          </div>
        )}
      </header>
      {follow && !follow.completed && summary.flags.flagged && (
        <div className="follow-banner" role="status">
          <span className="flag-glyph" aria-hidden>⚑</span>
          <span>{tx("Takip:")} {dueText(follow.due_at)}{follow.reminder_at ? tx(" · Anımsatıcı: {0}", dueText(follow.reminder_at)) : ""}</span>
          <button className="link" onClick={() => void completeFollowUp([summary.id]).then(() => toast(tx("Tamamlandı olarak işaretlendi.")))}>{tx("Tamamlandı")}</button>
          <button className="link" onClick={() => void clearFollowUp([summary.id])}>{tx("Bayrağı kaldır")}</button>
        </div>
      )}
      {follow?.completed && !summary.flags.flagged && (
        <div className="follow-banner done" role="status"><span aria-hidden>✓</span><span>{tx("Takip tamamlandı.")}</span></div>
      )}
      {files.length > 0 && (
        <div className="attachments-bar">
          <ul className="attachments" aria-label={tx("Ekler")}>
            {files.map((a: AttachmentInfo) => (
              <li key={a.id}>
                <button className="att-open" title={tx("Aç — sağ tıklayınca kaydet")}
                  onClick={() => void openFile(a)}
                  onContextMenu={(e) => { e.preventDefault(); void saveOne(a); }}>
                  <span className="att-icon" aria-hidden>{icon(a)}</span>
                  <span className="att-text"><span className="att-name">{a.filename ?? tx("adsız ek")}</span>
                    <span className="att-size">{size(a.size_bytes)}</span></span>
                </button>
                <button className="att-save" title={tx("Farklı kaydet…")} aria-label={tx("{0} kaydet", a.filename ?? "ek")} onClick={() => void saveOne(a)}>⭳</button>
              </li>
            ))}
          </ul>
          {files.length > 1 && <button className="link" onClick={() => void saveAll()}>{tx("Tüm ekleri kaydet (")}{files.length})</button>}
        </div>
      )}
      {data.blocked_remote_images > 0 && (
        <div className="notice">
          {tx("Gizliliğiniz için")} {data.blocked_remote_images} {tx("harici görsel engellendi.")}
          <button onClick={() => setAllowRemote(true)}>{tx("Görselleri göster")}</button>
        </div>
      )}
      {data.html !== null ? (
        <iframe
          ref={frame}
          title={tx("E-posta içeriği")}
          sandbox="allow-same-origin allow-popups allow-popups-to-escape-sandbox"
          srcDoc={document(data.html, allowRemote)}
          style={{ height: frameHeight }}
          onLoad={() => {
            const doc = frame.current?.contentDocument;
            if (doc) setFrameHeight(Math.max(120, doc.documentElement.scrollHeight + 8));
          }}
        />
      ) : (
        <pre className="plain">{data.text}</pre>
      )}
      {data.truncated && <div className="notice">{tx("İleti çok büyük; ilk 4 MB gösteriliyor.")}</div>}
    </article>
  );
}
