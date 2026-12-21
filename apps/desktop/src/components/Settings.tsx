// Ayarlar: hesaplar, kurallar (gelen/giden), genel, veri dosyaları,
// otomatik yedek, PST içe aktarma, güncelleme (ağ klasörü veya https).

import { AUTOCOMPLETE_PICK_EVENT, AUTOCOMPLETE_SCAN_EVENT } from "./AutocompleteImport";
import { useEffect, useRef, useState } from "react";
import { BridgeFailure, call, onEvent } from "../bridge/client";
import type {
  AccountState, AccountStatus, AccountSummary, ActionDto, BackupScheduleDto, ConditionDto, FolderView, ImportProgressView, RuleDto,
} from "../bridge/contract";
import {
  appVersion, checkShareUpdate, checkUpdate, confirmAction, dataFiles, forgetPst, installShareUpdate, installUpdate, pickFiles, pickFolder,
  recordPst, revealPath, saveSignatures, saveUpdateShare, setSyncInterval, setWindowBehaviour, shellSettings, type DataFiles, type ShareUpdate,
  type ShellSettings, type Signature, type SignatureDefaults, type UpdateInfo,
  fetchImage, checkDataLocation, moveData,
} from "../bridge/native";
import { cleanHtml, cleanPaste, embedRemoteImages, imageToDataUrl, insertHtmlAtCursor, looksLikeHtml } from "./signature";
import { useQuery } from "../bridge/useQuery";

import { LANG, LANGUAGES, LOCALE, setLanguage, tx, type Lang } from "../i18n";
export type SettingsTab = "accounts" | "rules" | "signatures" | "general" | "data" | "backup" | "import" | "update";

const message = (e: unknown) => (e instanceof BridgeFailure ? e.message : String(e));

export const STATE_LABEL: Record<AccountState, string> = {
  connecting: tx("Bağlanıyor"), syncing: tx("Eşitleniyor"), idle: tx("Güncel"), offline: tx("Çevrimdışı"), auth_required: tx("Parola reddedildi"),
  local: tx("Yerel klasörler"), unsupported: tx("Bu sürümde desteklenmiyor"), stopped: tx("Durdu"),
};

function Accounts({ onAdd, toast }: { onAdd: () => void; toast: (t: string) => void }) {
  const { data: accounts, reload } = useQuery({ query: "none" }, () => call({ cmd: "list_accounts" }), []);
  const [statuses, setStatuses] = useState<Record<string, AccountStatus>>({});
  useEffect(() => {
    void call({ cmd: "account_statuses" }).then((list) => setStatuses(Object.fromEntries(list.map((s) => [s.account_id, s]))));
    return onEvent((e) => {
      if (e.event === "account_status") setStatuses((s) => ({ ...s, [e.data.account_id]: e.data }));
    });
  }, []);
  async function remove(a: AccountSummary) {
    if (!(await confirmAction(tx("“{0}” hesabı ve bu bilgisayardaki tüm iletileri silinsin mi? Sunucudaki iletilere dokunulmaz.", a.display_name)))) return;
    try {
      await call({ cmd: "remove_account", args: { account_id: a.id } });
      toast(tx("Hesap kaldırıldı."));
      reload();
    } catch (e) {
      toast(message(e));
    }
  }
  return (
    <section>
      <div className="section-head">
        <h2>{tx("E-posta hesapları")}</h2>
        <button className="primary" onClick={onAdd}>{tx("Hesap ekle")}</button>
      </div>
      {(accounts ?? []).length === 0 && <p className="empty">{tx("Henüz hesap yok.")}</p>}
      <ul className="cards">
        {(accounts ?? []).map((a) => {
          const st = statuses[a.id];
          return (
            <li key={a.id} className="card">
              <div className="card-main">
                <strong>{a.display_name}</strong>
                <span className="muted">{a.email_address} · {a.kind === "pop3_smtp" ? "POP3" : a.kind === "imap_smtp" ? "IMAP" : a.kind.toUpperCase()}</span>
                {st && <span className={`state state-${st.state}`}>{STATE_LABEL[st.state]}{st.detail ? `: ${st.detail}` : ""}</span>}
              </div>
              <div className="card-actions">
                <button onClick={() => void call({ cmd: "sync_now", args: { account_id: a.id } })}>{tx("Şimdi eşitle")}</button>
                <button className="danger" onClick={() => void remove(a)}>{tx("Kaldır")}</button>
              </div>
            </li>
          );
        })}
      </ul>
      <div className="subsection">
        <h3>{tx("Alıcı önerileri")}</h3>
        <p className="muted">
          {tx("Kime/Bilgi alanına yazarken kişileriniz ve daha önce posta gönderdiğiniz adresler önerilir. Outlook'un otomatik tamamlama listesi Rustlook açılırken aranır.")}
          {" "}<button className="link" onClick={() => window.dispatchEvent(new Event(AUTOCOMPLETE_SCAN_EVENT))}>{tx("Outlook listesini şimdi ara")}</button>
          {" · "}<button className="link" onClick={() => window.dispatchEvent(new Event(AUTOCOMPLETE_PICK_EVENT))}>{tx("Dosyadan aktar…")}</button>
        </p>
      </div>
      <GoogleClientForm toast={toast} />
      <MeetingSettings toast={toast} />
    </section>
  );
}

function GoogleClientForm({ toast }: { toast: (t: string) => void }) {
  const { data, reload } = useQuery({ query: "none" }, () => call({ cmd: "get_google_client" }), []);
  const [open, setOpen] = useState(false);
  const [id, setId] = useState("");
  const [secret, setSecret] = useState("");
  const [error, setError] = useState<string | null>(null);
  async function save() {
    setError(null);
    try {
      await call({ cmd: "save_google_client", args: { client: { client_id: id.trim(), client_secret: secret.trim() } } });
      setOpen(false); setId(""); setSecret("");
      toast(tx("Google istemcisi kaydedildi. Artık “Hesap ekle → Google ile oturum aç” kullanılabilir."));
      reload();
    } catch (e) {
      setError(message(e));
    }
  }
  return (
    <div className="subsection">
      <h3>{tx("Google ile oturum açma (Gmail)")}</h3>
      <p className="muted">
        {data?.configured ? <>{tx("Etkin. İstemci:")} <code>{data.client_id}</code></> : data?.client_id ? tx("Etkin (Rustlook'a gömülü istemci). Ek ayar gerekmez.") : tx("Henüz ayarlanmadı. Gmail hesaplarını parolasız eklemek için bir kez Google OAuth istemcisi tanımlanmalı.")}
        {" "}<button className="link" onClick={() => setOpen(!open)}>{open ? tx("Kapat") : data?.configured ? tx("Değiştir") : tx("Ayarla")}</button>
      </p>
      {open && (
        <div className="form">
          <ol className="steps-list">
            <li>{tx("console.cloud.google.com → yeni proje → “APIs & Services” → “Gmail API”yi etkinleştirin.")}</li>
            <li>{tx("“OAuth consent screen”: tür")} <em>External</em>, kapsam <code>https://mail.google.com/</code>{tx(", “Test users” bölümüne Gmail adreslerinizi ekleyin.")}</li>
            <li>{tx("“Credentials” → “Create credentials” → “OAuth client ID” → tür")} <em>Desktop app</em>{tx(". Çıkan kimlik ve sırrı aşağıya yapıştırın.")}</li>
          </ol>
          <label><span>{tx("İstemci kimliği")}</span><input value={id} onChange={(e) => setId(e.target.value)} placeholder="…apps.googleusercontent.com" /></label>
          <label><span>{tx("İstemci sırrı")}</span><input type="password" value={secret} onChange={(e) => setSecret(e.target.value)} autoComplete="off" /></label>
          <p className="hint">{tx("Uygulama “Testing” durumundayken Google, izni 7 günde bir yeniletir; “In production”a alınca bu sınır kalkar.")}</p>
          {error && <div className="form-error" role="alert">{error}</div>}
          <footer className="dialog-foot"><button className="primary" disabled={!id.trim()} onClick={() => void save()}>{tx("Kaydet")}</button></footer>
        </div>
      )}
    </div>
  );
}

function MeetingSettings({ toast }: { toast: (t: string) => void }) {
  const { data, reload } = useQuery({ query: "none" }, () => call({ cmd: "meeting_status" }), []);
  const [open, setOpen] = useState(false);
  const [id, setId] = useState("");
  const [error, setError] = useState<string | null>(null);
  async function save(value: string) {
    setError(null);
    try {
      await call({ cmd: "save_microsoft_client", args: { client_id: value.trim() } });
      setOpen(false); setId("");
      toast(value.trim() ? tx("Microsoft uygulama kimliği kaydedildi. Teams toplantısı oluşturulabilir.") : tx("Microsoft uygulama kimliği kaldırıldı."));
      reload();
    } catch (e) {
      setError(message(e));
    }
  }
  async function disconnect(provider: "google_meet" | "teams") {
    try {
      await call({ cmd: "disconnect_meeting", args: { provider } });
      toast(tx("Toplantı izni kaldırıldı. Bir sonraki toplantıda yeniden sorulur."));
      reload();
    } catch (e) {
      toast(message(e));
    }
  }
  return (
    <div className="subsection">
      <h3>{tx("Toplantılar (Google Meet ve Teams)")}</h3>
      <p className="muted">
        {tx("Google Meet:")} {data?.google.available ? (data.google.connected ? tx("izin verildi") : tx("hazır, ilk toplantıda tarayıcıda izin istenir")) : tx("önce yukarıdaki Google istemcisini ayarlayın")}.
        {data?.google.connected && <> <button className="link" onClick={() => void disconnect("google_meet")}>{tx("İzni kaldır")}</button></>}
        {" "}{tx("Google Cloud projesinde “Google Calendar API” etkin olmalıdır.")}
      </p>
      <p className="muted">
        {tx("Teams:")} {data?.teams.available ? <>uygulama <code>{data.microsoft_client_id}</code>{data.teams.connected ? tx(", izin verildi") : tx(", ilk toplantıda tarayıcıda izin istenir")}</> : tx("Microsoft uygulama kimliği girilmedi")}.
        {data?.teams.connected && <> <button className="link" onClick={() => void disconnect("teams")}>{tx("İzni kaldır")}</button></>}
        {" "}<button className="link" onClick={() => setOpen(!open)}>{open ? tx("Kapat") : data?.teams.available ? tx("Değiştir") : tx("Ayarla")}</button>
      </p>
      {open && (
        <div className="form">
          <ol className="steps-list">
            <li>{tx("entra.microsoft.com → “Uygulama kayıtları” → “Yeni kayıt”. Hesap türü: “Herhangi bir kuruluş dizinindeki hesaplar”.")}</li>
            <li>{tx("“Kimlik doğrulama” → “Platform ekle” → “Mobil ve masaüstü uygulamaları” → özel yönlendirme adresi")} <code>http://localhost</code>{tx(". “Genel istemci akışlarına izin ver”i açın.")}</li>
            <li>{tx("“API izinleri” → Microsoft Graph → Temsilci →")} <code>Calendars.ReadWrite</code> ve <code>offline_access</code>{tx(". Gerekirse yönetici onayı verin.")}</li>
            <li>{tx("“Genel bakış”taki “Uygulama (istemci) kimliği”ni aşağıya yapıştırın.")}</li>
          </ol>
          <label><span>{tx("Uygulama (istemci) kimliği")}</span><input value={id} onChange={(e) => setId(e.target.value)} placeholder="xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx" /></label>
          <p className="hint">{tx("Teams toplantısı için Microsoft 365 iş/okul hesabı ve Teams lisansı gerekir.")}</p>
          {error && <div className="form-error" role="alert">{error}</div>}
          <footer className="dialog-foot">
            <button className="primary" disabled={!id.trim()} onClick={() => void save(id)}>{tx("Kaydet")}</button>
            {data?.teams.available && <button className="ghost" onClick={() => void save("")}>{tx("Kaldır")}</button>}
          </footer>
        </div>
      )}
    </div>
  );
}

const FIELDS: [string, string][] = [["from", tx("Gönderen")], ["to", tx("Kime")], ["any_recipient", tx("Herhangi bir alıcı")], ["subject", tx("Konu")], ["body", tx("İleti metni")], ["has_attachment", tx("Ek var")]];
const OPERATORS: [string, string][] = [["contains", tx("içeriyorsa")], ["equals", tx("eşitse")], ["starts_with", tx("ile başlıyorsa")], ["ends_with", tx("ile bitiyorsa")]];
type ActionType = ActionDto["type"];
const ACTIONS: [ActionType, string][] = [
  ["move_to_folder", tx("Klasöre taşı")], ["copy_to_folder", tx("Klasöre kopyala")], ["mark_read", tx("Okundu işaretle")], ["flag", tx("Bayrakla")],
  ["delete", tx("Sil")], ["forward_to", tx("İlet")], ["auto_reply", tx("Otomatik yanıt gönder")], ["notify", tx("Bildirim göster")],
];

function blankRule(outgoing: boolean): RuleDto {
  return { id: null, account_id: null, name: "", outgoing, enabled: true, match_any: false, stop_processing: false, priority: 0,
    conditions: [{ field: "from", operator: "contains", value: "", negate: false }], actions: [{ type: "mark_read" }] };
}

function useAllFolders(): FolderView[] {
  const { data } = useQuery({ query: "none" }, async () => {
    const accounts = await call({ cmd: "list_accounts" });
    const lists = await Promise.all(accounts.map((a) => call({ cmd: "list_folders", args: { account_id: a.id } })));
    return lists.flat();
  }, []);
  return data ?? [];
}

function ActionEditor({ action, folders, outgoing, onChange }: { action: ActionDto; folders: FolderView[]; outgoing: boolean; onChange: (a: ActionDto) => void }) {
  const change = (type: ActionType) => {
    const folder = folders[0]?.id ?? "";
    onChange(
      type === "move_to_folder" || type === "copy_to_folder" ? { type, folder_id: folder }
        : type === "forward_to" ? { type, addresses: [] }
          : type === "auto_reply" ? { type, body: "" }
            : type === "notify" ? { type, text: null }
              : { type } as ActionDto,
    );
  };
  return (
    <div className="rule-line">
      <select value={action.type} onChange={(e) => change(e.target.value as ActionType)}>
        {ACTIONS.filter(([v]) => !outgoing || v !== "auto_reply").map(([v, l]) => <option key={v} value={v}>{l}</option>)}
      </select>
      {(action.type === "move_to_folder" || action.type === "copy_to_folder") && (
        <select value={action.folder_id} onChange={(e) => onChange({ ...action, folder_id: e.target.value })}>
          {folders.map((f) => <option key={f.id} value={f.id}>{f.name}</option>)}
        </select>
      )}
      {action.type === "forward_to" && <input placeholder={tx("adres@ornek.com; ikinci@ornek.com")} value={action.addresses.join("; ")} onChange={(e) => onChange({ ...action, addresses: e.target.value.split(/[;,]/).map((x) => x.trim()) })} />}
      {action.type === "auto_reply" && <input placeholder={tx("Yanıt metni")} value={action.body} onChange={(e) => onChange({ ...action, body: e.target.value })} />}
      {action.type === "notify" && <input placeholder={tx("Bildirim metni (isteğe bağlı)")} value={action.text ?? ""} onChange={(e) => onChange({ ...action, text: e.target.value })} />}
    </div>
  );
}

function RuleEditor({ rule, folders, onSave, onCancel }: { rule: RuleDto; folders: FolderView[]; onSave: (r: RuleDto) => Promise<void>; onCancel: () => void }) {
  const [draft, setDraft] = useState<RuleDto>(rule);
  const [error, setError] = useState<string | null>(null);
  const setCondition = (i: number, c: ConditionDto) => setDraft({ ...draft, conditions: draft.conditions.map((x, j) => (j === i ? c : x)) });
  const setAction = (i: number, a: ActionDto) => setDraft({ ...draft, actions: draft.actions.map((x, j) => (j === i ? a : x)) });
  return (
    <div className="rule-editor">
      <label><span>{tx("Kural adı")}</span><input autoFocus value={draft.name} onChange={(e) => setDraft({ ...draft, name: e.target.value })} /></label>
      <h3>
        {draft.outgoing ? tx("İleti gönderildiğinde,") : tx("İleti geldiğinde,")}
        <select value={draft.match_any ? "any" : "all"} onChange={(e) => setDraft({ ...draft, match_any: e.target.value === "any" })}>
          <option value="all">{tx("tüm koşullar")}</option>
          <option value="any">{tx("koşullardan biri")}</option>
        </select>
        {tx("sağlanıyorsa:")}
      </h3>
      {draft.conditions.map((c, i) => (
        <div key={i} className="rule-line">
          <select value={c.field} onChange={(e) => setCondition(i, { ...c, field: e.target.value, operator: e.target.value === "has_attachment" ? "exists" : c.operator === "exists" ? "contains" : c.operator })}>
            {FIELDS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
          </select>
          {c.field !== "has_attachment" && (
            <>
              <input value={c.value ?? ""} onChange={(e) => setCondition(i, { ...c, value: e.target.value })} placeholder="metin" />
              <select value={c.operator} onChange={(e) => setCondition(i, { ...c, operator: e.target.value })}>
                {OPERATORS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
              </select>
            </>
          )}
          <label className="check"><input type="checkbox" checked={c.negate} onChange={(e) => setCondition(i, { ...c, negate: e.target.checked })} /> {tx("değil")}</label>
          <button className="ghost" onClick={() => setDraft({ ...draft, conditions: draft.conditions.filter((_, j) => j !== i) })} aria-label={tx("Koşulu kaldır")}>✕</button>
        </div>
      ))}
      <button className="link" onClick={() => setDraft({ ...draft, conditions: [...draft.conditions, { field: "subject", operator: "contains", value: "", negate: false }] })}>{tx("+ Koşul ekle")}</button>
      <h3>{tx("Şunu yap:")}</h3>
      {draft.actions.map((a, i) => (
        <div key={i} className="rule-action">
          <ActionEditor action={a} folders={folders} outgoing={!!draft.outgoing} onChange={(x) => setAction(i, x)} />
          <button className="ghost" onClick={() => setDraft({ ...draft, actions: draft.actions.filter((_, j) => j !== i) })} aria-label={tx("Eylemi kaldır")}>✕</button>
        </div>
      ))}
      <button className="link" onClick={() => setDraft({ ...draft, actions: [...draft.actions, { type: "flag" }] })}>{tx("+ Eylem ekle")}</button>
      <label className="check"><input type="checkbox" checked={draft.stop_processing} onChange={(e) => setDraft({ ...draft, stop_processing: e.target.checked })} /> {tx("Bu kuraldan sonra başka kural işletme")}</label>
      {error && <div className="form-error" role="alert">{error}</div>}
      <footer className="dialog-foot">
        <button className="primary" onClick={() => void onSave(draft).catch((e) => setError(message(e)))}>{tx("Kaydet")}</button>
        <button className="ghost" onClick={onCancel}>{tx("Vazgeç")}</button>
      </footer>
    </div>
  );
}

function Rules({ toast }: { toast: (t: string) => void }) {
  const { data: rules, reload } = useQuery({ query: "none" }, () => call({ cmd: "list_rules" }), []);
  const folders = useAllFolders();
  const [editing, setEditing] = useState<RuleDto | null>(null);
  const [outgoing, setOutgoing] = useState(false);
  const shown = (rules ?? []).filter((r) => !!r.outgoing === outgoing);
  async function save(rule: RuleDto) {
    await call({ cmd: "save_rule", args: { rule: { ...rule, conditions: rule.conditions.filter((c) => c.field === "has_attachment" || c.value?.trim()) } } });
    setEditing(null);
    toast(rule.outgoing ? tx("Kural kaydedildi; gönderdiğiniz iletilere uygulanacak.") : tx("Kural kaydedildi; yeni gelen iletilere uygulanacak."));
    reload();
  }
  async function toggle(rule: RuleDto) {
    await call({ cmd: "save_rule", args: { rule: { ...rule, enabled: !rule.enabled } } }).catch((e) => toast(message(e)));
    reload();
  }
  async function remove(rule: RuleDto) {
    if (!rule.id || !(await confirmAction(tx("“{0}” kuralı silinsin mi?", rule.name)))) return;
    await call({ cmd: "delete_rule", args: { rule_id: rule.id } });
    reload();
  }
  if (editing) return <section><h2>{editing.id ? tx("Kuralı düzenle") : editing.outgoing ? tx("Yeni giden posta kuralı") : tx("Yeni gelen posta kuralı")}</h2><RuleEditor rule={editing} folders={folders} onSave={save} onCancel={() => setEditing(null)} /></section>;
  return (
    <section>
      <div className="section-head">
        <h2>{tx("Kurallar")}</h2>
        <button className="primary" onClick={() => setEditing({ ...blankRule(outgoing), priority: shown.length })}>{tx("Yeni kural")}</button>
      </div>
      <div className="segmented" role="tablist" aria-label={tx("Kural türü")}>
        <button role="tab" aria-selected={!outgoing} className={!outgoing ? "active" : ""} onClick={() => setOutgoing(false)}>{tx("Gelen posta")}</button>
        <button role="tab" aria-selected={outgoing} className={outgoing ? "active" : ""} onClick={() => setOutgoing(true)}>{tx("Giden posta")}</button>
      </div>
      {shown.length === 0 && (
        <p className="empty">
          {outgoing
            ? tx("Giden posta kuralı yok. Gönderdiğiniz iletiler “Gönderilmiş Öğeler”e düşünce uygulanır: klasöre kopyala/taşı, bayrakla, birine ilet…")
            : tx("Gelen posta kuralı yok. Kurallar gelen iletileri otomatik taşır, işaretler, iletir veya yanıtlar.")}
        </p>
      )}
      <ul className="cards">
        {shown.map((r) => (
          <li key={r.id} className="card">
            <label className="check"><input type="checkbox" checked={r.enabled} onChange={() => void toggle(r)} aria-label={tx("Etkin")} /></label>
            <div className="card-main">
              <strong>{r.name}</strong>
              <span className="muted">
                {r.conditions.map((c) => tx("{0} {1}{2}", FIELDS.find(([v]) => v === c.field)?.[1] ?? c.field, c.negate ? tx("değilse ") : "", c.value ? tx("“{0}”", c.value) : "")).join(r.match_any ? " veya " : " ve ") || tx("Tüm iletiler")}
                {" → "}
                {r.actions.map((a) => ACTIONS.find(([v]) => v === a.type)?.[1]).join(", ")}
              </span>
            </div>
            <div className="card-actions">
              <button onClick={() => setEditing(r)}>{tx("Düzenle")}</button>
              <button className="danger" onClick={() => void remove(r)}>{tx("Sil")}</button>
            </div>
          </li>
        ))}
      </ul>
    </section>
  );
}

function General({ toast }: { toast: (t: string) => void }) {
  const [settings, setSettings] = useState<ShellSettings | null>(null);
  useEffect(() => void shellSettings().then(setSettings).catch((e) => toast(message(e))), [toast]);
  async function change(patch: Partial<ShellSettings>) {
    if (!settings) return;
    const next = { ...settings, ...patch };
    try {
      setSettings(await setWindowBehaviour(next.close_to_tray, next.check_on_start));
    } catch (e) {
      toast(message(e));
    }
  }
  async function interval(minutes: number) {
    try {
      setSettings(await setSyncInterval(minutes));
      toast(minutes ? tx("Otomatik Gönder/Al: her {0} dakikada bir.", minutes) : tx("Otomatik Gönder/Al kapatıldı."));
    } catch (e) {
      toast(message(e));
    }
  }
  if (!settings) return <section><h2>{tx("Genel")}</h2></section>;
  return (
    <section className="form narrow">
      <h2>{tx("Genel")}</h2>
      <label><span>{tx("Dil")}</span>
        <select value={LANG} onChange={(e) => void setLanguage(e.target.value as Lang)} aria-label={tx("Dil")}>
          {LANGUAGES.map((l) => <option key={l.code} value={l.code}>{l.label}</option>)}
        </select>
      </label>
      <p className="hint">{tx("Arayüz dili hemen değişir; pencere yeniden yüklenir.")}</p>
      <label className="check"><input type="checkbox" checked={settings.close_to_tray} onChange={(e) => void change({ close_to_tray: e.target.checked })} /> {tx("Kapat düğmesi programı kapatmasın, saatin yanına (bildirim alanına) küçültsün")}</label>
      <p className="hint">{tx("Rustlook arka planda e-postaları almaya devam eder. Tamamen kapatmak için saatin yanındaki Rustlook simgesine sağ tıklayıp “Çıkış”ı seçin.")}</p>
      <label className="check"><input type="checkbox" checked={settings.check_on_start} onChange={(e) => void change({ check_on_start: e.target.checked })} /> {tx("Açılışta güncellemeleri denetle")}</label>
      <h3>{tx("Gönder/Al")}</h3>
      <label className="check">
        <input type="checkbox" checked={settings.sync_minutes > 0} onChange={(e) => void interval(e.target.checked ? 5 : 0)} />
        {tx("Otomatik Gönder/Al'ı zamanla: her")}
        <select value={settings.sync_minutes || 5} disabled={settings.sync_minutes === 0} onChange={(e) => void interval(Number(e.target.value))} aria-label={tx("Dakika")}>
          {[1, 2, 3, 5, 10, 15, 20, 30, 45, 60, 120].map((m) => <option key={m} value={m}>{m}</option>)}
        </select>
        {tx("dakikada bir")}
      </label>
      <p className="hint">
        {tx("Tüm hesaplarda geçerlidir ve hemen uygulanır. Gönderdiğiniz iletiler beklemeden gider; IMAP hesaplarında Gelen Kutusu'na yeni ileti sunucu bildirimiyle (IDLE) anında düşer. Kapalıyken yalnızca “Gönder/Al” (F9) ile eşitlenir.")}
      </p>
    </section>
  );
}

const newId = () => `sig-${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;

/** Outlook "İmzalar ve Kırtasiye": birden çok imza, biçimli düzenleyici, hesap başına varsayılanlar. */

/** Outlook "İmzalar ve Kırtasiye": birden çok imza, biçimli düzenleyici, hesap başına varsayılanlar. */
function Signatures({ toast }: { toast: (t: string) => void }) {
  const { data: accounts } = useQuery({ query: "none" }, () => call({ cmd: "list_accounts" }), []);
  const [list, setList] = useState<Signature[] | null>(null);
  const [defaults, setDefaults] = useState<Record<string, SignatureDefaults>>({});
  const [current, setCurrent] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const editor = useRef<HTMLDivElement>(null);
  const file = useRef<HTMLInputElement>(null);
  const range = useRef<Range | null>(null);
  const [linkUrl, setLinkUrl] = useState<string | null>(null);
  const [source, setSource] = useState<string | null>(null);
  useEffect(() => void shellSettings().then((s) => {
    setList(s.signatures);
    setDefaults(s.signature_defaults);
    setCurrent(s.signatures[0]?.id ?? null);
  }).catch((e) => toast(message(e))), [toast]);
  const selected = list?.find((x) => x.id === current) ?? null;

  // Seçili imza değişince düzenleyiciye yükle (yazarken yeniden yüklenmez).
  useEffect(() => {
    setSource(null);
    if (editor.current) editor.current.innerHTML = selected ? cleanHtml(selected.html) : "";
  }, [current]); // eslint-disable-line react-hooks/exhaustive-deps
  // HTML kaynağından görsel düzenleyiciye dönüş.
  useEffect(() => {
    if (source === null && editor.current && selected) editor.current.innerHTML = cleanHtml(selected.html);
  }, [source]); // eslint-disable-line react-hooks/exhaustive-deps

  function patch(id: string, change: Partial<Signature>) {
    setList((l) => l?.map((x) => (x.id === id ? { ...x, ...change } : x)) ?? null);
    setDirty(true);
  }
  function captureEditor() {
    if (selected && editor.current) patch(selected.id, { html: editor.current.innerHTML });
  }
  function add() {
    const sig = { id: newId(), name: tx("İmza {0}", (list?.length ?? 0) + 1), html: "" };
    setList([...(list ?? []), sig]);
    setCurrent(sig.id);
    setDirty(true);
  }
  async function remove() {
    if (!selected || !(await confirmAction(tx("“{0}” imzası silinsin mi?", selected.name)))) return;
    const rest = (list ?? []).filter((x) => x.id !== selected.id);
    setList(rest);
    setDefaults(Object.fromEntries(Object.entries(defaults).map(([a, d]) => [a, {
      new_message: d.new_message === selected.id ? null : d.new_message, reply: d.reply === selected.id ? null : d.reply,
    }])));
    setCurrent(rest[0]?.id ?? null);
    setDirty(true);
  }
  function exec(command: string, value?: string) {
    editor.current?.focus();
    // Biçimler <font> yerine satır içi stil olarak yazılsın (e-posta uyumlu).
    document.execCommand("styleWithCSS", false, "true");
    document.execCommand(command, false, value);
    captureEditor();
  }
  /** Seçili metne piksel cinsinden boyut verir. */
  /** Seçili metne piksel cinsinden boyut verir. */
  function fontPx(px: string) {
    exec("fontSize", "7");
    editor.current?.querySelectorAll<HTMLElement>('[style*="xxx-large"], font[size="7"]').forEach((el) => {
      el.removeAttribute("size");
      el.style.fontSize = `${px}px`;
    });
    captureEditor();
  }
  function insertHtml(html: string) {
    if (!editor.current) return;
    editor.current.focus();
    insertHtmlAtCursor(editor.current, html);
    captureEditor();
  }
  function startLink() {
    const sel = window.getSelection();
    range.current = sel && sel.rangeCount && editor.current?.contains(sel.anchorNode) ? sel.getRangeAt(0).cloneRange() : null;
    setLinkUrl("https://");
  }
  function applyLink() {
    const url = (linkUrl ?? "").trim();
    setLinkUrl(null);
    if (!/^(https?:\/\/.+|mailto:.+|tel:.+)$/i.test(url)) return toast(tx("Bağlantı https://, mailto: veya tel: ile başlamalı."));
    editor.current?.focus();
    const sel = window.getSelection();
    if (range.current && sel) { sel.removeAllRanges(); sel.addRange(range.current); }
    if (sel && sel.isCollapsed) insertHtml(`<a href="${url.replace(/"/g, "%22")}">${url.replace(/</g, "&lt;")}</a>`);
    else exec("createLink", url);
  }
  function image(f: File | undefined) {
    if (!f) return;
    void imageToDataUrl(f).then((url) => insertHtml(`<img src="${url}" alt="">`)).catch((e) => toast(message(e)));
  }
  // Yapıştırma: şablonun biçimi (yazı tipi, boyut, renk, tablo düzeni)
  // aynen korunur; yalnızca Office çöpü ve tehlikeli içerik ayıklanır.
  // "HTML Kopyala" ile gelen düz metin HTML kaynağı da HTML olarak eklenir.
  async function paste(e: React.ClipboardEvent<HTMLDivElement>) {
    const data = e.clipboardData;
    const files = [...data.items].filter((i) => i.kind === "file" && i.type.startsWith("image/")).map((i) => i.getAsFile()).filter((f): f is File => !!f);
    const plain = data.getData("text/plain");
    const html = data.getData("text/html") || (looksLikeHtml(plain) ? plain : "");
    if (!html && files.length === 0) return; // düz metin: tarayıcı yapıştırsın
    e.preventDefault();
    try {
      if (!html) {
        for (const f of files) insertHtml(`<img src="${await imageToDataUrl(f)}" alt="">`);
        return;
      }
      const cleaned = await cleanPaste(html, files);
      // Uzak logolar Outlook'taki gibi imzaya gömülür (alıcıda engellenmez).
      const remote = __DEMO__ ? { html: cleaned.html, embedded: 0, failed: 0 } : await embedRemoteImages(cleaned.html, fetchImage);
      insertHtml(remote.html);
      if (remote.failed) toast(tx("{0} uzak görsel indirilemedi; adresiyle bırakıldı (alıcı “görselleri göster” demeli).", remote.failed));
      if (cleaned.missingImages) toast(tx("{0} görsel panodan alınamadı; “Görsel” düğmesiyle dosyadan ekleyin.", cleaned.missingImages));
    } catch (err) {
      toast(message(err));
    }
  }
  function toggleSource() {
    if (!selected) return;
    if (source === null) {
      captureEditor();
      setSource(editor.current?.innerHTML ?? selected.html);
    } else {
      patch(selected.id, { html: cleanHtml(source) });
      setSource(null);
    }
  }
  async function save() {
    if (!list) return;
    try {
      const pending = source !== null && selected ? list.map((x) => (x.id === selected.id ? { ...x, html: source } : x)) : list;
      if (source !== null) setSource(null);
      const saved = await saveSignatures(pending.map((x) => ({ ...x, name: x.name.trim(), html: cleanHtml(x.html) })), defaults);
      setList(saved.signatures);
      setDefaults(saved.signature_defaults);
      setDirty(false);
      toast(tx("İmzalar kaydedildi."));
    } catch (e) {
      toast(message(e));
    }
  }
  const setDefault = (account: string, key: keyof SignatureDefaults, id: string) => {
    setDefaults({ ...defaults, [account]: { new_message: null, reply: null, ...defaults[account], [key]: id || null } });
    setDirty(true);
  };
  if (!list) return <section><h2>{tx("İmzalar")}</h2></section>;
  const sendable = (accounts ?? []).filter((a) => !/@(outlookrust|rustlook)\.local$/.test(a.email_address));
  return (
    <section className="signatures">
      <h2>{tx("İmzalar")}</h2>
      <div className="sig-layout">
        <div className="sig-list">
          <ul role="listbox" aria-label={tx("İmzalar")}>
            {list.map((x) => (
              <li key={x.id}><button className={x.id === current ? "active" : ""} onClick={() => { captureEditor(); setCurrent(x.id); }}>{x.name || tx("(adsız)")}</button></li>
            ))}
            {list.length === 0 && <li className="muted">{tx("Henüz imza yok.")}</li>}
          </ul>
          <div className="row-buttons">
            <button onClick={add}>{tx("Yeni")}</button>
            <button onClick={() => void remove()} disabled={!selected}>{tx("Sil")}</button>
          </div>
        </div>
        <div className="sig-edit">
          {selected ? (
            <>
              <label className="inline">{tx("Ad")} <input value={selected.name} onChange={(e) => patch(selected.id, { name: e.target.value })} /></label>
              <div className="rte-toolbar" role="toolbar" aria-label={tx("Biçim")}>
                <button onMouseDown={(e) => e.preventDefault()} onClick={() => exec("bold")} title={tx("Kalın")}><b>K</b></button>
                <button onMouseDown={(e) => e.preventDefault()} onClick={() => exec("italic")} title={tx("İtalik")}><i>T</i></button>
                <button onMouseDown={(e) => e.preventDefault()} onClick={() => exec("underline")} title={tx("Altı çizili")}><u>A</u></button>
                <select onChange={(e) => { exec("fontName", e.target.value); e.target.selectedIndex = 0; }} aria-label={tx("Yazı tipi")} defaultValue="">
                  <option value="" disabled>{tx("Yazı tipi")}</option>
                  {["Aptos", "Calibri", "Segoe UI", "Arial", "Verdana", "Tahoma", "Times New Roman", "Georgia", "Cambria"].map((f) => <option key={f} value={f}>{f}</option>)}
                </select>
                <select onChange={(e) => { fontPx(e.target.value); e.target.selectedIndex = 0; }} aria-label={tx("Boyut")} defaultValue="">
                  <option value="" disabled>{tx("Boyut")}</option>
                  {["9", "10", "11", "12", "13", "14", "15", "16", "18", "20", "24"].map((v) => <option key={v} value={v}>{v} px</option>)}
                </select>
                <label className="color" title={tx("Yazı rengi")}>{tx("Renk")} <input type="color" defaultValue="#1f5fa8" onChange={(e) => exec("foreColor", e.target.value)} /></label>
                <button onMouseDown={(e) => e.preventDefault()} onClick={startLink} title={tx("Seçili metne bağlantı ekle")}>{tx("Bağlantı")}</button>
                <button onMouseDown={(e) => e.preventDefault()} onClick={() => file.current?.click()} title={tx("Logo / görsel ekle")}>{tx("Görsel")}</button>
                <button onMouseDown={(e) => e.preventDefault()} onClick={() => exec("removeFormat")} title={tx("Seçili metnin biçimini temizle")}>{tx("Temizle")}</button>
                <button onMouseDown={(e) => e.preventDefault()} onClick={toggleSource} className={source !== null ? "active" : ""}
                  title={tx("İmzanın HTML kaynağını görüntüle / düzenle (imza oluşturucudaki “HTML Kopyala” çıktısını buraya yapıştırabilirsiniz)")}>HTML</button>
                <input ref={file} type="file" accept="image/png,image/jpeg,image/gif" hidden onChange={(e) => { image(e.target.files?.[0]); e.target.value = ""; }} />
              </div>
              {linkUrl !== null && (
                <div className="link-row">
                  <input autoFocus value={linkUrl} onChange={(e) => setLinkUrl(e.target.value)} aria-label={tx("Bağlantı adresi")}
                    onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); applyLink(); } if (e.key === "Escape") setLinkUrl(null); }} />
                  <button className="primary" onClick={applyLink}>{tx("Ekle")}</button>
                  <button className="ghost" onClick={() => setLinkUrl(null)}>{tx("Vazgeç")}</button>
                </div>
              )}
              <div ref={editor} className="rte" contentEditable={source === null} suppressContentEditableWarning spellCheck
                hidden={source !== null} onInput={captureEditor} onBlur={captureEditor} onPaste={(e) => void paste(e)} aria-label={tx("İmza metni")} />
              {source !== null && (
                <textarea className="rte-source" value={source} spellCheck={false} aria-label={tx("İmza HTML kaynağı")}
                  onChange={(e) => { setSource(e.target.value); setDirty(true); }} />
              )}
              <p className="hint">{source !== null
                ? tx("HTML kaynağı: değişiklikler “HTML” düğmesine yeniden basınca görünüme uygulanır. Betikler ve tehlikeli öğeler kaydederken ayıklanır.")
                : tx("İmza oluşturucudan, Word'den veya Outlook'tan kopyalayıp yapıştırın: yazı tipi, boyut, renk ve tablo düzeni aynen korunur. Ardından metni seçip araç çubuğuyla düzenleyebilirsiniz. Yapıştırılan veya eklenen görseller iletiye gömülü gider.")}</p>
            </>
          ) : <p className="muted">{tx("Soldan bir imza seçin ya da “Yeni” ile oluşturun.")}</p>}
        </div>
      </div>
      <h3>{tx("Varsayılan imza")}</h3>
      <table className="sig-defaults">
        <thead><tr><th>{tx("Hesap")}</th><th>{tx("Yeni iletiler")}</th><th>{tx("Yanıtlar/iletmeler")}</th></tr></thead>
        <tbody>
          {sendable.map((a) => (
            <tr key={a.id}>
              <td title={a.email_address}>{a.display_name} <span className="muted">{a.email_address}</span></td>
              {(["new_message", "reply"] as const).map((k) => (
                <td key={k}>
                  <select value={defaults[a.id]?.[k] ?? ""} onChange={(e) => setDefault(a.id, k, e.target.value)}>
                    <option value="">(yok)</option>
                    {list.map((x) => <option key={x.id} value={x.id}>{x.name || tx("(adsız)")}</option>)}
                  </select>
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      <div className="row-buttons">
        <button className="primary" disabled={!dirty} onClick={() => void save()}>{tx("Kaydet")}</button>
        {dirty && <span className="hint">{tx("Kaydedilmemiş değişiklik var.")}</span>}
      </div>
    </section>
  );
}

const size = (bytes: number | null | undefined) =>
  bytes == null ? "—" : bytes >= 1e9 ? tx("{0} GB", (bytes / 1e9).toLocaleString(LOCALE, { maximumFractionDigits: 1 })) : tx("{0} MB", Math.max(1, Math.round(bytes / 1e6)).toLocaleString(LOCALE));

function DataFilesTab({ toast }: { toast: (t: string) => void }) {
  const [files, setFiles] = useState<DataFiles | null>(null);
  const load = () => void dataFiles().then(setFiles).catch((e) => toast(message(e)));
  useEffect(load, []);
  const open = (path: string) => void revealPath(path).catch((e) => toast(message(e)));
  const [moving, setMoving] = useState(false);
  async function relocate(selected: string | null) {
    if (!selected || !files) return;
    setMoving(true);
    try {
      const check = await checkDataLocation(selected);
      const question = check.has_existing
        ? tx("\"{0}\" klasöründe zaten Rustlook verisi var.\n\nRustlook o verilerle yeniden başlasın mı? Şu anki veriler ({1}) eski yerinde kalır, silinmez.", check.root, size(files.size_bytes))
        : tx("Tüm postalar, ekler ve arama dizini ({0}) şu klasöre taşınacak:\n{1}\n\n", size(check.needed_bytes), check.root) +
          (check.available_bytes != null ? tx("Hedef diskte boş alan: {0}.\n", size(check.available_bytes)) : "") +
          tx("Rustlook kapanıp yeniden açılacak ve taşıma bitene kadar ilerleme gösterecek. Bu sırada bilgisayarı kapatmayın. Taşıma tamamlanınca eski kopya silinir. Devam edilsin mi?");
      if (!(await confirmAction(question, tx("Veri klasörünü değiştir")))) return;
      await moveData(selected, check.has_existing);
    } catch (e) {
      toast(message(e));
    } finally {
      setMoving(false);
    }
  }
  async function forget(path: string) {
    if (!(await confirmAction(tx("PST dosyası bu listeden çıkarılsın mı? Dosyaya ve aktarılmış iletilere dokunulmaz.")))) return;
    await forgetPst(path);
    load();
  }
  return (
    <section>
      <h2>{tx("Veri dosyaları")}</h2>
      <p className="muted">{tx("Rustlook tüm postaları PST yerine şifreli bir veritabanında tutar. Yedeklemek için Ayarlar → Yedekleme'yi kullanın; dosyaları elle kopyalamayın.")}</p>
      <p className="muted">{tx("Veritabanını, ileti gövdelerini ve arama dizinini başka bir diske almak için \"Konumu değiştir…\" deyin. Seçtiğiniz klasörün altında \"Rustlook\" klasörü açılır ve mevcut veriler oraya taşınır.")}</p>
      <ul className="cards">
        <li className="card">
          <div className="card-main">
            <strong>{tx("Rustlook veri deposu")}</strong>
            <span className="muted path">{files?.root_dir ?? "…"}</span>
            <span className="muted">{tx("Boyut:")} {size(files?.size_bytes)}{files && (files.is_default ? tx(" · varsayılan konum") : tx(" · seçtiğiniz konum"))}</span>
          </div>
          <div className="card-actions">
            <button disabled={!files || moving} onClick={() => void pickFolder(tx("Postaların saklanacağı klasörü seçin")).then(relocate)}>{tx("Konumu değiştir…")}</button>
            {files && !files.is_default && (
              <button disabled={moving} onClick={() => void relocate(files.default_root)}>{tx("Varsayılana geri taşı")}</button>
            )}
            <button disabled={!files} onClick={() => files && open(files.data_dir)}>{tx("Klasöre git")}</button>
            <button disabled={!files} onClick={() => files && open(files.logs_dir)}>{tx("Günlükler")}</button>
          </div>
        </li>
      </ul>
      <h3>{tx("İçe aktarılan PST dosyaları")}</h3>
      {files && files.pst_files.length === 0 && <p className="empty">{tx("Henüz PST içe aktarılmadı (Ayarlar → PST içe aktar).")}</p>}
      <ul className="cards">
        {(files?.pst_files ?? []).map((p) => (
          <li key={p.path} className="card">
            <div className="card-main">
              <strong>{p.path.split(/[\\/]/).pop()}</strong>
              <span className="muted path">{p.path}</span>
              <span className="muted">
                {new Date(p.imported_at).toLocaleString(LOCALE, { dateStyle: "medium", timeStyle: "short" })} · {p.exists ? size(p.size_bytes) : tx("dosya artık bu konumda yok")}
              </span>
              {p.summary && <span className="muted">{p.summary}</span>}
            </div>
            <div className="card-actions">
              <button disabled={!p.exists} onClick={() => open(p.path)}>{tx("Klasöre git")}</button>
              <button className="ghost" onClick={() => void forget(p.path)}>{tx("Listeden çıkar")}</button>
            </div>
          </li>
        ))}
      </ul>
    </section>
  );
}

function Backup({ toast }: { toast: (t: string) => void }) {
  const { data, reload } = useQuery({ query: "none" }, () => call({ cmd: "get_backup_schedule" }), []);
  const [form, setForm] = useState<BackupScheduleDto | null>(null);
  const [pass, setPass] = useState("");
  const [pass2, setPass2] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const current = form ?? data ?? { enabled: true, interval_hours: 24, target_dir: "", keep_count: 7 };
  const set = (patch: Partial<BackupScheduleDto>) => setForm({ ...current, ...patch });
  async function save() {
    setError(null);
    if (current.enabled && pass !== pass2) return setError(tx("Parolalar eşleşmiyor."));
    if (current.enabled && pass && pass.length < 8) return setError(tx("Parola en az 8 karakter olmalı."));
    try {
      await call({ cmd: "save_backup_schedule", args: { schedule: current, passphrase: current.enabled ? pass || null : null } });
      setPass(""); setPass2(""); setForm(null);
      toast(tx("Yedek ayarı kaydedildi."));
      reload();
    } catch (e) {
      setError(message(e));
    }
  }
  async function now() {
    setBusy(true);
    try {
      const done = await call({ cmd: "run_backup_now" });
      toast(tx("Yedek alındı: {0}", done.path));
      reload();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  }
  const when = (ms?: number | null) => (ms ? new Date(ms).toLocaleString(LOCALE, { dateStyle: "medium", timeStyle: "short" }) : "—");
  return (
    <section className="form narrow">
      <h2>{tx("Otomatik yedekleme")}</h2>
      <p className="muted">{tx("Tüm iletiler, takvim, kişiler ve ayarlar tek bir şifreli")} <code>.olrbak</code> {tx("dosyasına yedeklenir. Parola Windows Kimlik Bilgisi Yöneticisi'nde saklanır; geri yüklemek için gerekir, unutmayın.")}</p>
      <label className="check"><input type="checkbox" checked={current.enabled} onChange={(e) => set({ enabled: e.target.checked })} /> {tx("Otomatik yedek al")}</label>
      {current.enabled ? (
        <>
      <label><span>{tx("Sıklık")}</span>
        <select value={current.interval_hours} onChange={(e) => set({ interval_hours: Number(e.target.value) })}>
          <option value={24}>{tx("Her gün")}</option><option value={72}>{tx("3 günde bir")}</option><option value={168}>{tx("Her hafta")}</option>
        </select>
      </label>
      <label><span>{tx("Klasör")}</span>
        <div className="row-inline">
          <input value={current.target_dir} onChange={(e) => set({ target_dir: e.target.value })} placeholder={tx("ör. D:\\Yedekler veya harici disk")} />
          <button type="button" onClick={() => void pickFolder(tx("Yedek klasörü")).then((p) => p && set({ target_dir: p }))}>{tx("Seç…")}</button>
        </div>
      </label>
      <label><span>{tx("Saklanacak yedek")}</span><input inputMode="numeric" value={current.keep_count} onChange={(e) => set({ keep_count: Number(e.target.value.replace(/\D/g, "")) || 1 })} /></label>
      <label><span>{data ? tx("Yeni parola (değiştirmek için)") : tx("Parola")}</span><input type="password" value={pass} onChange={(e) => setPass(e.target.value)} autoComplete="new-password" /></label>
      <label><span>{tx("Parola (tekrar)")}</span><input type="password" value={pass2} onChange={(e) => setPass2(e.target.value)} autoComplete="new-password" /></label>
        </>
      ) : (
        <p className="hint">{tx("Otomatik yedek kapalı. Kapatmak için parola gerekmez; “Kaydet”e basmanız yeter.")}</p>
      )}
      {data && (
        <dl className="facts">
          <dt>{tx("Son yedek")}</dt><dd>{when(data.last_run_at)} {data.last_status === "failed" ? tx("(başarısız: {0})", data.last_error ?? "") : data.last_file ? tx("· {0}", data.last_file) : ""}</dd>
          <dt>{tx("Sıradaki")}</dt><dd>{data.enabled ? when(data.next_run_at) : tx("kapalı")}</dd>
        </dl>
      )}
      {error && <div className="form-error" role="alert">{error}</div>}
      <footer className="dialog-foot">
        <button className="primary" onClick={() => void save()}>{tx("Kaydet")}</button>
        <button disabled={busy || !data?.target_dir} onClick={() => void now()}>{busy ? "Yedekleniyor…" : tx("Şimdi yedekle")}</button>
      </footer>
    </section>
  );
}

function Import({ toast }: { toast: (t: string) => void }) {
  const { data: accounts } = useQuery({ query: "none" }, () => call({ cmd: "list_accounts" }), []);
  const [target, setTarget] = useState<string>("");
  const [jobs, setJobs] = useState<Record<number, ImportProgressView>>({});
  const [paths, setPaths] = useState<Record<number, string>>({});
  useEffect(() => onEvent((e) => {
    if (e.event !== "import_progress") return;
    setJobs((j) => ({ ...j, [e.data.job_id]: e.data }));
    const path = paths[e.data.job_id];
    if (e.data.finished && !e.data.error && path) void recordPst(path, e.data.summary);
  }), [paths]);
  async function start() {
    const [path] = await pickFiles({ title: tx("PST dosyası seçin"), filters: [{ name: tx("Outlook veri dosyası"), extensions: ["pst"] }] });
    if (!path) return;
    try {
      const { job_id } = await call({ cmd: "import_pst", args: { path, account_id: target || null } });
      setPaths((p) => ({ ...p, [job_id]: path }));
      void recordPst(path);
      setJobs((j) => ({ ...j, [job_id]: { job_id, file_name: path.split(/[\\/]/).pop() ?? path, processed: 0, known_total: 0, finished: false, error: null, summary: null } }));
    } catch (e) {
      toast(message(e));
    }
  }
  return (
    <section className="form narrow">
      <h2>{tx("Outlook PST dosyasını içe aktar")}</h2>
      <p className="muted">{tx("E-postalar, takvim, kişiler, kişi grupları, görevler ve notlar aktarılır; PST dosyasının kendisi değiştirilmez. Aktarım yarıda kesilirse aynı dosyayı yeniden seçtiğinizde kaldığı yerden sürer.")}</p>
      <label><span>{tx("Hedef")}</span>
        <select value={target} onChange={(e) => setTarget(e.target.value)}>
          <option value="">{tx("Yerel Klasörler (sunucuya gönderilmez)")}</option>
          {(accounts ?? []).filter((a) => !a.email_address.endsWith(".local")).map((a) => <option key={a.id} value={a.id}>{a.display_name} {tx("hesabının altına")}</option>)}
        </select>
      </label>
      <footer className="dialog-foot"><button className="primary" onClick={() => void start()}>{tx("PST dosyası seç…")}</button></footer>
      <ul className="cards">
        {Object.values(jobs).reverse().map((j) => (
          <li key={j.job_id} className="card column">
            <strong>{j.file_name}</strong>
            {!j.finished && (
              <>
                <progress max={Math.max(j.known_total, 1)} value={j.processed} />
                <span className="muted">{j.processed.toLocaleString(LOCALE)} / {j.known_total ? j.known_total.toLocaleString(LOCALE) : "?"} {tx("öğe")}
                  <button className="link" onClick={() => void call({ cmd: "cancel_import", args: { job_id: j.job_id } })}>{tx("İptal")}</button></span>
              </>
            )}
            {j.finished && (j.error ? <span className="form-error">{j.error}</span> : <span className="ok">{tx("Tamamlandı.")} {j.summary}</span>)}
          </li>
        ))}
      </ul>
    </section>
  );
}

const UPDATE_KEY = "olr.update-endpoint";

function Update({ toast }: { toast: (t: string) => void }) {
  const [version, setVersion] = useState("");
  const [shell, setShell] = useState<ShellSettings | null>(null);
  const [share, setShare] = useState("");
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [found, setFound] = useState<{ busy?: boolean; update?: ShareUpdate | null; error?: string; checked?: boolean }>({});
  const [endpoint, setEndpoint] = useState(() => localStorage.getItem(UPDATE_KEY) ?? "");
  const [state, setState] = useState<{ busy?: boolean; info?: UpdateInfo | null; error?: string; checked?: boolean }>({});
  useEffect(() => {
    void appVersion().then(setVersion);
    void shellSettings().then((s) => { setShell(s); setShare(s.update_share ?? ""); setUser(s.update_user ?? ""); });
  }, []);
  async function saveShare() {
    try {
      const next = await saveUpdateShare(share, user, password);
      setShell(next); setShare(next.update_share ?? ""); setPassword("");
      toast(password ? tx("Klasör kaydedildi; parola Windows Kimlik Bilgisi Yöneticisi'ne yazıldı.") : tx("Klasör kaydedildi."));
    } catch (e) {
      setFound({ error: message(e) });
    }
  }
  async function checkShare() {
    setFound({ busy: true });
    try {
      setFound({ update: await checkShareUpdate(), checked: true });
    } catch (e) {
      setFound({ error: message(e) });
    }
  }
  async function installShare() {
    if (!(await confirmAction(tx("Rustlook kapanıp yeni sürüm kurulacak ve sonra yeniden açılacak. Devam edilsin mi?")))) return;
    setFound({ ...found, busy: true });
    try {
      await installShareUpdate();
    } catch (e) {
      setFound({ error: message(e) });
    }
  }
  async function check() {
    localStorage.setItem(UPDATE_KEY, endpoint.trim());
    setState({ busy: true });
    try {
      setState({ info: await checkUpdate(endpoint.trim()), checked: true });
    } catch (e) {
      setState({ error: String(e) });
    }
  }
  async function install() {
    setState({ ...state, busy: true });
    try {
      await installUpdate(endpoint.trim());
    } catch (e) {
      setState({ error: String(e) });
    }
  }
  const dirty = shell && (share.trim() !== (shell.update_share ?? "") || user.trim() !== (shell.update_user ?? "") || password);
  return (
    <section className="form narrow">
      <h2>{tx("Güncelleme")}</h2>
      <p>{tx("Kurulu sürüm:")} <strong>{version}</strong></p>
      <h3>{tx("Yerel ağ klasöründen")}</h3>
      <p className="muted">{tx("Klasöre yeni")} <code>Rustlook_&lt;version&gt;_x64-setup.exe</code> {tx("ile yanındaki")} <code>.sig</code> {tx("dosyası konduğunda Rustlook onu bulur. İmzası bu uygulamanın anahtarıyla doğrulanmayan kurulum çalıştırılmaz.")}</p>
      <label><span>{tx("Ağ klasörü")}</span><input value={share} onChange={(e) => setShare(e.target.value)} placeholder={"\\\\192.0.2.10\\Paylasim\\rustlook"} /></label>
      <label><span>{tx("Kullanıcı adı")}</span><input value={user} onChange={(e) => setUser(e.target.value)} autoComplete="off" placeholder={tx("gerekmiyorsa boş bırakın")} /></label>
      <label><span>{tx("Parola")}</span><input type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="new-password" placeholder={shell?.update_user ? tx("kayıtlı (değiştirmek için yazın)") : ""} /></label>
      <p className="hint">{tx("Parola Rustlook'ta saklanmaz; Windows Kimlik Bilgisi Yöneticisi'ne kaydedilir.")}</p>
      {found.error && <div className="form-error" role="alert">{found.error}</div>}
      {found.checked && !found.update && <p className="muted">{tx("Klasörde Rustlook kurulumu bulunamadı.")}</p>}
      {found.checked && found.update && !found.update.newer && <p className="ok">{tx("En güncel sürümü kullanıyorsunuz (klasörde")} {found.update.version}).</p>}
      {found.update?.newer && <div className="notice">{tx("Yeni sürüm:")} {found.update.version} <button className="primary" disabled={found.busy} onClick={() => void installShare()}>{tx("Kur ve yeniden başlat")}</button></div>}
      <footer className="dialog-foot">
        <button className={dirty ? "primary" : ""} disabled={!dirty} onClick={() => void saveShare()}>{tx("Kaydet")}</button>
        <button className={dirty ? "" : "primary"} disabled={found.busy || !shell?.update_share || !!dirty} onClick={() => void checkShare()}>{found.busy ? "Denetleniyor…" : tx("Güncellemeleri denetle")}</button>
      </footer>
      <details className="subsection">
        <summary>{tx("İnternet adresinden (https)")}</summary>
        <label><span>{tx("Güncelleme adresi")}</span><input value={endpoint} onChange={(e) => setEndpoint(e.target.value)} placeholder="https://ornek.com/rustlook/latest.json" /></label>
        {state.error && <div className="form-error" role="alert">{state.error}</div>}
        {state.checked && !state.info && <p className="ok">{tx("En güncel sürümü kullanıyorsunuz.")}</p>}
        {state.info && <div className="notice">{tx("Yeni sürüm:")} {state.info.version}. {state.info.notes}<button onClick={() => void install()}>{tx("Kur ve yeniden başlat")}</button></div>}
        <footer className="dialog-foot"><button disabled={state.busy || !endpoint.trim()} onClick={() => void check()}>{state.busy ? "Denetleniyor…" : tx("Denetle")}</button></footer>
      </details>
    </section>
  );
}

export function Settings({ tab, onTab, onAddAccount, toast }: { tab: SettingsTab; onTab: (t: SettingsTab) => void; onAddAccount: () => void; toast: (t: string) => void }) {
  const tabs: [SettingsTab, string][] = [
    ["accounts", tx("Hesaplar")], ["rules", tx("Kurallar")], ["signatures", tx("İmzalar")], ["general", tx("Genel")], ["data", tx("Veri dosyaları")],
    ["backup", tx("Yedekleme")], ["import", tx("PST içe aktar")], ["update", tx("Güncelleme")],
  ];
  return (
    <main className="settings">
      <nav className="settings-nav" aria-label={tx("Ayarlar")}>
        {tabs.map(([id, label]) => <button key={id} className={tab === id ? "active" : ""} onClick={() => onTab(id)}>{label}</button>)}
      </nav>
      <div className="settings-body">
        {tab === "accounts" && <Accounts onAdd={onAddAccount} toast={toast} />}
        {tab === "rules" && <Rules toast={toast} />}
        {tab === "signatures" && <Signatures toast={toast} />}
        {tab === "general" && <General toast={toast} />}
        {tab === "data" && <DataFilesTab toast={toast} />}
        {tab === "backup" && <Backup toast={toast} />}
        {tab === "import" && <Import toast={toast} />}
        {tab === "update" && <Update toast={toast} />}
      </div>
    </main>
  );
}
