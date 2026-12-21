// Outlook tarzı şerit: üstte sekmeler, altında etiketli gruplar; büyük
// (simge üstte, ad altta) ve küçük (simge solda) düğmeler, açılır menüler.

import { useEffect, useRef, useState, type ReactNode } from "react";
import type { LucideIcon } from "lucide-react";
import { ChevronDown, ChevronUp, Pin } from "lucide-react";

import { tx } from "../i18n";
export interface RibbonTab { id: string; label: string }

export function RibbonTabs({ tabs, active, onTab, onFile, collapsed, onToggle, children }: {
  tabs: RibbonTab[]; active: string; onTab: (id: string) => void; onFile: () => void;
  collapsed: boolean; onToggle: () => void; children?: ReactNode;
}) {
  return (
    <div className="ribbon-tabs" role="tablist" aria-label={tx("Şerit")}>
      <button className="file-tab" onClick={onFile}>{tx("Dosya")}</button>
      {tabs.map((t) => (
        <button key={t.id} role="tab" aria-selected={t.id === active} className={t.id === active ? "active" : ""}
          onClick={() => onTab(t.id)} onDoubleClick={onToggle}>{t.label}</button>
      ))}
      <div className="ribbon-tabs-extra">{children}</div>
      <button className="ribbon-collapse" onClick={onToggle} title={collapsed ? tx("Şeridi sabitle") : tx("Şeridi daralt (Ctrl+F1)")}
        aria-label={collapsed ? tx("Şeridi sabitle") : tx("Şeridi daralt")}>
        {collapsed ? <Pin size={14} /> : <ChevronUp size={14} />}
      </button>
    </div>
  );
}

export function RibbonBar({ children }: { children: ReactNode }) {
  return <div className="ribbon-bar" role="toolbar">{children}</div>;
}

export function Group({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="r-group" role="group" aria-label={label}>
      <div className="r-group-body">{children}</div>
      <div className="r-group-label">{label}</div>
    </div>
  );
}

/** Küçük düğmeleri üst üste dizer (Outlook'ta üç satır). */

/** Küçük düğmeleri üst üste dizer (Outlook'ta üç satır). */
export function Stack({ children }: { children: ReactNode }) {
  return <div className="r-stack">{children}</div>;
}

interface ButtonProps {
  icon: LucideIcon; label: string; onClick?: () => void; disabled?: boolean; title?: string;
  active?: boolean; className?: string; tone?: string;
}

export function Big({ icon: Icon, label, onClick, disabled, title, active, tone }: ButtonProps) {
  return (
    <button className={`r-big${active ? " on" : ""}`} onClick={onClick} disabled={disabled} title={title ?? label.replace(/\n/g, " ")}>
      <Icon size={30} strokeWidth={1.5} style={tone ? { color: tone } : undefined} aria-hidden />
      <span>{label}</span>
    </button>
  );
}

export function Small({ icon: Icon, label, onClick, disabled, title, active, tone }: ButtonProps) {
  return (
    <button className={`r-small${active ? " on" : ""}`} onClick={onClick} disabled={disabled} title={title ?? label.replace(/\n/g, " ")}>
      <Icon size={16} strokeWidth={1.75} style={tone ? { color: tone } : undefined} aria-hidden />
      <span>{label}</span>
    </button>
  );
}

export type DropItem = { label: string; icon?: LucideIcon; onClick: () => void; checked?: boolean; disabled?: boolean } | null;

/** Açılır menülü düğme (büyük ya da küçük). */

/** Açılır menülü düğme (büyük ya da küçük). */
export function Drop({ icon: Icon, label, items, disabled, title, big, tone }: {
  icon: LucideIcon; label: string; items: DropItem[]; disabled?: boolean; title?: string; big?: boolean; tone?: string;
}) {
  const [open, setOpen] = useState(false);
  const [at, setAt] = useState<{ left: number; top: number } | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => { if (!ref.current?.contains(e.target as Node)) setOpen(false); };
    const esc = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
    window.addEventListener("mousedown", close);
    window.addEventListener("keydown", esc);
    return () => { window.removeEventListener("mousedown", close); window.removeEventListener("keydown", esc); };
  }, [open]);
  return (
    <div className="r-drop" ref={ref}>
      <button className={big ? "r-big" : "r-small"} onClick={(e) => {
        // Şerit yatay kaydırılabildiği için menü sabit konumda (taşma kesmesin).
        const r = e.currentTarget.getBoundingClientRect();
        setAt({ left: Math.min(r.left, window.innerWidth - 250), top: r.bottom + 2 });
        setOpen(!open);
      }} disabled={disabled} title={title ?? label.replace(/\n/g, " ")}
        aria-haspopup="menu" aria-expanded={open}>
        <Icon size={big ? 30 : 16} strokeWidth={big ? 1.5 : 1.75} style={tone ? { color: tone } : undefined} aria-hidden />
        <span>{label} <ChevronDown size={11} className="caret" aria-hidden /></span>
      </button>
      {open && (
        <div className="r-menu" role="menu" style={at ? { position: "fixed", left: at.left, top: at.top } : undefined}>
          {items.map((item, i) => item === null ? <hr key={i} /> : (
            <button key={i} role="menuitem" disabled={item.disabled} onClick={() => { setOpen(false); item.onClick(); }}>
              <span className="r-menu-icon">{item.checked ? "✓" : item.icon ? <item.icon size={16} strokeWidth={1.75} aria-hidden /> : null}</span>
              {item.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
