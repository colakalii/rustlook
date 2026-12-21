// Anımsatıcı penceresi (Outlook gibi): çalan anımsatıcılar sağ altta
// listelenir; öğeyi aç, ertele veya kapat. Pencere tepsideyse kabuk öne getirir.

import { useEffect, useState } from "react";
import { BridgeFailure, call, onEvent } from "../bridge/client";
import type { ReminderView } from "../bridge/contract";
import { dueText } from "./FollowUp";

import { tx } from "../i18n";
const SNOOZE: [number, string][] = [
  [5, "5 dakika"], [10, "10 dakika"], [15, "15 dakika"], [30, "30 dakika"], [60, "1 saat"], [240, "4 saat"], [1440, tx("1 gün")],
];

export function Reminders({ onOpen, toast }: { onOpen: (messageId: string) => void; toast: (t: string) => void }) {
  const [items, setItems] = useState<ReminderView[]>([]);
  const [snooze, setSnooze] = useState(10);

  useEffect(() => onEvent((e) => {
    if (e.event !== "changed" || e.data.type !== "reminder_fired") return;
    const id = (e.data as { reminder_id: string }).reminder_id;
    void call({ cmd: "reminder_info", args: { reminder_id: id } }).then((info) => {
      if (info) setItems((list) => [info, ...list.filter((x) => x.reminder_id !== info.reminder_id)]);
    });
  }), []);

  if (items.length === 0) return null;
  const drop = (id: string) => setItems((list) => list.filter((x) => x.reminder_id !== id));
  const act = (id: string, f: () => Promise<unknown>) =>
    void f().then(() => drop(id)).catch((e) => toast(e instanceof BridgeFailure ? e.message : String(e)));

  return (
    <aside className="reminders" role="alertdialog" aria-label={tx("Anımsatıcılar")}>
      <header>
        <strong>{items.length === 1 ? tx("1 anımsatıcı") : tx("{0} anımsatıcı", items.length)}</strong>
        <label>{tx("Ertele:")} <select value={snooze} onChange={(e) => setSnooze(Number(e.target.value))}>
          {SNOOZE.map(([m, l]) => <option key={m} value={m}>{l}</option>)}
        </select></label>
      </header>
      <ul>
        {items.map((r) => (
          <li key={r.reminder_id}>
            <div className="reminder-title"><span className="flag-glyph" aria-hidden>{r.message_id ? "⚑" : "◷"}</span> {r.title || tx("(konu yok)")}</div>
            <div className="muted">{r.due_at ? tx("Son tarih: {0}", dueText(r.due_at)) : tx("Tarih yok")}{r.location ? ` · ${r.location}` : ""}</div>
            <div className="reminder-actions">
              {r.message_id && <button onClick={() => { onOpen(r.message_id!); }}>{tx("Öğeyi aç")}</button>}
              <button onClick={() => act(r.reminder_id, () => call({ cmd: "snooze_reminder", args: { reminder_id: r.reminder_id, minutes: snooze } }))}>{tx("Ertele")}</button>
              <button className="primary" onClick={() => act(r.reminder_id, () => call({ cmd: "dismiss_reminder", args: { reminder_id: r.reminder_id } }))}>{tx("Kapat")}</button>
            </div>
          </li>
        ))}
      </ul>
      {items.length > 1 && (
        <footer><button className="link" onClick={() => {
          for (const r of items) act(r.reminder_id, () => call({ cmd: "dismiss_reminder", args: { reminder_id: r.reminder_id } }));
        }}>{tx("Tümünü kapat")}</button></footer>
      )}
    </aside>
  );
}
