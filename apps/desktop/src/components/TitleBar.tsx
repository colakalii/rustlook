// Pencerenin üst çubuğu (özel başlık çubuğu): Rustlook logosu, hızlı erişim
// düğmeleri, ortada başlık, sağda pencere düğmeleri. Sürüklenebilir.

import type { ReactNode } from "react";
import logo from "../assets/logo.svg";
import { windowAction } from "../bridge/native";

import { tx } from "../i18n";
export function TitleBar({ title, quick }: { title: string; quick?: ReactNode }) {
  return (
    <header className="titlebar" data-tauri-drag-region onDoubleClick={(e) => { if (e.target === e.currentTarget) void windowAction("maximize"); }}>
      <img src={logo} alt="Rustlook" className="titlebar-logo" />
      {quick && <div className="quick-access" role="toolbar" aria-label={tx("Hızlı erişim")}>{quick}</div>}
      <span className="titlebar-title" data-tauri-drag-region>{title}</span>
      <div className="window-controls">
        <button onClick={() => void windowAction("minimize")} title={tx("Simge durumuna küçült")} aria-label={tx("Simge durumuna küçült")}>
          <svg viewBox="0 0 10 10" aria-hidden="true"><path d="M0 5h10" stroke="currentColor" /></svg>
        </button>
        <button onClick={() => void windowAction("maximize")} title={tx("Ekranı kapla / geri al")} aria-label={tx("Ekranı kapla")}>
          <svg viewBox="0 0 10 10" aria-hidden="true"><rect x="0.5" y="0.5" width="9" height="9" fill="none" stroke="currentColor" /></svg>
        </button>
        <button className="close" onClick={() => void windowAction("close")} title={tx("Kapat")} aria-label={tx("Kapat")}>
          <svg viewBox="0 0 10 10" aria-hidden="true"><path d="M0 0l10 10M10 0L0 10" stroke="currentColor" /></svg>
        </button>
      </div>
    </header>
  );
}
