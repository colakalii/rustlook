// Reaktif sorgu: anahtarı geçersiz kılan olay gelince yeniden çalışır
// (Rust tarafındaki state::invalidations ile aynı eşleme).

import { useEffect, useRef, useState } from "react";
import { onEvent } from "./client";
import type { SystemEvent, UiEvent } from "./contract";

export type QueryKey =
  | { query: "folders"; id: string }
  | { query: "message_list"; id: string }
  | { query: "message"; id: string }
  | { query: "calendar" }
  | { query: "none" };

export function affects(event: SystemEvent, key: QueryKey): boolean {
  switch (event.type) {
    case "folder_changed": {
      const e = event as Extract<SystemEvent, { type: "folder_changed" }>;
      if (key.query === "message_list") return key.id === e.folder_id;
      if (key.query === "message") return e.updated.includes(key.id) || e.removed.includes(key.id);
      return key.query === "folders";
    }
    case "folder_tree_changed":
    case "messages_ingested":
    case "outbox_changed":
    case "command_updated":
      return key.query === "folders";
    case "calendar_changed":
      return key.query === "calendar";
    default:
      return false;
  }
}

export function useQuery<T>(key: QueryKey, run: () => Promise<T>, deps: unknown[]): { data: T | undefined; error: string | null; reload: () => void } {
  const [data, setData] = useState<T>();
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const keyRef = useRef(key);
  keyRef.current = key;

  useEffect(() => {
    let live = true;
    run().then(
      (value) => live && (setData(value), setError(null)),
      (e: unknown) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, tick]);

  useEffect(
    () =>
      onEvent((event: UiEvent) => {
        if (event.event === "resync" || (event.event === "changed" && affects(event.data, keyRef.current))) {
          setTick((t) => t + 1);
        }
      }),
    [],
  );

  return { data, error, reload: () => setTick((t) => t + 1) };
}
