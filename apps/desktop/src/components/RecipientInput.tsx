// Alıcı kutusu: yazılan son adrese göre öneri listesi (kişiler, Outlook'tan
// aktarılan otomatik tamamlama listesi ve gönderilmiş postalardaki alıcılar).
// ↑/↓ ile seçilir, Enter veya Tab ile eklenir, Esc kapatır.

import { useEffect, useRef, useState } from "react";
import { call } from "../bridge/client";

type Suggestion = { name: string | null; address: string };

/** Noktalı virgül/virgülden sonraki, henüz yazılmakta olan parça. */
function currentToken(value: string): { head: string; token: string } {
  const cut = Math.max(value.lastIndexOf(";"), value.lastIndexOf(","));
  return { head: value.slice(0, cut + 1), token: value.slice(cut + 1).trim() };
}

export function RecipientInput({ value, onChange, accountId, inputRef, placeholder }: {
  value: string; onChange: (v: string) => void; accountId: string;
  inputRef?: React.Ref<HTMLInputElement>; placeholder?: string;
}) {
  const [items, setItems] = useState<Suggestion[]>([]);
  const [active, setActive] = useState(0);
  const [open, setOpen] = useState(false);
  const query = useRef("");

  const { token } = currentToken(value);
  useEffect(() => {
    if (!open || token.length < 1 || token.includes("<")) { setItems([]); return; }
    query.current = token;
    const timer = setTimeout(() => {
      void call({ cmd: "suggest_recipients", args: { account_id: accountId || null, query: token, limit: 8 } })
        .then((found) => { if (query.current === token) { setItems(found); setActive(0); } })
        .catch(() => setItems([]));
    }, 120);
    return () => clearTimeout(timer);
  }, [token, accountId, open]);

  const pick = (s: Suggestion) => {
    const { head } = currentToken(value);
    const name = s.name?.replace(/[;,<>"]/g, " ").trim();
    const entry = name ? `${name} <${s.address}>` : s.address;
    onChange(`${head ? `${head.trimEnd()} ` : ""}${entry}; `);
    setItems([]);
  };

  const show = open && items.length > 0;
  return (
    <span className="recipient-box">
      <input
        ref={inputRef}
        value={value}
        placeholder={placeholder}
        autoComplete="off"
        onChange={(e) => { onChange(e.target.value); setOpen(true); }}
        onFocus={() => setOpen(true)}
        onBlur={() => setTimeout(() => setOpen(false), 120)}
        onKeyDown={(e) => {
          if (!show) return;
          if (e.key === "ArrowDown") { e.preventDefault(); setActive((a) => (a + 1) % items.length); }
          else if (e.key === "ArrowUp") { e.preventDefault(); setActive((a) => (a - 1 + items.length) % items.length); }
          else if ((e.key === "Enter" || e.key === "Tab") && items[active]) { e.preventDefault(); pick(items[active]); }
          else if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); setItems([]); }
        }}
        role="combobox"
        aria-expanded={show}
        aria-autocomplete="list"
      />
      {show && (
        <ul className="recipient-suggest" role="listbox">
          {items.map((s, i) => (
            <li key={s.address} role="option" aria-selected={i === active} className={i === active ? "active" : ""}
              onMouseDown={(e) => { e.preventDefault(); pick(s); }} onMouseEnter={() => setActive(i)}>
              {s.name ? <><b>{s.name}</b> <span>{s.address}</span></> : <b>{s.address}</b>}
            </li>
          ))}
        </ul>
      )}
    </span>
  );
}
