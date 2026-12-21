// Yazma penceresi: yeni ileti, yanıtla, tümünü yanıtla, ilet.
// Gönderilen ileti önce Giden Kutusu'na yazılır; bağlantı yoksa bile kaybolmaz.

import { useEffect, useMemo, useRef, useState } from "react";
import { EyeOff, Paperclip, PenLine, Send } from "lucide-react";
import { BridgeFailure, call } from "../bridge/client";
import type { AccountSummary, EmailAddress, MessageView } from "../bridge/contract";
import { confirmAction, pickFiles, shellSettings, type ShellSettings } from "../bridge/native";
import { cleanHtml, composeHtml, htmlToText } from "./signature";
import { RecipientInput } from "./RecipientInput";

import { LOCALE, tx } from "../i18n";
export type ComposeMode = "new" | "reply" | "reply_all" | "forward";
export interface ComposeRequest { mode: ComposeMode; source?: MessageView | null; accountId?: string | null; to?: string }

const fmt = (a: EmailAddress) => (a.name ? `${a.name} <${a.address}>` : a.address);
const split = (s: string) => s.split(/[;,]/).map((x) => x.trim()).filter(Boolean);
const fileName = (p: string) => p.split(/[\\/]/).pop() ?? p;

function plainText(view: MessageView): string {
  if (view.text) return view.text;
  if (!view.html) return "";
  const doc = new DOMParser().parseFromString(view.html, "text/html");
  doc.querySelectorAll("style").forEach((n) => n.remove());
  return (doc.body.innerText || doc.body.textContent || "").replace(/\n{3,}/g, "\n\n").trim();
}

function prefix(subject: string, p: string) {
  return subject.toLocaleLowerCase(LOCALE).startsWith(p.toLocaleLowerCase(LOCALE)) ? subject : `${p} ${subject}`;
}

function initial(req: ComposeRequest, accounts: AccountSummary[]) {
  const src = req.source;
  const accountId = req.accountId ?? src?.summary.account_id ?? accounts[0]?.id ?? "";
  const me = accounts.find((a) => a.id === accountId)?.email_address.toLowerCase();
  if (!src || req.mode === "new") return { accountId, to: req.to ?? "", cc: "", subject: "", body: "", quoted: "" };
  const s = src.summary;
  const date = new Date(s.received_at).toLocaleString(LOCALE, { dateStyle: "long", timeStyle: "short" });
  const header = [tx("-------- Özgün ileti --------"), tx("Kimden: {0}", s.from ? fmt(s.from) : ""), tx("Tarih: {0}", date), tx("Konu: {0}", s.subject)].join("\n");
  const quoted = `\n\n${header}\n\n${plainText(src)}`;
  if (req.mode === "forward") return { accountId, to: "", cc: "", subject: prefix(s.subject, tx("İLT:")), body: "", quoted };
  const r = src.recipients;
  const replyTo = (r.reply_to.length ? r.reply_to : r.from.length ? r.from : s.from ? [s.from] : []).map(fmt);
  const others = req.mode === "reply_all"
    ? [...r.to, ...r.cc].filter((a) => a.address.toLowerCase() !== me && !replyTo.some((x) => x.includes(a.address))).map(fmt)
    : [];
  return { accountId, to: replyTo.join("; "), cc: others.join("; "), subject: prefix(s.subject, tx("YNT:")), body: "", quoted };
}

export function Compose({ request, accounts, onClose, onSent }: {
  request: ComposeRequest; accounts: AccountSummary[]; onClose: () => void; onSent: (text: string) => void;
}) {
  const sendable = accounts.filter((a) => !/@(outlookrust|rustlook)\.local$/.test(a.email_address));
  const start = useMemo(() => initial(request, sendable), [request]); // eslint-disable-line react-hooks/exhaustive-deps
  const [accountId, setAccountId] = useState(start.accountId);
  const [to, setTo] = useState(start.to);
  const [cc, setCc] = useState(start.cc);
  const [bcc, setBcc] = useState("");
  const [showBcc, setShowBcc] = useState(false);
  const [subject, setSubject] = useState(start.subject);
  const [body, setBody] = useState(start.body);
  const [quoted, setQuoted] = useState(start.quoted);
  const [shell, setShell] = useState<ShellSettings | null>(null);
  const [sigId, setSigId] = useState<string | null>(null);
  const [sigTouched, setSigTouched] = useState(false);
  useEffect(() => void shellSettings().then(setShell).catch(() => undefined), []);
  // Outlook gibi: hesabın varsayılan imzası (yeni ileti / yanıt-iletme ayrı).
  useEffect(() => {
    if (!shell || sigTouched) return;
    const defaults = shell.signature_defaults[accountId];
    const wanted = request.mode === "new" ? defaults?.new_message : defaults?.reply;
    setSigId(wanted && shell.signatures.some((x) => x.id === wanted) ? wanted : null);
  }, [shell, accountId, request.mode, sigTouched]);
  const signature = shell?.signatures.find((x) => x.id === sigId) ?? null;
  const [files, setFiles] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const first = useRef<HTMLInputElement>(null);
  const bodyRef = useRef<HTMLTextAreaElement>(null);
  const dirty = to !== start.to || subject !== start.subject || body !== start.body || files.length > 0;

  useEffect(() => {
    if (request.mode === "reply" || request.mode === "reply_all") {
      bodyRef.current?.focus();
      bodyRef.current?.setSelectionRange(0, 0);
    } else first.current?.focus();
  }, [request.mode]);

  async function send() {
    setError(null);
    if (!accountId) return setError(tx("Önce bir e-posta hesabı ekleyin."));
    setBusy(true);
    try {
      await call({ cmd: "send_message", args: { draft: {
        account_id: accountId, to: split(to), cc: split(cc), bcc: split(bcc), subject,
        body_text: signature ? `${body}\n\n${htmlToText(signature.html)}${quoted}` : `${body}${quoted}`,
        body_html: signature ? composeHtml(body, cleanHtml(signature.html), quoted) : null,
        reply_to: request.mode === "reply" || request.mode === "reply_all" ? request.source?.summary.id ?? null : null,
        forward_of: request.mode === "forward" ? request.source?.summary.id ?? null : null, attachments: files,
      } } });
      onSent(tx("İleti Giden Kutusu'na alındı; gönderilince Gönderilmiş Öğeler'e taşınacak."));
      onClose();
    } catch (e) {
      setError(e instanceof BridgeFailure ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  async function close() {
    if (!dirty || (await confirmAction(tx("İleti gönderilmedi. Pencere kapatılsın mı?")))) onClose();
  }

  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => {
      if (e.key === "Escape") void close();
      if (e.key === "Enter" && e.ctrlKey && !busy) void send();
      e.stopPropagation();
    }}>
      <section className="dialog compose" role="dialog" aria-label={tx("Yeni ileti")}>
        <header className="dialog-head">
          <h2>{{ new: tx("Yeni ileti"), reply: tx("Yanıtla"), reply_all: tx("Tümünü yanıtla"), forward: tx("İlet") }[request.mode]}</h2>
          <button className="ghost" onClick={() => void close()} aria-label={tx("Kapat")}>✕</button>
        </header>
        <div className="compose-ribbon" role="toolbar" aria-label={tx("İleti")}>
          <button className="r-small" onClick={() => void pickFiles({ multiple: true, title: tx("Eklenecek dosyalar") }).then((p) => setFiles([...new Set([...files, ...p])]))}>
            <Paperclip size={16} strokeWidth={1.75} aria-hidden /><span>{tx("Dosya Ekle")}</span>
          </button>
          <label className="r-small sig-pick"><PenLine size={16} strokeWidth={1.75} aria-hidden /><span>{tx("İmza")}</span>
            <select value={sigId ?? ""} onChange={(e) => { setSigTouched(true); setSigId(e.target.value || null); }}>
              <option value="">(yok)</option>
              {(shell?.signatures ?? []).map((x) => <option key={x.id} value={x.id}>{x.name}</option>)}
            </select>
          </label>
          <button className={`r-small${showBcc ? " on" : ""}`} onClick={() => setShowBcc(!showBcc)}><EyeOff size={16} strokeWidth={1.75} aria-hidden /><span>{tx("Gizli")}</span></button>
        </div>
        <div className="compose-head">
          <button className="send-big" disabled={busy} onClick={() => void send()} title={tx("Gönder (Ctrl+Enter)")}>
            <Send size={26} strokeWidth={1.5} aria-hidden /><span>{busy ? tx("Gönderiliyor…") : tx("Gönder")}</span>
          </button>
          <div className="fields">
            <label><span>{tx("Kimden")}</span>
              <select value={accountId} onChange={(e) => setAccountId(e.target.value)}>
                {sendable.map((a) => <option key={a.id} value={a.id}>{a.display_name} &lt;{a.email_address}&gt;</option>)}
              </select>
            </label>
            <label><span>Kime…</span><RecipientInput inputRef={first} value={to} onChange={setTo} accountId={accountId} placeholder={tx("ad@ornek.com; ikinci@ornek.com")} /></label>
            <label><span>Bilgi…</span><RecipientInput value={cc} onChange={setCc} accountId={accountId} /></label>
            {showBcc && <label><span>Gizli…</span><RecipientInput value={bcc} onChange={setBcc} accountId={accountId} /></label>}
            <label><span>{tx("Konu")}</span><input value={subject} onChange={(e) => setSubject(e.target.value)} /></label>
          </div>
        </div>
        {(files.length > 0 || request.mode === "forward") && (
          <ul className="chips">
            {request.mode === "forward" && <li className="chip fixed">{tx("✉ Özgün ileti (.eml)")}</li>}
            {files.map((f) => (
              <li key={f} className="chip" title={f}>{fileName(f)}
                <button onClick={() => setFiles(files.filter((x) => x !== f))} aria-label={tx("{0} ekini kaldır", fileName(f))}>✕</button>
              </li>
            ))}
          </ul>
        )}
        <div className="compose-body">
          <textarea ref={bodyRef} className="body" value={body} onChange={(e) => setBody(e.target.value)} spellCheck aria-label={tx("İleti")} />
          {signature && (
            <div className="sig-preview" title={tx("İmza (Ayarlar → İmzalar'dan düzenlenir)")} dangerouslySetInnerHTML={{ __html: cleanHtml(signature.html) }} />
          )}
          {quoted && (
            <details className="quoted" open={request.mode === "forward"}>
              <summary>{tx("Özgün ileti")}</summary>
              <textarea value={quoted} onChange={(e) => setQuoted(e.target.value)} aria-label={tx("Özgün ileti")} />
            </details>
          )}
        </div>
        {error && <div className="form-error" role="alert">{error}</div>}
        <footer className="dialog-foot">
          <span className="hint">{tx("En fazla 25 MB ek · Gönder: Ctrl+Enter")}</span>
          <button className="ghost" onClick={() => void close()}>{tx("Vazgeç")}</button>
        </footer>
      </section>
    </div>
  );
}
