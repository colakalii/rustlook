// Durum çubuğu ve "Gönder/Al ilerlemesi" paneli (Outlook'taki gibi): hangi
// hesabın hangi klasörü eşitlediği, kaç iletinin indiği ve sonraki turlara
// kalan eski ileti sayısı.

import { useEffect, useMemo, useState } from "react";
import { call, onEvent } from "../bridge/client";
import type { AccountStatus, AccountSummary, SyncProgressView } from "../bridge/contract";
import { STATE_LABEL } from "./Settings";
import { DailyStats } from "./DailyStats";
import { BarChart3 } from "lucide-react";

import { LOCALE, tx } from "../i18n";
interface FolderProgress extends SyncProgressView { at: number }

const n = (x: number) => x.toLocaleString(LOCALE);

export function SyncStatus({ accounts, info, open, onOpen }: {
  accounts: AccountSummary[]; info?: string; open: boolean; onOpen: (open: boolean) => void;
}) {
  const [statuses, setStatuses] = useState<Record<string, AccountStatus>>({});
  const [progress, setProgress] = useState<Record<string, Record<string, FolderProgress>>>({});
  const setOpen = onOpen;
  const [statsOpen, setStatsOpen] = useState(false);

  useEffect(() => {
    void call({ cmd: "account_statuses" }).then((list) => setStatuses(Object.fromEntries(list.map((s) => [s.account_id, s])))).catch(() => undefined);
    return onEvent((e) => {
      if (e.event === "account_status") setStatuses((s) => ({ ...s, [e.data.account_id]: e.data }));
      if (e.event === "sync_progress") {
        const p = e.data;
        setProgress((all) => ({ ...all, [p.account_id]: { ...all[p.account_id], [p.folder]: { ...p, at: Date.now() } } }));
      }
    });
  }, []);

  const name = (id: string) => accounts.find((a) => a.id === id)?.display_name ?? tx("Hesap");
  const active = useMemo(() => {
    const list: FolderProgress[] = [];
    for (const [id, folders] of Object.entries(progress)) {
      if (statuses[id]?.state !== "syncing" && statuses[id]?.state !== "connecting") continue;
      for (const f of Object.values(folders)) if (f.done < f.total) list.push(f);
    }
    return list.sort((a, b) => b.at - a.at);
  }, [progress, statuses]);
  const syncing = Object.values(statuses).filter((s) => s.state === "syncing" || s.state === "connecting");
  const problems = Object.values(statuses).filter((s) => s.state === "auth_required" || s.state === "offline");
  const backlog = Object.values(progress).flatMap((f) => Object.values(f)).reduce((sum, f) => sum + f.remaining, 0);

  let summary: string;
  const head = active[0];
  if (head) summary = tx("{0} · {1}: {2} / {3} ileti indiriliyor", name(head.account_id), head.folder, n(head.done), n(head.total));
  else if (syncing.length) summary = tx("Eşitleniyor: {0}", syncing.map((s) => name(s.account_id)).join(", "));
  else if (problems.length) summary = `${name(problems[0]!.account_id)}: ${STATE_LABEL[problems[0]!.state]}`;
  else if (accounts.length) summary = tx("Tüm klasörler güncel");
  else summary = tx("Hesap yok");

  return (
    <>
      <footer className={`statusbar${problems.length ? " warn" : ""}`}>
        {info && <span className="status-info">{info}</span>}
        <button className="status-main" onClick={() => setOpen(!open)} aria-expanded={open} title={tx("Gönder/Al ilerlemesini göster")}>
          {(syncing.length > 0 || head) && <span className="spinner" aria-hidden="true" />}
          <span>{summary}</span>
          {backlog > 0 && <span className="muted"> {tx("· eski iletiler arka planda:")} {n(backlog)} {tx("kaldı")}</span>}
        </button>
        <button className="ghost status-stats" onClick={() => setStatsOpen(true)} title={tx("Bugün gelen, okunmamış ve yanıt bekleyen postalar")}>
          <BarChart3 size={13} strokeWidth={1.8} /> {tx("Günlük istatistikler")}
        </button>
        <button className="ghost" onClick={() => void call({ cmd: "sync_now", args: {} })} title="F9">{tx("Gönder/Al")}</button>
      </footer>
      {statsOpen && <DailyStats accounts={accounts} onClose={() => setStatsOpen(false)} />}
      {open && (
        <section className="sync-panel" role="dialog" aria-label={tx("Gönder/Al ilerlemesi")}>
          <header className="dialog-head">
            <h2>{tx("Gönder/Al ilerlemesi")}</h2>
            <button className="ghost" onClick={() => setOpen(false)} aria-label={tx("Kapat")}>✕</button>
          </header>
          {accounts.length === 0 && <p className="empty">{tx("Hesap yok.")}</p>}
          <ul className="sync-accounts">
            {accounts.map((a) => {
              const st = statuses[a.id];
              const folders = Object.values(progress[a.id] ?? {}).sort((x, y) => y.at - x.at);
              return (
                <li key={a.id}>
                  <div className="sync-account-head">
                    <strong>{a.display_name}</strong>
                    <span className={`state state-${st?.state ?? "stopped"}`}>{st ? STATE_LABEL[st.state] : "—"}{st?.detail ? `: ${st.detail}` : ""}</span>
                    <button className="link" onClick={() => void call({ cmd: "sync_now", args: { account_id: a.id } })}>{tx("Şimdi eşitle")}</button>
                  </div>
                  {folders.length === 0 && <p className="muted small">{tx("Bu oturumda henüz indirme yapılmadı.")}</p>}
                  {folders.map((f) => (
                    <div key={f.folder} className="sync-folder">
                      <span className="sync-folder-name">{f.folder}</span>
                      <progress max={Math.max(f.total, 1)} value={f.total ? f.done : 1} />
                      <span className="muted small">
                        {f.done >= f.total ? "tamam" : `${n(f.done)} / ${n(f.total)}`}
                        {f.remaining > 0 && tx(" · {0} eski ileti sonraki turlarda", n(f.remaining))}
                      </span>
                    </div>
                  ))}
                </li>
              );
            })}
          </ul>
          <p className="hint">{tx("İlk eşitlemede en yeni iletiler önce iner; eski iletiler arka planda 1.000'lik partilerle tamamlanır.")}</p>
        </section>
      )}
    </>
  );
}
