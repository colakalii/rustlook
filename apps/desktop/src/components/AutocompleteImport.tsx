// Outlook otomatik tamamlama listesi: açılışta bilgisayar taranır; yeni bir
// liste bulunursa hangi hesaba aktarılacağı sorulur. Ayarlar'daki "Outlook
// otomatik tamamlama listesini ara" düğmesi aramayı elle başlatır (sorulmuş
// olsa bile yeniden gösterir).

import { useCallback, useEffect, useState } from "react";
import { call } from "../bridge/client";
import type { AccountSummary, AutocompleteSource } from "../bridge/contract";
import { pickFiles } from "../bridge/native";

import { LOCALE, tx } from "../i18n";
const HANDLED_KEY = "rustlook.autocomplete.handled";
export const AUTOCOMPLETE_SCAN_EVENT = "rustlook:autocomplete-scan";
export const AUTOCOMPLETE_PICK_EVENT = "rustlook:autocomplete-pick";

type Handled = Record<string, number | null>;
const loadHandled = (): Handled => {
  try { return JSON.parse(localStorage.getItem(HANDLED_KEY) ?? "{}") as Handled; } catch { return {}; }
};
const markHandled = (sources: AutocompleteSource[]) => {
  const handled = loadHandled();
  for (const s of sources) handled[s.path] = s.modified_at;
  localStorage.setItem(HANDLED_KEY, JSON.stringify(handled));
};

const fileLabel = (s: AutocompleteSource) => {
  const name = s.path.split(/[\\/]/).pop() ?? s.path;
  const when = s.modified_at ? new Date(s.modified_at).toLocaleDateString(LOCALE) : "";
  return `${s.kind === "nk2" ? "Outlook 2003/2007" : "Outlook"} · ${name}${when ? ` · ${when}` : ""}`;
};

export function AutocompleteImport({ accounts, toast }: { accounts: AccountSummary[]; toast: (t: string) => void }) {
  const [sources, setSources] = useState<AutocompleteSource[]>([]);
  const [chosen, setChosen] = useState<Set<string>>(new Set());
  const [accountId, setAccountId] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notFound, setNotFound] = useState(false);
  const usable = accounts.filter((a) => !/@(outlookrust|rustlook)\.local$/.test(a.email_address));

  const scan = useCallback(async (force: boolean) => {
    try {
      const found = await call({ cmd: "scan_outlook_autocomplete" });
      const handled = loadHandled();
      const fresh = force ? found : found.filter((s) => !(s.path in handled) || handled[s.path] !== s.modified_at);
      if (force && found.length === 0) setNotFound(true);
      setSources(fresh);
      setChosen(new Set(fresh.slice(0, 1).map((s) => s.path)));
    } catch (e) {
      if (force) toast(tx("Tarama yapılamadı: {0}", e instanceof Error ? e.message : String(e)));
    }
  }, [toast]);

  const hasAccounts = usable.length > 0;
  useEffect(() => {
    if (hasAccounts) void scan(false);
  }, [hasAccounts, scan]);
  // Listeyi kullanıcı kendisi gösterir (ör. eski bilgisayardan kopyalanan
  // Stream_Autocomplete_….dat ya da .nk2 dosyası).
  const pickManual = useCallback(async () => {
    const [path] = await pickFiles({
      title: tx("Outlook otomatik tamamlama dosyasını seçin"),
      filters: [{ name: tx("Outlook otomatik tamamlama (.dat, .nk2)"), extensions: ["dat", "nk2"] }, { name: tx("Tüm dosyalar"), extensions: ["*"] }],
    });
    if (!path) return;
    try {
      const [source] = await call({ cmd: "inspect_outlook_autocomplete", args: { path } });
      if (!source || source.entries === 0) { toast(tx("Seçilen dosyada e-posta adresi bulunamadı.")); return; }
      setNotFound(false);
      setSources((prev) => [source, ...prev.filter((s) => s.path !== source.path)]);
      setChosen((prev) => new Set([...prev, source.path]));
    } catch (e) {
      toast(tx("Bu dosya okunamadı: {0}", e instanceof Error ? e.message : String(e)));
    }
  }, [toast]);

  useEffect(() => {
    const onScan = () => void scan(true);
    const onPick = () => void pickManual();
    window.addEventListener(AUTOCOMPLETE_SCAN_EVENT, onScan);
    window.addEventListener(AUTOCOMPLETE_PICK_EVENT, onPick);
    return () => { window.removeEventListener(AUTOCOMPLETE_SCAN_EVENT, onScan); window.removeEventListener(AUTOCOMPLETE_PICK_EVENT, onPick); };
  }, [scan, pickManual]);
  useEffect(() => {
    if (!usable.some((a) => a.id === accountId) && usable[0]) setAccountId(usable[0].id);
  }, [usable, accountId]);

  if (usable.length === 0) return null;
  if (sources.length === 0) {
    if (!notFound) return null;
    return (
      <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") setNotFound(false); e.stopPropagation(); }}>
        <section className="dialog small" role="dialog" aria-label={tx("Outlook otomatik tamamlama listesi")}>
          <header className="dialog-head">
            <h2>{tx("Liste bulunamadı")}</h2>
            <button className="ghost" onClick={() => setNotFound(false)} aria-label={tx("Kapat")}>✕</button>
          </header>
          <div className="form">
            <p className="hint">{tx("Bu bilgisayarda Outlook otomatik tamamlama listesi bulunamadı. Dosyayı kendiniz gösterebilirsiniz: Outlook 2010 ve sonrası için")} <code>%LOCALAPPDATA%\Microsoft\Outlook\RoamCache</code> {tx("klasöründeki")} <code>Stream_Autocomplete_….dat</code>{tx(", eski sürümler için")} <code>.nk2</code> {tx("dosyası.")}</p>
            <footer className="dialog-foot">
              <button className="primary" onClick={() => void pickManual()}>{tx("Dosya seç…")}</button>
              <button className="ghost" onClick={() => setNotFound(false)}>{tx("Kapat")}</button>
            </footer>
          </div>
        </section>
      </div>
    );
  }

  const close = (remember: boolean) => {
    if (remember) markHandled(sources);
    setSources([]);
    setError(null);
  };
  const run = async () => {
    setBusy(true);
    setError(null);
    try {
      let added = 0;
      for (const s of sources.filter((x) => chosen.has(x.path))) {
        added += await call({ cmd: "import_outlook_autocomplete", args: { path: s.path, account_id: accountId } });
      }
      const account = usable.find((a) => a.id === accountId);
      toast(added > 0
        ? tx("{0} adres “{1}” hesabının önerilerine eklendi.", added.toLocaleString(LOCALE), account?.display_name ?? "")
        : tx("Listedeki adreslerin hepsi zaten kayıtlıydı."));
      close(true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") close(false); e.stopPropagation(); }}>
      <section className="dialog small" role="dialog" aria-label={tx("Outlook otomatik tamamlama listesi")}>
        <header className="dialog-head">
          <h2>{tx("Outlook otomatik tamamlama listesi bulundu")}</h2>
          <button className="ghost" onClick={() => close(false)} aria-label={tx("Kapat")}>✕</button>
        </header>
        <form className="form" onSubmit={(e) => { e.preventDefault(); void run(); }}>
          <p className="hint">{tx("Outlook'ta alıcı yazarken çıkan adresler bulundu. Aktarılan adresler seçtiğiniz hesabın kişilerine (“Önerilen Kişiler (Outlook)”) kaydedilir ve o hesapla yazarken Kime/Bilgi alanında önerilir.")}</p>
          {sources.map((s) => (
            <label key={s.path} className="check" title={s.path}>
              <input type="checkbox" checked={chosen.has(s.path)}
                onChange={(e) => setChosen((prev) => { const n = new Set(prev); if (e.target.checked) n.add(s.path); else n.delete(s.path); return n; })} />
              {fileLabel(s)} — <b>{s.entries.toLocaleString(LOCALE)} adres</b>
            </label>
          ))}
          <label><span>{tx("Hangi hesaba?")}</span>
            <select value={accountId} onChange={(e) => setAccountId(e.target.value)}>
              {usable.map((a) => <option key={a.id} value={a.id}>{a.display_name} &lt;{a.email_address}&gt;</option>)}
            </select>
          </label>
          {error && <div className="form-error" role="alert">{error}</div>}
          <footer className="dialog-foot">
            <button className="primary" type="submit" disabled={busy || chosen.size === 0 || !accountId}>{busy ? tx("Aktarılıyor…") : tx("Aktar")}</button>
            <button className="ghost" type="button" onClick={() => void pickManual()}>{tx("Başka dosya seç…")}</button>
            <button className="ghost" type="button" onClick={() => close(false)}>{tx("Şimdi değil")}</button>
            <button className="ghost" type="button" onClick={() => close(true)}>{tx("Bir daha sorma")}</button>
          </footer>
        </form>
      </section>
    </div>
  );
}
