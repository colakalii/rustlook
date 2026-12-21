// Takvim görünümünün sol bölmesi (Outlook'taki gibi): küçük ay takvimi ve
// takvim listesi. Bir güne tıklamak o haftayı açar.

import { useState } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { call } from "../bridge/client";
import type { CalendarView } from "../bridge/contract";
import { useQuery } from "../bridge/useQuery";
import { startOfWeek } from "./CalendarWeek";

import { LOCALE, tx } from "../i18n";
const DAY = 86_400_000;
const WEEKDAYS = [tx("Pt"), tx("Sa"), tx("Ça"), tx("Pe"), tx("Cu"), tx("Ct"), tx("Pa")];

export function MiniMonth({ weekStart, onWeek }: { weekStart: number; onWeek: (t: number) => void }) {
  const [month, setMonth] = useState(() => { const d = new Date(weekStart); return new Date(d.getFullYear(), d.getMonth(), 1).getTime(); });
  const { data: calendars } = useQuery<CalendarView[]>({ query: "none" }, () => call({ cmd: "list_calendars" }), []);
  const first = new Date(month);
  const gridStart = startOfWeek(first.getTime());
  const today = new Date().toDateString();
  const cells = Array.from({ length: 42 }, (_, i) => new Date(gridStart + i * DAY + 2 * 3_600_000));
  const shift = (n: number) => setMonth(new Date(first.getFullYear(), first.getMonth() + n, 1).getTime());
  const weekEnd = weekStart + 7 * DAY;
  return (
    <div className="mini-cal">
      <div className="mini-head">
        <button className="ghost" onClick={() => shift(-1)} aria-label={tx("Önceki ay")}><ChevronLeft size={15} /></button>
        <span>{first.toLocaleDateString(LOCALE, { month: "long", year: "numeric" })}</span>
        <button className="ghost" onClick={() => shift(1)} aria-label={tx("Sonraki ay")}><ChevronRight size={15} /></button>
      </div>
      <div className="mini-grid" role="grid">
        {WEEKDAYS.map((d) => <span key={d} className="mini-dow">{d}</span>)}
        {cells.map((d) => {
          const t = d.getTime();
          const cls = [
            d.getMonth() !== first.getMonth() ? "other" : "",
            d.toDateString() === today ? "today" : "",
            t >= weekStart && t < weekEnd ? "in-week" : "",
          ].join(" ");
          return <button key={t} className={`mini-day ${cls}`} onClick={() => onWeek(startOfWeek(t))}>{d.getDate()}</button>;
        })}
      </div>
      <h3 className="mini-title">{tx("Takvimlerim")}</h3>
      <ul className="mini-calendars">
        {(calendars ?? []).map((c) => (
          <li key={c.id}><i style={{ background: c.color ?? "#2f6fd0" }} aria-hidden />{c.name}</li>
        ))}
        {calendars && calendars.length === 0 && <li className="muted">{tx("Takvim yok.")}</li>}
      </ul>
    </div>
  );
}
