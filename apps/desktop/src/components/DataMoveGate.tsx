// Açılışta veri klasörü taşınıyorsa (veya seçili disk bulunamadıysa) normal
// arayüz yerine bu ekran görünür. Taşıma bitince arayüz yeniden yüklenir.

import { useEffect, useState, type ReactNode } from "react";
import { ackDataMove, dataMoveStatus, onDataMove, restartApp, resetDataRoot, type DataMoveStatus } from "../bridge/native";

import { tx } from "../i18n";
const gb = (bytes: number) =>
  bytes >= 1024 ** 3 ? `${(bytes / 1024 ** 3).toFixed(1).replace(".", ",")} GB` : `${Math.max(0, Math.round(bytes / 1024 ** 2))} MB`;

export function DataMoveGate({ children }: { children: ReactNode }) {
  const [status, setStatus] = useState<DataMoveStatus | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let stop: (() => void) | undefined;
    let cancelled = false;
    const refresh = () => void dataMoveStatus().then((s) => !cancelled && setStatus(s)).catch(() => !cancelled && setStatus(null));
    void onDataMove(
      (p) => setStatus((s) => (s ? { ...s, ...p } : s)),
      refresh,
    ).then((unlisten) => {
      if (cancelled) unlisten();
      else stop = unlisten;
    });
    refresh();
    // Olay kaçarsa diye ara ara durumu sor.
    const timer = window.setInterval(() => {
      setStatus((s) => {
        if (s?.state === "moving") refresh();
        return s;
      });
    }, 2000);
    return () => {
      cancelled = true;
      stop?.();
      window.clearInterval(timer);
    };
  }, []);

  if (status === null) return null;
  if (status.state === "idle") return <>{children}</>;

  const run = (action: () => Promise<void>) => {
    setBusy(true);
    void action().catch(() => setBusy(false));
  };
  const finish = () => run(async () => { await ackDataMove(); location.reload(); });

  let body: ReactNode;
  if (status.state === "moving") {
    const percent = status.total_bytes > 0 ? Math.min(100, Math.floor((status.copied_bytes / status.total_bytes) * 100)) : 0;
    body = (
      <>
        <h1>{tx("Veriler taşınıyor…")}</h1>
        <p>{tx("Postalarınız yeni klasöre aktarılıyor. Bitene kadar Rustlook'u ve bilgisayarı kapatmayın.")}</p>
        <p className="path">{status.to}</p>
        <progress max={100} value={percent} style={{ width: "100%", height: 14 }} />
        <p>{percent}% · {gb(status.copied_bytes)} / {gb(status.total_bytes)}</p>
      </>
    );
  } else if (status.state === "done") {
    body = (
      <>
        <h1>{tx("Taşıma tamamlandı")}</h1>
        <p>{tx("Rustlook artık verilerini bu klasörde tutuyor:")}</p>
        <p className="path">{status.to}</p>
        <div className="welcome-actions"><button className="primary" disabled={busy} onClick={finish}>{tx("Devam")}</button></div>
      </>
    );
  } else if (status.state === "failed") {
    body = (
      <>
        <h1>{tx("Veriler taşınamadı")}</h1>
        <p>{status.error}</p>
        <p>{tx("Hiçbir veri kaybolmadı: Rustlook eski konumdaki verilerle açılıyor.")}</p>
        <p className="path">{status.from}</p>
        <div className="welcome-actions"><button className="primary" disabled={busy} onClick={finish}>{tx("Devam")}</button></div>
      </>
    );
  } else {
    body = (
      <>
        <h1>{tx("Veri klasörü bulunamadı")}</h1>
        <p>{tx("Postaların tutulduğu klasöre ulaşılamıyor. Disk takılı değilse takıp yeniden deneyin.")}</p>
        <p className="path">{status.to}</p>
        <div className="welcome-actions">
          <button className="primary" disabled={busy} onClick={() => run(restartApp)}>{tx("Yeniden dene")}</button>
          <button disabled={busy} onClick={() => run(resetDataRoot)}>{tx("Varsayılan konumla aç")}</button>
        </div>
        <p style={{ marginTop: 16, fontSize: 12 }}>{tx("\"Varsayılan konumla aç\" veri taşımaz; diski sonra takıp Dosya → Veri dosyaları → Konumu değiştir ile o klasörü yeniden seçebilirsiniz.")}</p>
      </>
    );
  }
  return (
    <main className="welcome" style={{ height: "100%" }}>
      <div className="welcome-card" style={{ maxWidth: 560 }}>{body}</div>
    </main>
  );
}
