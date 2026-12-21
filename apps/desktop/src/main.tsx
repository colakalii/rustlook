import { Component, StrictMode, type ErrorInfo, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { MessageWindow } from "./components/MessageWindow";
import { DataMoveGate } from "./components/DataMoveGate";
import "./styles.css";
import { syncLanguage, tx } from "./i18n";

// Beklenmedik bir arayüz hatası boş pencere bırakmasın: neden gösterilir,
// "Yeniden yükle" ile arayüz tazelenir (veriler çekirdekte durur).
class ErrorBoundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  state = { error: null as Error | null };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("Arayüz hatası", error, info.componentStack);
  }

  render() {
    if (!this.state.error) return this.props.children;
    return (
      <main className="welcome" style={{ height: "100%" }}>
        <div className="welcome-card">
          <h1>{tx("Arayüzde bir hata oluştu")}</h1>
          <p>{this.state.error.message}</p>
          <div className="welcome-actions">
            <button className="primary" onClick={() => location.reload()}>{tx("Yeniden yükle")}</button>
          </div>
        </div>
      </main>
    );
  }
}

// "#message=<kimlik>": ayrı ileti penceresi.
const messageId = /^#message=([0-9a-f-]+)$/i.exec(location.hash)?.[1] ?? null;

const root = document.getElementById("root");
// The language chosen in the installer (or saved in Settings) may differ from the cached one.
if (root) void syncLanguage().then((reloading) => {
  if (reloading) return;
  createRoot(root).render(
    <StrictMode>
      <ErrorBoundary>
        {messageId ? <MessageWindow initialId={messageId} /> : <DataMoveGate><App /></DataMoveGate>}
      </ErrorBoundary>
    </StrictMode>,
  );
});
