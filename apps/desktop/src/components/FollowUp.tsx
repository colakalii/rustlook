// Outlook "Takip için bayrakla": hızlı bayraklar (Bugün, Yarın, Bu hafta,
// Gelecek hafta, Tarih yok), Özel tarih ve Anımsatıcı ekle penceresi,
// Tamamlandı / Bayrağı kaldır. Son tarih iş günü sonu (17:00) kabul edilir.

import { useEffect, useRef, useState } from "react";
import { BridgeFailure, call } from "../bridge/client";
import type { FollowUpView } from "../bridge/contract";

import { LOCALE, tx } from "../i18n";
const END_OF_DAY = 17;

function at(date: Date, hour: number, minute = 0) {
  const d = new Date(date);
  d.setHours(hour, minute, 0, 0);
  return d.getTime();
}

function addDays(date: Date, days: number) {
  const d = new Date(date);
  d.setDate(d.getDate() + days);
  return d;
}

/** Bu haftanın cuması (hafta sonuysa bugün) ya da gelecek haftanın cuması. */

/** Bu haftanın cuması (hafta sonuysa bugün) ya da gelecek haftanın cuması. */
function fridayOf(date: Date, nextWeek: boolean) {
  const day = date.getDay(); // 0 pazar … 6 cumartesi
  if (nextWeek) {
    const toMonday = (8 - day) % 7 || 7;
    return addDays(date, toMonday + 4);
  }
  return day >= 1 && day <= 5 ? addDays(date, 5 - day) : date;
}

export type QuickFlag = "today" | "tomorrow" | "this_week" | "next_week" | "no_date";

export const QUICK_LABEL: Record<QuickFlag, string> = {
  today: tx("Bugün"), tomorrow: tx("Yarın"), this_week: tx("Bu hafta"), next_week: tx("Gelecek hafta"), no_date: tx("Tarih yok"),
};

export function quickDue(flag: QuickFlag, now = new Date()): number | null {
  switch (flag) {
    case "today": return at(now, END_OF_DAY);
    case "tomorrow": return at(addDays(now, 1), END_OF_DAY);
    case "this_week": return at(fridayOf(now, false), END_OF_DAY);
    case "next_week": return at(fridayOf(now, true), END_OF_DAY);
    case "no_date": return null;
  }
}

export const dueText = (ms: number | null) => {
  if (ms == null) return tx("tarih yok");
  const d = new Date(ms);
  const today = new Date();
  const days = Math.round((at(d, 0) - at(today, 0)) / 86_400_000);
  const time = d.toLocaleTimeString(LOCALE, { hour: "2-digit", minute: "2-digit" });
  if (days === 0) return tx("bugün {0}", time);
  if (days === 1) return tx("yarın {0}", time);
  if (days === -1) return tx("dün {0}", time);
  return d.toLocaleString(LOCALE, { weekday: "short", day: "numeric", month: "long", hour: "2-digit", minute: "2-digit" });
};

const message = (e: unknown) => (e instanceof BridgeFailure ? e.message : String(e));

/** `datetime-local` biçimi (yerel saat). */

/** `datetime-local` biçimi (yerel saat). */
function localInput(ms: number) {
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export async function setQuick(ids: string[], flag: QuickFlag) {
  const due = quickDue(flag);
  for (const id of ids) await call({ cmd: "set_follow_up", args: { message_id: id, due_at: due, reminder_at: null } });
}

export async function completeFollowUp(ids: string[]) {
  await call({ cmd: "complete_follow_up", args: { message_ids: ids } });
}

export async function clearFollowUp(ids: string[]) {
  await call({ cmd: "clear_follow_up", args: { message_ids: ids } });
}

/** Özel tarih / Anımsatıcı ekle penceresi. */

/** Özel tarih / Anımsatıcı ekle penceresi. */
export function FollowUpDialog({ ids, current, withReminder, onClose, toast }: {
  ids: string[]; current: FollowUpView | null; withReminder: boolean; onClose: () => void; toast: (t: string) => void;
}) {
  const defaultDue = current?.due_at ?? quickDue("tomorrow") ?? Date.now();
  const [due, setDue] = useState(localInput(defaultDue));
  const [hasDue, setHasDue] = useState(current ? current.due_at != null : true);
  const [remind, setRemind] = useState(withReminder || current?.reminder_at != null);
  const [reminder, setReminder] = useState(localInput(current?.reminder_at ?? Math.max(Date.now() + 3_600_000, defaultDue - 8 * 3_600_000)));
  const [busy, setBusy] = useState(false);

  async function save() {
    const dueAt = hasDue ? new Date(due).getTime() : null;
    const reminderAt = remind ? new Date(reminder).getTime() : null;
    if (reminderAt != null && reminderAt <= Date.now()) return toast(tx("Anımsatıcı zamanı gelecekte olmalı."));
    setBusy(true);
    try {
      for (const id of ids) await call({ cmd: "set_follow_up", args: { message_id: id, due_at: dueAt, reminder_at: reminderAt } });
      toast(reminderAt ? tx("Anımsatıcı kuruldu: {0}", dueText(reminderAt)) : tx("Takip için bayraklandı."));
      onClose();
    } catch (e) {
      toast(message(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") onClose(); e.stopPropagation(); }}>
      <section className="dialog small" role="dialog" aria-label={tx("Özel takip")}>
        <header className="dialog-head">
          <h2>{withReminder ? tx("Anımsatıcı ekle") : tx("Özel")}</h2>
          <button className="ghost" onClick={onClose} aria-label={tx("Kapat")}>✕</button>
        </header>
        <div className="form">
          <p className="muted">{tx("Bayrak, ileti için bir yapılacak oluşturur. Anımsatıcı kurarsanız Rustlook o saatte pencereyi öne getirip hatırlatır.")}</p>
          <label className="check"><input type="checkbox" checked={hasDue} onChange={(e) => setHasDue(e.target.checked)} /> {tx("Son tarih")}</label>
          <input type="datetime-local" value={due} disabled={!hasDue} onChange={(e) => setDue(e.target.value)} aria-label={tx("Son tarih")} />
          <label className="check"><input type="checkbox" checked={remind} onChange={(e) => setRemind(e.target.checked)} /> {tx("Anımsatıcı")}</label>
          <input type="datetime-local" value={reminder} disabled={!remind} onChange={(e) => setReminder(e.target.value)} aria-label={tx("Anımsatıcı zamanı")} />
        </div>
        <footer className="dialog-foot">
          <button className="primary" disabled={busy} onClick={() => void save()}>{tx("Tamam")}</button>
          <button className="ghost" onClick={onClose}>{tx("Vazgeç")}</button>
        </footer>
      </section>
    </div>
  );
}

/** "Takip ▾" açılır menüsü (araç çubuğu ve okuma bölmesi). */

/** "Takip ▾" açılır menüsü (araç çubuğu ve okuma bölmesi). */
export function FollowUpMenu({ ids, flagged, toast, label = tx("Takip") }: {
  ids: string[]; flagged: boolean; toast: (t: string) => void; label?: string;
}) {
  const [open, setOpen] = useState(false);
  const [dialog, setDialog] = useState<null | { reminder: boolean; current: FollowUpView | null }>(null);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => { if (!ref.current?.contains(e.target as Node)) setOpen(false); };
    window.addEventListener("mousedown", close);
    return () => window.removeEventListener("mousedown", close);
  }, [open]);
  const run = (f: () => Promise<void>, done: string) => {
    setOpen(false);
    void f().then(() => toast(done)).catch((e) => toast(message(e)));
  };
  const custom = (reminder: boolean) => {
    setOpen(false);
    const first = ids[0];
    if (!first) return;
    void call({ cmd: "get_follow_up", args: { message_id: first } }).then((current) => setDialog({ reminder, current })).catch(() => setDialog({ reminder, current: null }));
  };
  return (
    <div className="menu-wrap" ref={ref}>
      <button className={flagged ? "flag-on" : ""} disabled={ids.length === 0} aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(!open)} title={tx("Takip için bayrakla (Insert)")}>
        <span className="flag-glyph" aria-hidden>⚑</span> {label} ▾
      </button>
      {open && (
        <ul className="menu" role="menu">
          {(Object.keys(QUICK_LABEL) as QuickFlag[]).map((q) => (
            <li key={q}><button role="menuitem" onClick={() => run(() => setQuick(ids, q), tx("Takip: {0}", QUICK_LABEL[q].toLocaleLowerCase(LOCALE)))}>
              <span>{QUICK_LABEL[q]}</span><span className="menu-hint">{q === "no_date" ? "" : dueText(quickDue(q))}</span>
            </button></li>
          ))}
          <li><button role="menuitem" onClick={() => custom(false)}>{tx("Özel…")}</button></li>
          <li className="sep" role="separator" />
          <li><button role="menuitem" onClick={() => custom(true)}>{tx("Anımsatıcı ekle…")}</button></li>
          <li className="sep" role="separator" />
          <li><button role="menuitem" disabled={!flagged} onClick={() => run(() => completeFollowUp(ids), tx("Tamamlandı olarak işaretlendi."))}>{tx("Tamamlandı olarak işaretle")}</button></li>
          <li><button role="menuitem" disabled={!flagged} onClick={() => run(() => clearFollowUp(ids), tx("Bayrak kaldırıldı."))}>{tx("Bayrağı kaldır")}</button></li>
        </ul>
      )}
      {dialog && <FollowUpDialog ids={ids} current={dialog.current} withReminder={dialog.reminder} onClose={() => setDialog(null)} toast={toast} />}
    </div>
  );
}
