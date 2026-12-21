// Ortak sağ tık menüsü ve ad soran küçük pencere.

import { useEffect, useRef, useState } from "react";

import { tx } from "../i18n";
export type MenuItem = [string, () => void] | null;

/** Sağ tık menüsü: dışarı tıklayınca veya Esc ile kapanır, ekrandan taşmaz. */

/** Sağ tık menüsü: dışarı tıklayınca veya Esc ile kapanır, ekrandan taşmaz. */
export function ContextMenu({ x, y, items, onClose }: { x: number; y: number; items: MenuItem[]; onClose: () => void }) {
  const ref = useRef<HTMLUListElement>(null);
  const [pos, setPos] = useState({ left: x, top: y });
  useEffect(() => {
    const el = ref.current;
    if (el) setPos({ left: Math.min(x, window.innerWidth - el.offsetWidth - 8), top: Math.min(y, window.innerHeight - el.offsetHeight - 8) });
    const close = (e: Event) => { if (!(e.target instanceof Node && el?.contains(e.target))) onClose(); };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("mousedown", close);
    window.addEventListener("keydown", key);
    window.addEventListener("blur", onClose);
    return () => { window.removeEventListener("mousedown", close); window.removeEventListener("keydown", key); window.removeEventListener("blur", onClose); };
  }, [x, y, onClose]);
  return (
    <ul className="menu context" role="menu" ref={ref} style={pos}>
      {items.map((item, i) => item ? (
        <li key={i}><button role="menuitem" onClick={() => { onClose(); item[1](); }}>{item[0]}</button></li>
      ) : <li key={i} className="sep" role="separator" />)}
    </ul>
  );
}

/** Tek alanlı ad penceresi (Yeni klasör, Yeniden adlandır). */

/** Tek alanlı ad penceresi (Yeni klasör, Yeniden adlandır). */
export function PromptDialog({ title, label, initial = "", ok = tx("Tamam"), onOk, onClose }: {
  title: string; label: string; initial?: string; ok?: string; onOk: (value: string) => Promise<void> | void; onClose: () => void;
}) {
  const [value, setValue] = useState(initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function submit() {
    if (!value.trim()) return setError(tx("Bir ad girin."));
    setBusy(true);
    try {
      await onOk(value.trim());
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="overlay" role="presentation" onKeyDown={(e) => { if (e.key === "Escape") onClose(); e.stopPropagation(); }}>
      <section className="dialog small" role="dialog" aria-label={title}>
        <header className="dialog-head"><h2>{title}</h2><button className="ghost" onClick={onClose} aria-label={tx("Kapat")}>✕</button></header>
        <div className="form">
          <label><span>{label}</span>
            <input autoFocus value={value} onChange={(e) => setValue(e.target.value)} onFocus={(e) => e.target.select()}
              onKeyDown={(e) => { if (e.key === "Enter") void submit(); }} />
          </label>
          {error && <div className="form-error" role="alert">{error}</div>}
        </div>
        <footer className="dialog-foot">
          <button className="primary" disabled={busy} onClick={() => void submit()}>{ok}</button>
          <button className="ghost" onClick={onClose}>{tx("Vazgeç")}</button>
        </footer>
      </section>
    </div>
  );
}
