// Haftalık takvim ızgarası: tüm gün satırı, saat ızgarası, çakışan
// etkinlikler için sütun yerleşimi, şu an çizgisi ve davet yanıtı.

import { useEffect, useMemo, useRef, useState } from "react";
import { call } from "../bridge/client";
import type { CalendarView, OccurrenceView } from "../bridge/contract";
import { useQuery } from "../bridge/useQuery";

import { LOCALE, tx } from "../i18n";
const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const PX_PER_HOUR = 48;

export function startOfWeek(t: number) {
  const d = new Date(t);
  d.setHours(0, 0, 0, 0);
  d.setDate(d.getDate() - ((d.getDay() + 6) % 7));
  return d.getTime();
}

interface Placed { o: OccurrenceView; column: number; columns: number }

// Çakışan etkinlik kümelerini eşit sütunlara böler.
function layout(day: OccurrenceView[]): Placed[] {
  const sorted = [...day].sort((a, b) => a.start - b.start || b.end - a.end);
  const placed: Placed[] = [];
  let cluster: Placed[] = [];
  let clusterEnd = -Infinity;
  const flush = () => {
    const columns = Math.max(1, ...cluster.map((p) => p.column + 1));
    cluster.forEach((p) => (p.columns = columns));
    placed.push(...cluster);
    cluster = [];
  };
  for (const o of sorted) {
    if (o.start >= clusterEnd) {
      flush();
      clusterEnd = -Infinity;
    }
    let column = 0;
    while (cluster.some((p) => p.column === column && p.o.end > o.start)) column++;
    cluster.push({ o, column, columns: 1 });
    clusterEnd = Math.max(clusterEnd, o.end);
  }
  flush();
  return placed;
}

const fmt = (ms: number) => new Date(ms).toLocaleTimeString(LOCALE, { hour: "2-digit", minute: "2-digit" });

export function CalendarWeek({ weekStart, onWeek }: { weekStart: number; onWeek: (t: number) => void }) {
  const from = weekStart;
  const to = weekStart + 7 * DAY;
  const { data: calendars } = useQuery<CalendarView[]>({ query: "calendar" }, () => call({ cmd: "list_calendars" }), []);
  const { data } = useQuery<OccurrenceView[]>({ query: "calendar" }, () => call({ cmd: "calendar_range", args: { from, to } }), [from]);
  const [open, setOpen] = useState<OccurrenceView | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now());
  const scroller = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(t);
  }, []);
  useEffect(() => {
    scroller.current?.scrollTo({ top: 7.5 * PX_PER_HOUR });
  }, []);

  const color = (id: string) => calendars?.find((c) => c.id === id)?.color ?? "#2f6fd0";
  const days = Array.from({ length: 7 }, (_, i) => from + i * DAY);
  const byDay = useMemo(
    () =>
      days.map((d) => ({
        allDay: (data ?? []).filter((o) => o.all_day && o.start < d + DAY && o.end > d),
        timed: layout((data ?? []).filter((o) => !o.all_day && o.start < d + DAY && o.end > d)),
      })),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [data, from],
  );

  async function respond(response: "accept" | "tentative" | "decline") {
    if (!open) return;
    const reply = await call({ cmd: "respond_invitation", args: { event_id: open.event_id, response } });
    setStatus(reply.removed_from_calendar ? tx("Reddedildi; toplantı takvimden kaldırıldı ve yanıt düzenleyene gönderildi.") : tx("Yanıt düzenleyene gönderildi."));
    setOpen(null);
  }

  const title = new Date(from).toLocaleDateString(LOCALE, { month: "long", year: "numeric" });
  return (
    <div className="calendar">
      <div className="cal-toolbar">
        <button onClick={() => onWeek(startOfWeek(Date.now()))}>{tx("Bugün")}</button>
        <button aria-label={tx("Önceki hafta")} onClick={() => onWeek(from - 7 * DAY)}>‹</button>
        <button aria-label={tx("Sonraki hafta")} onClick={() => onWeek(from + 7 * DAY)}>›</button>
        <h1>{title}</h1>
        <div className="legend">
          {calendars?.map((c) => (
            <span key={c.id}><i style={{ background: c.color ?? "#2f6fd0" }} />{c.name}</span>
          ))}
        </div>
      </div>
      {status && <div className="notice" role="status">{status}<button onClick={() => setStatus(null)}>{tx("Kapat")}</button></div>}
      <div className="cal-head">
        <div className="gutter" />
        {days.map((d, i) => {
          const today = new Date(d).toDateString() === new Date(now).toDateString();
          return (
            <div key={d} className={`day-head${today ? " today" : ""}`}>
              <span className="dow">{new Date(d).toLocaleDateString(LOCALE, { weekday: "short" })}</span>
              <span className="dom">{new Date(d).getDate()}</span>
              <div className="all-day">
                {byDay[i]?.allDay.map((o) => (
                  <button key={o.event_id} className="chip" style={{ borderColor: color(o.calendar_id) }} onClick={() => setOpen(o)}>{o.summary}</button>
                ))}
              </div>
            </div>
          );
        })}
      </div>
      <div className="cal-body" ref={scroller}>
        <div className="gutter">
          {Array.from({ length: 24 }, (_, h) => (
            <div key={h} className="hour-label" style={{ height: PX_PER_HOUR }}>{h > 0 ? `${String(h).padStart(2, "0")}:00` : ""}</div>
          ))}
        </div>
        {days.map((d, i) => (
          <div key={d} className="day-col" style={{ height: 24 * PX_PER_HOUR }}>
            {byDay[i]?.timed.map(({ o, column, columns }) => {
              const top = ((Math.max(o.start, d) - d) / HOUR) * PX_PER_HOUR;
              const height = Math.max(18, ((Math.min(o.end, d + DAY) - Math.max(o.start, d)) / HOUR) * PX_PER_HOUR - 2);
              return (
                <button
                  key={o.event_id + o.start}
                  className={`event show-${o.show_as}`}
                  style={{ top, height, left: `calc(${(column / columns) * 100}% + 2px)`, width: `calc(${100 / columns}% - 4px)`, ["--cal" as string]: color(o.calendar_id) }}
                  onClick={() => setOpen(o)}
                >
                  <strong>{o.summary}</strong>
                  {height > 34 && <span>{fmt(o.start)}–{fmt(o.end)}{o.location ? ` · ${o.location}` : ""}</span>}
                </button>
              );
            })}
            {now >= d && now < d + DAY && <div className="now-line" style={{ top: ((now - d) / HOUR) * PX_PER_HOUR }} />}
          </div>
        ))}
      </div>
      {open && (
        <div className="popover" role="dialog" aria-label={open.summary}>
          <h2>{open.summary}</h2>
          <p>{open.all_day ? tx("Tüm gün") : `${new Date(open.start).toLocaleDateString(LOCALE, { weekday: "long", day: "numeric", month: "long" })}, ${fmt(open.start)}–${fmt(open.end)}`}</p>
          {open.location && <p>{open.location}</p>}
          {open.summary.includes("yanıt bekliyor") /* demo data only */ && (
            <div className="actions">
              <button className="primary" onClick={() => void respond("accept")}>{tx("Kabul et")}</button>
              <button onClick={() => void respond("tentative")}>{tx("Belirsiz")}</button>
              <button onClick={() => void respond("decline")}>{tx("Reddet")}</button>
            </div>
          )}
          <button className="close" onClick={() => setOpen(null)}>{tx("Kapat")}</button>
        </div>
      )}
    </div>
  );
}
