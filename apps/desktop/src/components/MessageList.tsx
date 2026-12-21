// Sanal kaydırmalı e-posta listesi: yalnız görünen satırlar (+ tampon) DOM'da.
// Sayfalar imleçle (`next`) yüklenir; sona yaklaşınca sonraki sayfa istenir.

import { useCallback, useEffect, useRef, useState } from "react";
import { call, onEvent } from "../bridge/client";
import type { MessageSummary } from "../bridge/contract";
import { affects } from "../bridge/useQuery";
import { DRAG_TYPE } from "./FolderPane";

import { LOCALE, tx } from "../i18n";
const ROW = 68;
const OVERSCAN = 8;
const PAGE = 200;

const time = (ms: number) => {
  const d = new Date(ms);
  const today = new Date();
  return d.toDateString() === today.toDateString()
    ? d.toLocaleTimeString(LOCALE, { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString(LOCALE, { day: "2-digit", month: "short" });
};

interface Props {
  folderId: string;
  total: number;
  selected: string | null;
  onSelect: (m: MessageSummary) => void;
  listRef: React.RefObject<HTMLDivElement | null>;
  onItems: (items: MessageSummary[]) => void;
  onContext?: (m: MessageSummary, x: number, y: number) => void;
  /** Çift tıklama: iletiyi ayrı pencerede aç. */
  /** Çift tıklama: iletiyi ayrı pencerede aç. */
  onOpen?: (m: MessageSummary) => void;
}

export function MessageList({ folderId, total, selected, onSelect, listRef, onItems, onContext, onOpen }: Props) {
  const [items, setItems] = useState<MessageSummary[]>([]);
  const [next, setNext] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(600);
  const generation = useRef(0);

  const itemsRef = useRef<MessageSummary[]>([]);
  itemsRef.current = items;

  // Sonraki sayfa (kaydırınca). Kullanıcı yüklenmemiş bölgeye atladıysa büyük sayfa.
  const loadMore = useCallback(
    async (cursor: string, big: boolean) => {
      const gen = generation.current;
      setLoading(true);
      try {
        const page = await call({ cmd: "list_messages", args: { folder_id: folderId, cursor, limit: big ? 500 : PAGE } });
        if (gen !== generation.current) return;
        setItems((prev) => [...prev, ...page.items]);
        setNext(page.next);
      } finally {
        if (gen === generation.current) setLoading(false);
      }
    },
    [folderId],
  );

  // Baştan, en az `keep` ileti olacak kadar yeniden yükler. Görünen ilk ileti
  // yerinde tutulur: üste yeni posta gelse de, alta eski posta eklense de liste kaymaz.
  const refresh = useCallback(
    async (keep: number) => {
      const gen = ++generation.current;
      setLoading(true);
      try {
        const want = Math.max(PAGE, keep);
        let all: MessageSummary[] = [];
        let cursor: string | null = null;
        do {
          const page: { items: MessageSummary[]; next: string | null } = await call({
            cmd: "list_messages", args: { folder_id: folderId, cursor, limit: Math.min(500, Math.max(1, want - all.length)) },
          });
          if (gen !== generation.current) return;
          all = all.concat(page.items);
          cursor = page.next;
        } while (cursor && all.length < want);
        const el = listRef.current;
        const top = el?.scrollTop ?? 0;
        const anchorIndex = Math.floor(top / ROW);
        const anchorId = top > 0 ? itemsRef.current[anchorIndex]?.id : undefined;
        setItems(all);
        setNext(cursor);
        if (el && anchorId) {
          const moved = all.findIndex((m) => m.id === anchorId);
          if (moved >= 0 && moved !== anchorIndex) el.scrollTop = top + (moved - anchorIndex) * ROW;
        }
      } finally {
        if (gen === generation.current) setLoading(false);
      }
    },
    [folderId, listRef],
  );

  useEffect(() => {
    setItems([]);
    setNext(null);
    listRef.current?.scrollTo({ top: 0 });
    void refresh(0);
  }, [folderId, refresh, listRef]);

  useEffect(() => {
    onItems(items);
  }, [items, onItems]);

  // Bu klasörü etkileyen commit: yüklü kadarını yeniden çek. Eşitleme sırasında
  // saniyede birçok commit gelir; 400 ms içindekiler tek yenilemede birleşir.
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = onEvent((e) => {
      if (e.event === "resync" || (e.event === "changed" && affects(e.data, { query: "message_list", id: folderId }))) {
        if (timer) return;
        timer = setTimeout(() => { timer = undefined; void refresh(itemsRef.current.length); }, 400);
      }
    });
    return () => { if (timer) clearTimeout(timer); off(); };
  }, [folderId, refresh]);

  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const observer = new ResizeObserver(() => setHeight(el.clientHeight));
    observer.observe(el);
    return () => observer.disconnect();
  }, [listRef]);

  const first = Math.max(0, Math.floor(scrollTop / ROW) - OVERSCAN);
  const last = Math.min(items.length, Math.ceil((scrollTop + height) / ROW) + OVERSCAN);

  useEffect(() => {
    if (!loading && next && last > items.length - 40) void loadMore(next, first > items.length);
  }, [first, last, items.length, loading, next, loadMore]);

  const rows = items.slice(first, last);
  // Yükseklik klasördeki toplam iletiye göre: kaydırma çubuğu sayfa yüklendikçe
  // küçülüp zıplamaz.
  const fullHeight = (next ? Math.max(total, items.length) : items.length) * ROW;

  return (
    <div className="message-list" ref={listRef} tabIndex={0} onScroll={(e) => setScrollTop(e.currentTarget.scrollTop)} role="listbox" aria-label="E-postalar">
      <div style={{ height: fullHeight, position: "relative" }}>
        {rows.map((m, i) => {
          const index = first + i;
          return (
            <div
              key={m.id}
              role="option"
              aria-selected={m.id === selected}
              className={`row${m.flags.read ? "" : " unread"}${m.id === selected ? " selected" : ""}`}
              style={{ top: index * ROW, height: ROW }}
              onClick={() => onSelect(m)}
              onDoubleClick={() => onOpen?.(m)}
              onContextMenu={(e) => { if (onContext) { e.preventDefault(); onContext(m, e.clientX, e.clientY); } }}
              draggable
              onDragStart={(e) => { e.dataTransfer.setData(DRAG_TYPE, JSON.stringify([m.id])); e.dataTransfer.effectAllowed = "move"; }}
            >
              <div className="row-top">
                <span className="from">{m.from?.name ?? m.from?.address ?? tx("(gönderen yok)")}</span>
                <span className="marks">
                  {m.has_attachments && <span className="mark" title={tx("Ek var")}>📎</span>}
                  {m.flags.flagged && <span className="mark flag" title={tx("Bayraklı")}>⚑</span>}
                  {m.importance === "high" && <span className="mark high" title={tx("Yüksek önem")}>!</span>}
                </span>
                <span className="time">{time(m.received_at)}</span>
              </div>
              <div className="subject">{m.subject}</div>
              <div className="snippet">{m.snippet}</div>
            </div>
          );
        })}
      </div>
      {loading && items.length === 0 && <div className="empty">{tx("Yükleniyor…")}</div>}
      {!loading && items.length === 0 && <div className="empty">{tx("Bu klasör boş.")}</div>}
    </div>
  );
}
