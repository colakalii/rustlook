// "Toplantı oluştur": Google Meet (Google Takvim) veya Teams (Microsoft 365)
// toplantısı. Etkinlik sağlayıcının takviminde oluşturulur, davetleri
// katılımcılara sağlayıcı gönderir; kopyası Rustlook takvimine eklenir.
// İlk kullanımda tarayıcıda bir kez izin istenir.

import { useEffect, useState } from "react";
import { Copy, ExternalLink, Video } from "lucide-react";
import { call } from "../bridge/client";
import type { AccountSummary, MeetingCreated, MeetingProvider } from "../bridge/contract";
import { useQuery } from "../bridge/useQuery";
import { RecipientInput } from "./RecipientInput";

import { tx } from "../i18n";
export const PROVIDER_LABEL: Record<MeetingProvider, string> = { google_meet: "Google Meet", teams: "Microsoft Teams" };

const pad = (n: number) => String(n).padStart(2, "0");
const dateValue = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
const timeValue = (d: Date) => `${pad(d.getHours())}:${pad(d.getMinutes())}`;

/** Bir sonraki yarım saat (Outlook'taki gibi). */

/** Bir sonraki yarım saat (Outlook'taki gibi). */
function nextSlot(from = Date.now()): Date {
  const d = new Date(from);
  d.setSeconds(0, 0);
  d.setMinutes(d.getMinutes() < 30 ? 30 : 60);
  return d;
}

/** "Ad <adres>; adres2" → adresler. */

/** "Ad <adres>; adres2" → adresler. */
export function addresses(value: string): string[] {
  return value.split(/[;,]/).map((part) => {
    const m = /<([^>]+)>/.exec(part);
    return (m ? m[1]! : part).trim();
  }).filter(Boolean);
}

const DURATIONS: [number, string][] = [[15, "15 dakika"], [30, "30 dakika"], [45, "45 dakika"], [60, "1 saat"], [90, "1,5 saat"], [120, "2 saat"], [180, "3 saat"]];

export function MeetingDialog({ provider: initialProvider, accounts, accountId, start: initialStart, onClose, toast }: {
  provider: MeetingProvider; accounts: AccountSummary[]; accountId: string | null; start?: number | null;
  onClose: () => void; toast: (t: string) => void;
}) {
  const usable = accounts;
  const [provider, setProvider] = useState<MeetingProvider>(initialProvider);
  const [account, setAccount] = useState(accountId ?? usable[0]?.id ?? "");
  const first = nextSlot(initialStart ?? Date.now());
  const [subject, setSubject] = useState("");
  const [date, setDate] = useState(dateValue(first));
  const [time, setTime] = useState(timeValue(first));
  const [minutes, setMinutes] = useState(30);
  const [to, setTo] = useState("");
  const [description, setDescription] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [created, setCreated] = useState<MeetingCreated | null>(null);
  const { data: status } = useQuery({ query: "none" }, () => call({ cmd: "meeting_status" }), []);
  const current = status ? (provider === "google_meet" ? status.google : status.teams) : null;

  useEffect(() => { setError(null); }, [provider]);

  const startMs = new Date(`${date}T${time}`).getTime();

  async function create() {
    setError(null);
    if (Number.isNaN(startMs)) { setError(tx("Geçerli bir tarih ve saat girin.")); return; }
    setBusy(true);
    try {
      const result = await call({ cmd: "create_meeting", args: {
        provider, account_id: account || null,
        request: { subject, start: startMs, end: startMs + minutes * 60_000, attendees: addresses(to), description: description.trim() || null },
      } });
      setCreated(result);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  async function copy(text: string) {
    try { await navigator.clipboard.writeText(text); toast(tx("Toplantı bağlantısı kopyalandı.")); } catch { toast(text); }
  }
  const open = (url: string) => void call({ cmd: "open_meeting_url", args: { url } }).catch((e: unknown) => toast(e instanceof Error ? e.message : String(e)));

  const sentTo = addresses(to);
  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") onClose(); e.stopPropagation(); }}>
      <section className="dialog meeting-dialog" role="dialog" aria-label={tx("Toplantı oluştur")}>
        <header className="dialog-head">
          <h2><Video size={18} strokeWidth={1.6} /> {created ? tx("Toplantı oluşturuldu") : tx("{0} toplantısı", PROVIDER_LABEL[provider])}</h2>
          <button className="ghost" onClick={onClose} aria-label={tx("Kapat")}>✕</button>
        </header>
        {created ? (
          <div className="form">
            <p>
              {sentTo.length > 0
                ? <>{tx("Davet {0} katılımcıya {1} üzerinden gönderildi.", sentTo.length, provider === "google_meet" ? tx("Google Takvim") : "Microsoft 365")}</>
                : <>{tx("Toplantı takviminize eklendi. Bağlantıyı paylaşarak kişileri davet edebilirsiniz.")}</>}
              {created.event_id ? tx(" Rustlook takviminde de görünür.") : ""}
            </p>
            <label><span>{tx("Toplantı bağlantısı")}</span>
              <div className="meeting-link">
                <input readOnly value={created.join_url} onFocus={(e) => e.currentTarget.select()} />
                <button onClick={() => void copy(created.join_url)} title={tx("Kopyala")}><Copy size={14} /> {tx("Kopyala")}</button>
              </div>
            </label>
            <footer className="dialog-foot">
              <button className="primary" onClick={() => open(created.join_url)}><Video size={14} /> {tx("Toplantıya katıl")}</button>
              {created.web_link && <button className="ghost" onClick={() => open(created.web_link!)}><ExternalLink size={14} /> {tx("Takvimde aç")}</button>}
              <button className="ghost" onClick={onClose}>{tx("Kapat")}</button>
            </footer>
          </div>
        ) : (
          <form className="form" onSubmit={(e) => { e.preventDefault(); void create(); }}>
            <div className="meeting-providers" role="radiogroup" aria-label={tx("Toplantı türü")}>
              {(["google_meet", "teams"] as MeetingProvider[]).map((p) => (
                <label key={p} className={`check${provider === p ? " active" : ""}`}>
                  <input type="radio" name="provider" checked={provider === p} onChange={() => setProvider(p)} /> {PROVIDER_LABEL[p]}
                </label>
              ))}
            </div>
            {current && !current.available && (
              <p className="form-error" role="alert">
                {provider === "google_meet"
                  ? tx("Google istemcisi ayarlı değil. Dosya → Hesaplar → “Google ile oturum açma” bölümünden ayarlayın.")
                  : tx("Teams için Microsoft uygulama kimliği gerekli. Dosya → Hesaplar → “Teams toplantıları” bölümünden girin.")}
              </p>
            )}
            <label><span>{tx("Konu")}</span><input autoFocus value={subject} onChange={(e) => setSubject(e.target.value)} placeholder={tx("Toplantı konusu")} /></label>
            <div className="meeting-when">
              <label><span>{tx("Tarih")}</span><input type="date" value={date} onChange={(e) => setDate(e.target.value)} /></label>
              <label><span>{tx("Başlangıç")}</span><input type="time" step={300} value={time} onChange={(e) => setTime(e.target.value)} /></label>
              <label><span>{tx("Süre")}</span>
                <select value={minutes} onChange={(e) => setMinutes(Number(e.target.value))}>
                  {DURATIONS.map(([m, l]) => <option key={m} value={m}>{l}</option>)}
                </select>
              </label>
            </div>
            <label><span>{tx("Katılımcılar")}</span>
              <RecipientInput value={to} onChange={setTo} accountId={account} placeholder={tx("ad@firma.com; ...")} />
            </label>
            <label><span>{tx("Açıklama")}</span><textarea rows={4} value={description} onChange={(e) => setDescription(e.target.value)} /></label>
            {usable.length > 1 && (
              <label><span>{tx("Rustlook takvimi ve öneriler için hesap")}</span>
                <select value={account} onChange={(e) => setAccount(e.target.value)}>
                  {usable.map((a) => <option key={a.id} value={a.id}>{a.display_name} &lt;{a.email_address}&gt;</option>)}
                </select>
              </label>
            )}
            {busy && (
              <p className="hint">{current?.connected ? tx("Toplantı oluşturuluyor…") : tx("Tarayıcıda açılan sayfada hesabınızı seçip izin verin. Bu yalnız ilk seferde istenir.")}</p>
            )}
            {error && <div className="form-error" role="alert">{error}</div>}
            <footer className="dialog-foot">
              <button className="primary" type="submit" disabled={busy || !subject.trim() || current?.available === false}>
                {busy ? tx("Oluşturuluyor…") : tx("Toplantı oluştur")}
              </button>
              <button className="ghost" type="button" onClick={onClose}>{tx("Vazgeç")}</button>
            </footer>
          </form>
        )}
      </section>
    </div>
  );
}
