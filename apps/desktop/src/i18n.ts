// Interface language. Turkish is the source language: every UI string is
// written in Turkish and wrapped in tx(); the other languages map the Turkish
// text to a translation (see locales.ts). A missing translation falls back to
// the Turkish text, so nothing is ever blank.
//
// The language is read synchronously from localStorage so module-level labels
// are translated too; changing the language reloads the window.

import { DE, EN, ES } from "./locales";

export type Lang = "tr" | "en" | "de" | "es";

export const LANGUAGES: { code: Lang; label: string }[] = [
  { code: "en", label: "English" },
  { code: "tr", label: "Türkçe" },
  { code: "de", label: "Deutsch" },
  { code: "es", label: "Español" },
];

const STORAGE_KEY = "rustlook.language";

function normalize(code: string | null | undefined): Lang | null {
  const primary = (code ?? "").toLowerCase().split(/[-_]/)[0];
  return LANGUAGES.some((l) => l.code === primary) ? (primary as Lang) : null;
}

function detect(): Lang {
  // `?lang=de` (used by the browser demo and screenshots) wins over everything else.
  const fromUrl = normalize(new URLSearchParams(location.search).get("lang"));
  if (fromUrl) return fromUrl;
  try {
    const stored = normalize(localStorage.getItem(STORAGE_KEY));
    if (stored) return stored;
  } catch { /* storage unavailable */ }
  for (const candidate of navigator.languages ?? [navigator.language]) {
    const lang = normalize(candidate);
    if (lang) return lang;
  }
  return "en";
}

export const LANG: Lang = detect();

/** BCP 47 locale for dates and numbers. */
export const LOCALE = { tr: "tr-TR", en: "en-US", de: "de-DE", es: "es-ES" }[LANG];

const TABLES: Record<Lang, Record<string, string> | null> = { tr: null, en: EN, de: DE, es: ES };
const table = TABLES[LANG];

/** Translates a Turkish source string; `{0}`, `{1}`… are replaced by args. */
export function tx(source: string, ...args: unknown[]): string {
  const text = table?.[source] ?? source;
  return args.length === 0 ? text : text.replace(/\{(\d+)\}/g, (_, i: string) => String(args[Number(i)] ?? ""));
}

/** Default folder and calendar names created by Rustlook (in Turkish) shown in the interface language. */
const DEFAULT_NAMES = new Set([
  "Gelen Kutusu", "Giden Kutusu", "Gönderilmiş Öğeler", "Taslaklar", "Silinmiş Öğeler", "Önemsiz E-posta", "Arşiv", "Takvim",
]);
export function displayName(name: string): string {
  return DEFAULT_NAMES.has(name) ? tx(name) : name;
}

async function shellInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T | null> {
  if (__DEMO__) return null;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    return await invoke<T>(cmd, args);
  } catch {
    return null;
  }
}

/** Saves the language (also for the tray menu) and reloads the window. */
export async function setLanguage(lang: Lang): Promise<void> {
  await shellInvoke("set_ui_language", { language: lang });
  localStorage.setItem(STORAGE_KEY, lang);
  location.reload();
}

/**
 * Applies the language chosen in the installer or saved by the shell.
 * Returns true when the window is reloading.
 */
export async function syncLanguage(): Promise<boolean> {
  const saved = normalize(await shellInvoke<string | null>("ui_language"));
  if (saved && saved !== LANG) {
    localStorage.setItem(STORAGE_KEY, saved);
    location.reload();
    return true;
  }
  if (!saved) {
    // First start without an installer choice: remember what the system language gave us.
    await shellInvoke("set_ui_language", { language: LANG });
  }
  return false;
}
