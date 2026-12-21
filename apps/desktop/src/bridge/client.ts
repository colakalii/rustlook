// Köprü istemcisi: Tauri'de tek `bridge` komutu + `bridge-event` olayı;
// demo derlemesinde aynı sözleşmeyi uygulayan sahte arka uç.

import type { BridgeError, Command, Envelope, ReplyFor, UiEvent } from "./contract";
import { displayName } from "../i18n";


export class BridgeFailure extends Error {
  constructor(readonly error: BridgeError) {
    super(error.message);
  }
}

type Transport = {
  call(request: string): Promise<string>;
  listen(handler: (event: UiEvent) => void): () => void;
};

async function tauriTransport(): Promise<Transport> {
  const { invoke } = await import("@tauri-apps/api/core");
  const { listen } = await import("@tauri-apps/api/event");
  return {
    call: (request) => invoke<string>("bridge", { request }),
    listen(handler) {
      let stop: (() => void) | undefined;
      let cancelled = false;
      void listen<UiEvent>("bridge-event", (e) => handler(e.payload)).then((unlisten) => {
        if (cancelled) unlisten();
        else stop = unlisten;
      });
      return () => {
        cancelled = true;
        stop?.();
      };
    },
  };
}

let transport: Promise<Transport> | undefined;

function getTransport(): Promise<Transport> {
  transport ??= __DEMO__ ? import("./mock").then((m) => m.mockTransport()) : tauriTransport();
  return transport;
}

export async function call<C extends Command>(command: C): Promise<ReplyFor[C["cmd"]]> {
  const t = await getTransport();
  const envelope = JSON.parse(await t.call(JSON.stringify(command))) as Envelope;
  if (!envelope.ok) throw new BridgeFailure(envelope.error);
  const data = envelope.data.data ?? null;
  // Default folder/calendar names are created in Turkish; show them in the interface language.
  if ((command.cmd === "list_folders" || command.cmd === "list_calendars") && Array.isArray(data)) {
    return (data as { name: string }[]).map((f) => ({ ...f, name: displayName(f.name) })) as ReplyFor[C["cmd"]];
  }
  return data as ReplyFor[C["cmd"]];
}

export function onEvent(handler: (event: UiEvent) => void): () => void {
  let stop: (() => void) | undefined;
  let cancelled = false;
  void getTransport().then((t) => {
    if (!cancelled) stop = t.listen(handler);
  });
  return () => {
    cancelled = true;
    stop?.();
  };
}
