// "Günlük istatistikler": seçilen gün (varsayılan bugün) gelen postaların
// toplamı, okunan/okunmamış ve yanıt bekleyen sayıları, ayrıca okunmamış ve
// yanıt bekleyen iletilerin listesi. Kullanıcı gün içinde posta kaçırmış mı
// görsün diye. Yeni posta geldikçe kendiliğinden yenilenir.

import { useCallback, useEffect, useState } from "react";
import { BarChart3, ChevronLeft, ChevronRight, RefreshCw } from "lucide-react";
import { call, onEvent } from "../bridge/client";
import type { AccountSummary, DailyItem, DailyStats as Stats } from "../bridge/contract";
import { openMessageWindow } from "../bridge/native";

import { LOCALE, tx } from "../i18n";
const DAY = 86_400_000;
const n = (x: number) => x.toLocaleString(LOCALE);

function dayStart(ms: number): number {
  const d = new Date(ms);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/** Yaz saati geçişlerinde de doğru: ertesi günün yerel gece yarısı. */

/** Yaz saati geçişlerinde de doğru: ertesi günün yerel gece yarısı. */
function nextDay(start: number): number {
  const d = new Date(start);
  d.setDate(d.getDate() + 1);
  return d.getTime();
}

function dayLabel(start: number): string {
  const today = dayStart(Date.now());
  if (start === today) return tx("Bugün");
  if (start === dayStart(today - DAY / 2)) return tx("Dün");
  return new Date(start).toLocaleDateString(LOCALE, { weekday: "long", day: "numeric", month: "long", year: "numeric" });
}

const time = (ms: number) => new Date(ms).toLocaleTimeString(LOCALE, { hour: "2-digit", minute: "2-digit" });
const pct = (part: number, whole: number) => (whole > 0 ? `%${Math.round((part / whole) * 100)}` : "");

function ItemList({ title, items, empty, accounts, multi }: {
  title: string; items: DailyItem[]; empty: string; accounts: AccountSummary[]; multi: boolean;
}) {
  return (
    <div className="daily-list">
      <h3>{title} <span className="muted">({n(items.length)}{items.length >= 200 ? "+" : ""})</span></h3>
      {items.length === 0 ? <p className="muted">{empty}</p> : (
        <ul>
          {items.map((i) => (
            <li key={i.message_id}>
              <button className={`daily-item${i.is_read ? "" : " unread"}`} onClick={() => void openMessageWindow(i.message_id, i.subject)} title={tx("İletiyi aç")}>
                <span className="daily-time">{time(i.received_at)}</span>
                <span className="daily-from">{i.from || tx("(gönderen yok)")}</span>
                <span className="daily-subject">{i.subject || tx("(konu yok)")}</span>
                {multi && <span className="daily-account muted">{accounts.find((a) => a.id === i.account_id)?.display_name ?? ""}</span>}
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function DailyStats({ accounts, onClose }: { accounts: AccountSummary[]; onClose: () => void }) {
  const [day, setDay] = useState(() => dayStart(Date.now()));
  const [stats, setStats] = useState<Stats | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<"unanswered" | "unread">("unanswered");

  const load = useCallback(() => {
    call({ cmd: "daily_stats", args: { from: day, to: nextDay(day) } })
      .then((s) => { setStats(s); setError(null); })
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)));
  }, [day]);

  useEffect(() => { load(); }, [load]);

  // Yeni posta veya okundu/yanıtlandı değişikliği gelince (en çok 2 sn'de bir) yenile.
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const stop = onEvent((e) => {
      if (e.event !== "changed" && e.event !== "resync") return;
      clearTimeout(timer);
      timer = setTimeout(load, 2000);
    });
    return () => { stop(); clearTimeout(timer); };
  }, [load]);

  const t = stats?.total;
  const isToday = day === dayStart(Date.now());
  const multi = (stats?.accounts.length ?? 0) > 1;
  const tiles: [string, number, string, string][] = t ? [
    [tx("Gelen"), t.total, "", ""],
    [tx("Okunan"), t.read, pct(t.read, t.total), "ok"],
    [tx("Okunmamış"), t.unread, pct(t.unread, t.total), t.unread > 0 ? "warn" : "ok"],
    [tx("Yanıt bekleyen"), t.unanswered, "", t.unanswered > 0 ? "warn" : "ok"],
  ] : [];

  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") onClose(); e.stopPropagation(); }}>
      <section className="dialog daily-dialog" role="dialog" aria-label={tx("Günlük istatistikler")}>
        <header className="dialog-head">
          <h2><BarChart3 size={18} strokeWidth={1.6} /> {tx("Günlük istatistikler")}</h2>
          <button className="ghost" onClick={onClose} aria-label={tx("Kapat")}>✕</button>
        </header>
        <div className="form">
          <div className="daily-day">
            <button className="ghost" onClick={() => setDay(dayStart(day - DAY / 2))} title={tx("Önceki gün")} aria-label={tx("Önceki gün")}><ChevronLeft size={16} /></button>
            <strong>{dayLabel(day)}</strong>
            <button className="ghost" onClick={() => setDay(nextDay(day))} disabled={isToday} title={tx("Sonraki gün")} aria-label={tx("Sonraki gün")}><ChevronRight size={16} /></button>
            {!isToday && <button className="link" onClick={() => setDay(dayStart(Date.now()))}>{tx("Bugüne dön")}</button>}
            <button className="ghost daily-refresh" onClick={load} title={tx("Yenile")} aria-label={tx("Yenile")}><RefreshCw size={14} /></button>
          </div>
          {error && <div className="form-error" role="alert">{error}</div>}
          {t && (
            <>
              <div className="daily-tiles">
                {tiles.map(([label, value, sub, tone]) => (
                  <div key={label} className={`daily-tile ${tone}`}>
                    <span className="daily-value">{n(value)}</span>
                    <span className="daily-label">{label}</span>
                    {sub && <span className="daily-sub muted">{sub}</span>}
                  </div>
                ))}
              </div>
              <p className="muted daily-note">
                {tx("Yanıtlanan:")} {n(t.answered)} {tx("· Bülten/bildirim (yanıt beklemez):")} {n(t.bulk)}{t.deleted > 0 ? tx(" · Silinen: {0}", n(t.deleted)) : ""}.
                {" "}{tx("Önemsiz E-posta ve kendi gönderdikleriniz sayılmaz; aynı ileti birden çok klasördeyse bir kez sayılır.")}
              </p>
              {multi && (
                <table className="daily-accounts">
                  <thead><tr><th>{tx("Hesap")}</th><th>{tx("Gelen")}</th><th>{tx("Okunan")}</th><th>{tx("Okunmamış")}</th><th>{tx("Yanıt bekleyen")}</th></tr></thead>
                  <tbody>
                    {stats!.accounts.map((c) => (
                      <tr key={c.account_id ?? "-"}>
                        <td>{accounts.find((a) => a.id === c.account_id)?.display_name ?? tx("Hesap")}</td>
                        <td>{n(c.total)}</td><td>{n(c.read)}</td><td>{n(c.unread)}</td><td>{n(c.unanswered)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
              <div className="daily-tabs" role="tablist">
                <button role="tab" aria-selected={tab === "unanswered"} className={tab === "unanswered" ? "active" : ""} onClick={() => setTab("unanswered")}>{tx("Yanıt bekleyenler")}</button>
                <button role="tab" aria-selected={tab === "unread"} className={tab === "unread" ? "active" : ""} onClick={() => setTab("unread")}>{tx("Okunmamışlar")}</button>
              </div>
              {tab === "unanswered"
                ? <ItemList title={tx("Yanıt bekleyen postalar")} items={stats!.unanswered_items} empty={tx("Yanıt bekleyen posta yok.")} accounts={accounts} multi={multi} />
                : <ItemList title={tx("Okunmamış postalar")} items={stats!.unread_items} empty={tx("Okunmamış posta yok.")} accounts={accounts} multi={multi} />}
            </>
          )}
          {!t && !error && <p className="muted">{tx("Hesaplanıyor…")}</p>}
        </div>
      </section>
    </div>
  );
}
