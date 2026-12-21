import { tx } from "../i18n";
// Masaüstüne özgü işlemler: dosya seçme/kaydetme pencereleri ve güncelleme.
// Demo derlemesinde tarayıcı karşılıkları veya sahte yanıtlar kullanılır.

export interface UpdateInfo { version: string; notes: string | null }

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const core = await import("@tauri-apps/api/core");
  return core.invoke<T>(cmd, args);
}

async function dialog() {
  return import("@tauri-apps/plugin-dialog");
}

/** Bir veya birden çok dosya seçtirir; iptalde boş liste. */

/** Bir veya birden çok dosya seçtirir; iptalde boş liste. */
export async function pickFiles(options: { multiple?: boolean; title?: string; filters?: { name: string; extensions: string[] }[] } = {}): Promise<string[]> {
  if (__DEMO__) {
    const name = prompt(options.title ?? "Dosya yolu (demo)", "C:\\Users\\user\\Belgeler\\rapor.pdf");
    return name ? [name] : [];
  }
  const picked = await (await dialog()).open({ multiple: options.multiple ?? false, directory: false, title: options.title, filters: options.filters });
  if (!picked) return [];
  return Array.isArray(picked) ? picked : [picked];
}

/** Klasör seçtirir. */

/** Klasör seçtirir. */
export async function pickFolder(title: string): Promise<string | null> {
  if (__DEMO__) return prompt(title, "D:\\Yedekler");
  const picked = await (await dialog()).open({ directory: true, multiple: false, title });
  return typeof picked === "string" ? picked : null;
}

/** Kaydetme yolu sorar. */

/** Kaydetme yolu sorar. */
export async function pickSavePath(defaultName: string): Promise<string | null> {
  if (__DEMO__) return prompt("Kaydedilecek yol (demo)", `C:\\Users\\user\\İndirilenler\\${defaultName}`);
  return (await dialog()).save({ defaultPath: defaultName, title: tx("Eki kaydet") });
}

/** Onay sorusu. */

/** Onay sorusu. */
export async function confirmAction(message: string, title = "Rustlook"): Promise<boolean> {
  if (__DEMO__) return confirm(message);
  return (await dialog()).ask(message, { title, kind: "warning", okLabel: tx("Evet"), cancelLabel: tx("Vazgeç") });
}

export async function appVersion(): Promise<string> {
  return __DEMO__ ? "0.4.1 (demo)" : invoke<string>("app_version");
}

export async function checkUpdate(endpoint: string): Promise<UpdateInfo | null> {
  if (__DEMO__) return null;
  return invoke<UpdateInfo | null>("check_update", { endpoint });
}

export async function installUpdate(endpoint: string): Promise<void> {
  if (__DEMO__) return;
  await invoke<void>("install_update", { endpoint });
}

// ---- Kabuk (makineye özgü) ayarları -------------------------------------

export interface PstFile { path: string; imported_at: number; summary: string | null; exists: boolean; size_bytes: number | null }
export interface DataFiles { root_dir: string; default_root: string; is_default: boolean; data_dir: string; database: string; size_bytes: number; logs_dir: string; pst_files: PstFile[] }
export interface Signature { id: string; name: string; html: string }
export interface SignatureDefaults { new_message: string | null; reply: string | null }
export interface ShellSettings {
  close_to_tray: boolean; check_on_start: boolean; update_share: string | null; update_user: string | null;
  sync_minutes: number; signatures: Signature[]; signature_defaults: Record<string, SignatureDefaults>;
}
export interface ShareUpdate { version: string; file: string; newer: boolean }

const demoShell: ShellSettings = {
  close_to_tray: true, check_on_start: true, update_share: null, update_user: null, sync_minutes: 5,
  signatures: [{
    id: "sig-1", name: "Kurumsal",
    html: '<div style="font-family:Segoe UI,Arial,sans-serif;font-size:13px;color:#333"><b style="color:#1f5fa8">Deniz Kaya</b><br>Satış Müdürü<br>Örnek A.Ş. · <a href="https://www.example.com">www.example.com</a><br>Tel: +90 212 000 00 00</div>',
  }, { id: "sig-2", name: "Kısa", html: "<div>Saygılarımla,<br>Deniz</div>" }],
  signature_defaults: {},
};
const demoPst: PstFile[] = [
  { path: "D:\\Arşiv\\outlook-2019.pst", imported_at: Date.now() - 86_400_000 * 3, summary: "12.408 e-posta, 311 takvim öğesi, 254 kişi aktarıldı.", exists: true, size_bytes: 2_147_000_000 },
];

export async function shellSettings(): Promise<ShellSettings> {
  return __DEMO__ ? structuredClone(demoShell) : invoke<ShellSettings>("shell_settings");
}

/** Otomatik Gönder/Al aralığı (dakika; 0 = yalnız elle). */

/** Otomatik Gönder/Al aralığı (dakika; 0 = yalnız elle). */
export async function setSyncInterval(minutes: number): Promise<ShellSettings> {
  if (__DEMO__) return Object.assign(demoShell, { sync_minutes: minutes });
  return invoke<ShellSettings>("set_sync_interval", { minutes });
}

/** İmzaları ve hesap başına varsayılanları kaydeder. */

/** İmzaları ve hesap başına varsayılanları kaydeder. */
export async function saveSignatures(signatures: Signature[], defaults: Record<string, SignatureDefaults>): Promise<ShellSettings> {
  if (__DEMO__) return Object.assign(demoShell, { signatures, signature_defaults: defaults });
  return invoke<ShellSettings>("save_signatures", { signatures, defaults });
}

export async function setWindowBehaviour(closeToTray: boolean, checkOnStart: boolean): Promise<ShellSettings> {
  if (__DEMO__) return Object.assign(demoShell, { close_to_tray: closeToTray, check_on_start: checkOnStart });
  return invoke<ShellSettings>("set_window_behaviour", { closeToTray, checkOnStart });
}

/** Güncelleme ağ klasörünü kaydeder; parola Windows kimlik kasasına yazılır. */

/** Güncelleme ağ klasörünü kaydeder; parola Windows kimlik kasasına yazılır. */
export async function saveUpdateShare(path: string, user: string, password: string): Promise<ShellSettings> {
  if (__DEMO__) {
    const unc = path.trim() ? "\\\\" + path.trim().replace(/^[\\/]+|^smb:\/\//, "").replace(/\//g, "\\") : null;
    return Object.assign(demoShell, { update_share: unc, update_user: user.trim() || null });
  }
  return invoke<ShellSettings>("save_update_share", { path, user: user || null, password: password || null });
}

export async function checkShareUpdate(): Promise<ShareUpdate | null> {
  if (__DEMO__) {
    if (!demoShell.update_share) throw new Error("Önce ağ klasörünü girin");
    return { version: "0.4.2", file: `${demoShell.update_share}\\Rustlook_0.4.2_x64-setup.exe`, newer: true };
  }
  return invoke<ShareUpdate | null>("check_share_update");
}

export async function installShareUpdate(): Promise<void> {
  if (__DEMO__) return;
  await invoke<void>("install_share_update");
}

export async function dataFiles(): Promise<DataFiles> {
  if (__DEMO__) {
    const root = "C:\\Users\\user\\AppData\\Roaming\\com.outlookrust.desktop";
    return { root_dir: root, default_root: root, is_default: true, data_dir: `${root}\\data`, database: `${root}\\data\\outlook.sqlite3`, size_bytes: 3_480_000_000, logs_dir: `${root}\\logs`, pst_files: demoPst };
  }
  return invoke<DataFiles>("data_files");
}

export async function recordPst(path: string, summary: string | null = null): Promise<void> {
  if (__DEMO__) {
    const found = demoPst.find((p) => p.path.toLowerCase() === path.toLowerCase());
    if (found) found.summary = summary ?? found.summary;
    else demoPst.push({ path, imported_at: Date.now(), summary, exists: true, size_bytes: 512_000_000 });
    return;
  }
  await invoke<void>("record_pst", { path, summary });
}

export async function forgetPst(path: string): Promise<void> {
  if (__DEMO__) {
    const i = demoPst.findIndex((p) => p.path === path);
    if (i >= 0) demoPst.splice(i, 1);
    return;
  }
  await invoke<void>("forget_pst", { path });
}

/** Dosyayı Gezgin'de seçili gösterir; klasörse açar. */

/** Dosyayı Gezgin'de seçili gösterir; klasörse açar. */
export async function revealPath(path: string): Promise<void> {
  if (__DEMO__) {
    alert(`Gezgin açılır: ${path}`);
    return;
  }
  await invoke<void>("reveal_path", { path });
}

// ---- Özel başlık çubuğu ---------------------------------------------------

async function currentWindow() {
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  return getCurrentWindow();
}

/** Simge durumuna küçült / ekranı kapla-geri al / kapat (kapat, ayara göre tepsiye küçültür). */

/** Simge durumuna küçült / ekranı kapla-geri al / kapat (kapat, ayara göre tepsiye küçültür). */
export async function windowAction(action: "minimize" | "maximize" | "close"): Promise<void> {
  if (__DEMO__) return;
  const w = await currentWindow();
  if (action === "minimize") await w.minimize();
  else if (action === "maximize") await w.toggleMaximize();
  else await w.close();
}

/** İletiyi ayrı pencerede açar (demo: yeni sekme). */

/** İletiyi ayrı pencerede açar (demo: yeni sekme). */
export async function openMessageWindow(messageId: string, title: string): Promise<void> {
  if (__DEMO__) {
    window.open(`${location.pathname}#message=${messageId}`, "_blank", "width=980,height=760");
    return;
  }
  await invoke<void>("open_message_window", { messageId, title });
}

/** Eki geçici klasöre yazıp varsayılan programla açar. */

/** Eki geçici klasöre yazıp varsayılan programla açar. */
export async function openAttachment(messageId: string, attachmentId: string, filename: string): Promise<void> {
  if (__DEMO__) return;
  await invoke<void>("open_attachment", { messageId, attachmentId, filename });
}

/** Uzak görseli indirip `data:` adresi olarak verir (imzaya gömmek için). */

/** Uzak görseli indirip `data:` adresi olarak verir (imzaya gömmek için). */
export async function fetchImage(url: string): Promise<string> {
  if (__DEMO__) throw new Error("demo");
  return invoke<string>("fetch_image", { url });
}

// ---- Veri klasörünün konumu ---------------------------------------------

export interface DataLocationCheck { root: string; has_existing: boolean; needed_bytes: number; available_bytes: number | null }
export interface DataMoveStatus {
  state: "idle" | "moving" | "done" | "failed" | "missing";
  from: string | null; to: string | null; copied_bytes: number; total_bytes: number; error: string | null;
}

/** Seçilen klasörü denetler (gerekirse altına "Rustlook" eklenir). */

/** Seçilen klasörü denetler (gerekirse altına "Rustlook" eklenir). */
export async function checkDataLocation(path: string): Promise<DataLocationCheck> {
  if (__DEMO__) return { root: `${path.replace(/[\\/]+$/, "")}\\Rustlook`, has_existing: false, needed_bytes: 3_480_000_000, available_bytes: 900_000_000_000 };
  return invoke<DataLocationCheck>("check_data_location", { path });
}

/** Verileri taşımak için uygulamayı yeniden başlatır (taşıma açılışta yapılır). */

/** Verileri taşımak için uygulamayı yeniden başlatır (taşıma açılışta yapılır). */
export async function moveData(path: string, useExisting: boolean): Promise<void> {
  if (__DEMO__) return;
  await invoke<void>("move_data", { path, useExisting });
}

export async function dataMoveStatus(): Promise<DataMoveStatus> {
  if (__DEMO__) return { state: "idle", from: null, to: null, copied_bytes: 0, total_bytes: 0, error: null };
  return invoke<DataMoveStatus>("data_move_status");
}

export async function ackDataMove(): Promise<void> {
  if (!__DEMO__) await invoke<void>("ack_data_move");
}

/** Seçili veri klasörü bulunamadığında varsayılan konuma dön (veri taşımaz). */

/** Seçili veri klasörü bulunamadığında varsayılan konuma dön (veri taşımaz). */
export async function resetDataRoot(): Promise<void> {
  if (!__DEMO__) await invoke<void>("use_default_data_root");
}

export async function restartApp(): Promise<void> {
  if (!__DEMO__) await invoke<void>("restart_app");
}

/** Taşıma ilerlemesini dinler. */

/** Taşıma ilerlemesini dinler. */
export async function onDataMove(progress: (p: { copied_bytes: number; total_bytes: number }) => void, done: () => void): Promise<() => void> {
  if (__DEMO__) return () => {};
  const { listen } = await import("@tauri-apps/api/event");
  const a = await listen<{ copied_bytes: number; total_bytes: number }>("data-move-progress", (e) => progress(e.payload));
  const b = await listen("data-move-done", () => done());
  return () => { a(); b(); };
}
