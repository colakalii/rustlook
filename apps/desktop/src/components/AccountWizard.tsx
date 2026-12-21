// Hesap ekleme sihirbazı: adres + parola → bilinen sağlayıcı ayarları
// önerilir → bağlantı sınanır → hesap kaydedilir ve eşitleme başlar.
// Varsayılan sağlayıcı Gmail'dir; Gmail adresleri için tarayıcıda Google ile
// oturum açma (parolasız, OAuth) da sunulur.

import { useState } from "react";
import { BridgeFailure, call } from "../bridge/client";
import type { AccountDraft, Endpoint, Security } from "../bridge/contract";

import { tx } from "../i18n";
type Kind = AccountDraft["kind"];
interface Preset { imap?: Endpoint; pop3?: Endpoint; smtp: Endpoint; note?: string }

const tls = (host: string, port: number): Endpoint => ({ host, port, security: "tls" });
const starttls = (host: string, port = 587): Endpoint => ({ host, port, security: "start_tls" });

// Yaygın sağlayıcılar. Gmail/Outlook.com/iCloud/Yahoo uygulama parolası ister.
const PRESETS: Record<string, Preset> = {
  "gmail.com": { imap: tls("imap.gmail.com", 993), pop3: tls("pop.gmail.com", 995), smtp: tls("smtp.gmail.com", 465), note: tx("Gmail parola ile girişte Google hesabınızdaki “uygulama şifresi”ni ister (iki adımlı doğrulama açık olmalı). Parolasız giriş için önceki adımda “Google ile oturum aç”ı kullanın.") },
  "googlemail.com": { imap: tls("imap.gmail.com", 993), pop3: tls("pop.gmail.com", 995), smtp: starttls("smtp.gmail.com") },
  "outlook.com": { imap: tls("outlook.office365.com", 993), pop3: tls("outlook.office365.com", 995), smtp: starttls("smtp-mail.outlook.com"), note: tx("Outlook.com/Hotmail parola ile oturum açmayı kısıtlayabilir; reddedilirse Microsoft hesabınızdan uygulama parolası oluşturun.") },
  "hotmail.com": { imap: tls("outlook.office365.com", 993), pop3: tls("outlook.office365.com", 995), smtp: starttls("smtp-mail.outlook.com") },
  "live.com": { imap: tls("outlook.office365.com", 993), pop3: tls("outlook.office365.com", 995), smtp: starttls("smtp-mail.outlook.com") },
  "yandex.com": { imap: tls("imap.yandex.com", 993), pop3: tls("pop.yandex.com", 995), smtp: tls("smtp.yandex.com", 465) },
  "yandex.com.tr": { imap: tls("imap.yandex.com", 993), pop3: tls("pop.yandex.com", 995), smtp: tls("smtp.yandex.com", 465) },
  "yahoo.com": { imap: tls("imap.mail.yahoo.com", 993), pop3: tls("pop.mail.yahoo.com", 995), smtp: tls("smtp.mail.yahoo.com", 465), note: tx("Yahoo için hesap güvenliği ayarlarından uygulama parolası oluşturun.") },
  "icloud.com": { imap: tls("imap.mail.me.com", 993), smtp: starttls("smtp.mail.me.com"), note: tx("iCloud için Apple Kimliği ayarlarından uygulamaya özel parola oluşturun.") },
  "me.com": { imap: tls("imap.mail.me.com", 993), smtp: starttls("smtp.mail.me.com") },
};

const DEFAULT_DOMAIN = "gmail.com";

/** Alan adı yazılmadıysa Gmail varsayılır: "deniz" → "deniz@gmail.com". */

/** Alan adı yazılmadıysa Gmail varsayılır: "deniz" → "deniz@gmail.com". */
function withDefaultDomain(email: string): string {
  const trimmed = email.trim();
  return trimmed && !trimmed.includes("@") ? `${trimmed}@${DEFAULT_DOMAIN}` : trimmed;
}


/** "2024-01-31" → yerel gece yarısı (epoch ms). */


/** "2024-01-31" → yerel gece yarısı (epoch ms). */
function dateToMs(value: string): number | null {
  if (!value) return null;
  const [y, m, d] = value.split("-").map(Number);
  return y && m && d ? new Date(y, m - 1, d).getTime() : null;
}

const GMAIL = PRESETS["gmail.com"]!;

/** Bilinen tüketici sağlayıcıları dışında (ör. Google Workspace alan adları)
 *  varsayılan sunucular Gmail'inkidir; farklıysa kullanıcı elle değiştirir. */

/** Bilinen tüketici sağlayıcıları dışında (ör. Google Workspace alan adları)
 *  varsayılan sunucular Gmail'inkidir; farklıysa kullanıcı elle değiştirir. */
function guess(email: string, kind: Kind): { incoming: Endpoint; smtp: Endpoint; note?: string } {
  const domain = email.split("@")[1]?.trim().toLowerCase() || DEFAULT_DOMAIN;
  const preset = PRESETS[domain];
  const p = preset ?? GMAIL;
  const incoming = kind === "pop3_smtp" ? p.pop3 ?? p.imap! : p.imap ?? p.pop3!;
  return {
    incoming,
    smtp: p.smtp,
    note: preset ? preset.note : tx("Gmail / Google Workspace sunucu ayarları kullanıldı. E-postanız başka bir sağlayıcıdaysa sunucu adlarını onun verdiği ayarlarla değiştirin. Google Workspace için parola yerine uygulama şifresi gerekir."),
  };
}

/** Google'a ait olmadığı kesin bilinen alan adları (Google ile oturum açma gizlenir). */

/** Google'a ait olmadığı kesin bilinen alan adları (Google ile oturum açma gizlenir). */
const NOT_GOOGLE = new Set(Object.keys(PRESETS).filter((d) => d !== "gmail.com" && d !== "googlemail.com"));
const mayBeGoogle = (email: string) => !NOT_GOOGLE.has(email.split("@")[1]?.trim().toLowerCase() ?? "");

function EndpointFields({ label, value, onChange }: { label: string; value: Endpoint; onChange: (e: Endpoint) => void }) {
  return (
    <fieldset className="endpoint">
      <legend>{label}</legend>
      <label className="grow"><span>{tx("Sunucu")}</span><input value={value.host} onChange={(e) => onChange({ ...value, host: e.target.value.trim() })} /></label>
      <label className="port"><span>{tx("Port")}</span><input inputMode="numeric" value={value.port || ""} onChange={(e) => onChange({ ...value, port: Number(e.target.value.replace(/\D/g, "")) || 0 })} /></label>
      <label><span>{tx("Güvenlik")}</span>
        <select value={value.security} onChange={(e) => onChange({ ...value, security: e.target.value as Security })}>
          <option value="tls">SSL/TLS</option>
          <option value="start_tls">STARTTLS</option>
        </select>
      </label>
    </fieldset>
  );
}

export function AccountWizard({ onClose, onAdded }: { onClose: () => void; onAdded: (name: string) => void }) {
  const [step, setStep] = useState<1 | 2>(1);
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [kind, setKind] = useState<Kind>("imap_smtp");
  const [username, setUsername] = useState("");
  const [incoming, setIncoming] = useState<Endpoint>(tls("imap.gmail.com", 993));
  const [smtp, setSmtp] = useState<Endpoint>(tls("smtp.gmail.com", 465));
  const [leave, setLeave] = useState(true);
  const [days, setDays] = useState<string>("");
  // Sunucudan silme her zaman kapalı başlar; kullanıcı bilerek açmalıdır.
  const [autoDelete, setAutoDelete] = useState(false);
  const [since, setSince] = useState<string>("");
  const [googleWaiting, setGoogleWaiting] = useState(false);
  const [note, setNote] = useState<string | undefined>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  function next() {
    setError(null);
    const address = withDefaultDomain(email);
    if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(address)) return setError(tx("Geçerli bir e-posta adresi girin."));
    if (!password) return setError(tx("Parolayı girin (Gmail için uygulama şifresi) ya da “Google ile oturum aç”ı kullanın."));
    setEmail(address);
    const g = guess(address, kind);
    setIncoming(g.incoming);
    setSmtp(g.smtp);
    setNote(g.note);
    setUsername(address);
    setStep(2);
  }

  async function signInWithGoogle() {
    setError(null);
    const address = withDefaultDomain(email);
    if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(address)) return setError(tx("Google hesabınızın e-posta adresini girin."));
    setEmail(address);
    setGoogleWaiting(true);
    try {
      await call({ cmd: "add_google_account", args: { display_name: name.trim(), email: address } });
      onAdded(name.trim() || address);
      onClose();
    } catch (e) {
      setError(e instanceof BridgeFailure ? e.message : String(e));
    } finally {
      setGoogleWaiting(false);
    }
  }

  function changeKind(k: Kind) {
    setKind(k);
    if (step === 2) setIncoming(guess(email, k).incoming);
  }

  async function add() {
    setError(null);
    setBusy(true);
    const draft: AccountDraft = {
      kind, display_name: name.trim(), email_address: email.trim(), username: username.trim(), incoming, smtp,
      pop3: { leave_on_server: leave, delete_after_days: leave && autoDelete && Number(days) > 0 ? Number(days) : null },
      pop3_since: kind === "pop3_smtp" ? dateToMs(since) : null,
    };
    try {
      await call({ cmd: "add_account", args: { draft, password } });
      onAdded(name.trim() || email.trim());
      onClose();
    } catch (e) {
      const failure = e instanceof BridgeFailure ? e : null;
      setError(failure?.error.code === "auth_required"
        ? tx("Sunucu oturum açmayı reddetti. Kullanıcı adı ve parolayı (gerekiyorsa uygulama parolasını) denetleyin. ({0})", failure.message)
        : failure?.error.code === "network"
          ? tx("Sunucuya bağlanılamadı. Sunucu adı, port ve güvenlik ayarını denetleyin. ({0})", failure.message)
          : failure?.message ?? String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") onClose(); e.stopPropagation(); }}>
      <section className="dialog wizard" role="dialog" aria-label={tx("Hesap ekle")}>
        <header className="dialog-head">
          <h2>{tx("Hesap ekle")}</h2>
          <span className="steps">{tx("Adım")} {step} / 2</span>
          <button className="ghost" onClick={onClose} aria-label={tx("Kapat")}>✕</button>
        </header>
        {step === 1 ? (
          <form className="form" onSubmit={(e) => { e.preventDefault(); next(); }}>
            <label><span>{tx("Adınız")}</span><input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder={tx("Gönderdiğiniz iletilerde görünür")} /></label>
            <label><span>{tx("E-posta adresi")}</span><input value={email} onChange={(e) => setEmail(e.target.value)} placeholder={tx("adiniz@gmail.com")} /></label>
            {kind === "imap_smtp" && mayBeGoogle(withDefaultDomain(email)) && (
              <div className="google-signin">
                <button type="button" className="google" disabled={googleWaiting} onClick={() => void signInWithGoogle()}>
                  <span className="g-mark" aria-hidden="true">G</span>
                  {googleWaiting ? tx("Tarayıcıda izin bekleniyor…") : tx("Google ile oturum aç (Gmail / Google Workspace)")}
                </button>
                <small className="muted">{googleWaiting ? tx("Açılan tarayıcı sekmesinde hesabınızı seçip izin verin; sonra buraya dönün.") : tx("Parola gerekmez; tarayıcıda Google hesabınızla izin verirsiniz.")}</small>
              </div>
            )}
            <label><span>{tx("Parola")}</span><input type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="off" placeholder={mayBeGoogle(withDefaultDomain(email)) ? tx("Google uygulama şifresi") : ""} /></label>
            <div className="radio-row" role="radiogroup" aria-label={tx("Hesap türü")}>
              <label><input type="radio" checked={kind === "imap_smtp"} onChange={() => changeKind("imap_smtp")} /> IMAP <small>{tx("klasörler sunucuyla eşitlenir (önerilen)")}</small></label>
              <label><input type="radio" checked={kind === "pop3_smtp"} onChange={() => changeKind("pop3_smtp")} /> POP3 <small>{tx("iletiler bu bilgisayara indirilir")}</small></label>
            </div>
            <p className="hint">{tx("Parola veritabanına yazılmaz; Windows Kimlik Bilgisi Yöneticisi'nde saklanır.")}</p>
            {error && <div className="form-error" role="alert">{error}</div>}
            <footer className="dialog-foot">
              <button className="primary" type="submit">{tx("İleri")}</button>
              <button className="ghost" type="button" onClick={onClose}>{tx("Vazgeç")}</button>
            </footer>
          </form>
        ) : (
          <form className="form" onSubmit={(e) => { e.preventDefault(); void add(); }}>
            {note && <div className="notice">{note}</div>}
            <div className="radio-row" role="radiogroup" aria-label={tx("Hesap türü")}>
              <label><input type="radio" checked={kind === "imap_smtp"} onChange={() => changeKind("imap_smtp")} /> IMAP</label>
              <label><input type="radio" checked={kind === "pop3_smtp"} onChange={() => changeKind("pop3_smtp")} /> POP3</label>
            </div>
            <EndpointFields label={kind === "pop3_smtp" ? tx("Gelen posta (POP3)") : tx("Gelen posta (IMAP)")} value={incoming} onChange={setIncoming} />
            <EndpointFields label={tx("Giden posta (SMTP)")} value={smtp} onChange={setSmtp} />
            <label><span>{tx("Kullanıcı adı")}</span><input value={username} onChange={(e) => setUsername(e.target.value)} /></label>
            {kind === "pop3_smtp" && (
              <div className="pop3-policy">
                <label className="check"><input type="checkbox" checked={leave} onChange={(e) => setLeave(e.target.checked)} /> {tx("İletilerin bir kopyasını sunucuda bırak")}</label>
                {leave && (
                  <label className="check inline">
                    <input type="checkbox" checked={autoDelete} onChange={(e) => { setAutoDelete(e.target.checked); if (e.target.checked && !days) setDays("30"); }} />
                    {tx("Sunucudan")} <input className="days" inputMode="numeric" value={days} disabled={!autoDelete} onChange={(e) => setDays(e.target.value.replace(/\D/g, ""))} placeholder="—" /> {tx("gün sonra sil")}
                    <small className="muted"> {tx("(kapalı önerilir: sunucudaki posta hiç silinmez)")}</small>
                  </label>
                )}
                <label className="inline">{tx("Şu tarihten eski iletileri indirme:")} <input type="date" value={since} max={new Date().toISOString().slice(0, 10)} onChange={(e) => setSince(e.target.value)} /> {since && <button type="button" className="link" onClick={() => setSince("")}>temizle</button>}</label>
                <small className="muted">{tx("Boş bırakılırsa sunucudaki tüm iletiler indirilir. Atlanan eski iletiler sunucuda kalır, silinmez.")}</small>
              </div>
            )}
            {error && <div className="form-error" role="alert">{error}</div>}
            <footer className="dialog-foot">
              <button className="primary" type="submit" disabled={busy}>{busy ? tx("Bağlantı sınanıyor…") : tx("Sına ve ekle")}</button>
              <button className="ghost" type="button" onClick={() => setStep(1)} disabled={busy}>{tx("Geri")}</button>
            </footer>
          </form>
        )}
      </section>
    </div>
  );
}
