//! Rustlook masaüstü kabuğu.
//!
//! Tek sorumluluğu bileşimdir: platform kasasını ve anahtarları açar,
//! depolamayı ve arama motorunu kurar, [`AppRuntime`]'ı başlatır, tek bir
//! `bridge` komutunu `dispatch_json`'a bağlar ve UI olaylarını
//! `bridge-event` olarak pencereye iletir. Kapanışta `shutdown` çağrılır.
//! Ayrıca makineye özgü işleri yapar: bildirim alanı simgesi, yerel ağdan
//! güncelleme, veri dosyalarının konumu.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod data_location;
mod language;
mod legacy_dirs;
mod local_update;
mod shell_settings;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use rustlook_core::SystemEvent;
use rustlook_core::config::StorageConfig;
use rustlook_core::ports::{Clock, KeyProvider, SystemClock};
use rustlook_core::secret::SecretStore;
use search_engine::{IndexKey, SearchEngine, SearchEngineConfig};
use security_vault::keys::VaultKeyProvider;
use security_vault::secrets::KeyringSecretStore;
use storage_sync::Storage;
use shell_settings::{PstEntry, SettingsFile, ShellSettings, Signature, SignatureDefaults, WindowState};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter as _, Manager as _, RunEvent, WindowEvent};
use tauri_plugin_opener::OpenerExt as _;
use tokio::sync::broadcast;
use ui_bridge::bridge::contract::UiEvent;
use ui_bridge::runtime::{AppRuntime, RuntimeDeps, SECRET_SERVICE};

/// Açılışta çekirdek kurulamadıysa nedeni (UI'da gösterilir).
struct StartupFailure(String);

/// UI'dan gelen tek giriş noktası: JSON istek → JSON zarf.
#[tauri::command]
async fn bridge(app: tauri::AppHandle, request: String) -> Result<String, ()> {
    if let Some(runtime) = app.try_state::<Arc<AppRuntime>>() {
        return Ok(runtime.dispatch_json(&request).await);
    }
    let reason = app.try_state::<StartupFailure>().map_or_else(|| "çekirdek henüz hazır değil".to_owned(), |f| f.0.clone());
    Ok(serde_json::json!({ "ok": false, "error": { "code": "unavailable", "message": format!("Uygulama başlatılamadı: {reason}") } }).to_string())
}

/// Günlükleri `<veri dizini>/logs/rustlook.log` dosyasına yazar (pencereli
/// uygulamada konsol yoktur). `RUST_LOG` ile ayrıntı değiştirilebilir.
fn init_logging(data_dir: &std::path::Path) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let dir = data_dir.join("logs");
    let file = std::fs::create_dir_all(&dir).and_then(|()| {
        let path = dir.join("rustlook.log");
        // Basit döndürme: 10 MB'ı aşan günlük bir öncekinin yerine geçer.
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 10 * 1024 * 1024) {
            let _ = std::fs::rename(&path, dir.join("rustlook.old.log"));
        }
        std::fs::OpenOptions::new().create(true).append(true).open(path)
    });
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false);
    let _ = match file {
        Ok(file) => builder.with_writer(std::sync::Mutex::new(file)).try_init(),
        Err(_) => builder.try_init(),
    };
}

/// Güncelleme bilgisi (UI'da gösterilir).
#[derive(serde::Serialize)]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
}

fn updater(app: &tauri::AppHandle, endpoint: &str) -> Result<tauri_plugin_updater::Updater, String> {
    use tauri_plugin_updater::UpdaterExt as _;
    let url = tauri::Url::parse(endpoint.trim()).map_err(|e| format!("güncelleme adresi geçersiz: {e}"))?;
    if url.scheme() != "https" {
        return Err("güncelleme adresi https olmalı".into());
    }
    app.updater_builder()
        .endpoints(vec![url])
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())
}

/// Verilen adreste yeni sürüm var mı? (İmza, kurulum sırasında gömülü açık
/// anahtarla doğrulanır.)
#[tauri::command]
async fn check_update(app: tauri::AppHandle, endpoint: String) -> Result<Option<UpdateInfo>, String> {
    let update = updater(&app, &endpoint)?.check().await.map_err(|e| e.to_string())?;
    Ok(update.map(|u| UpdateInfo {
        version: u.version.clone(),
        notes: u.body.clone(),
    }))
}

/// Yeni sürümü indirir, imzasını doğrular, kurar ve uygulamayı yeniden başlatır.
#[tauri::command]
async fn install_update(app: tauri::AppHandle, endpoint: String) -> Result<(), String> {
    let Some(update) = updater(&app, &endpoint)?.check().await.map_err(|e| e.to_string())? else {
        return Err("yeni sürüm yok".into());
    };
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
    if let Some(runtime) = app.try_state::<Arc<AppRuntime>>()
        && let Err(e) = runtime.shutdown().await
    {
        tracing::error!(error = %e, "güncelleme öncesi kapanış hatası");
    }
    app.restart();
}

/// Uygulama sürümü.
#[tauri::command]
fn app_version(app: tauri::AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Kabuk ayarları.
#[tauri::command]
fn shell_settings(settings: tauri::State<'_, SettingsFile>) -> ShellSettings {
    settings.get()
}

/// Interface language resolved from Settings or the installer choice (`null` = follow the system).
#[tauri::command]
fn ui_language(settings: tauri::State<'_, SettingsFile>) -> Option<String> {
    language::resolve(&settings)
}

/// Saves the interface language and relabels the tray menu.
#[tauri::command]
fn set_ui_language(app: tauri::AppHandle, settings: tauri::State<'_, SettingsFile>, language: String) -> Result<ShellSettings, String> {
    let code = language::normalize(&language).ok_or("unsupported language")?;
    let saved = settings.update(|s| s.language = Some(code.to_owned()))?;
    if let Some(tray) = app.tray_by_id("main") {
        if let Ok(menu) = tray_menu(&app, Some(code)) {
            let _ = tray.set_menu(Some(menu));
        }
    }
    Ok(saved)
}

/// Kapat düğmesi davranışı ve açılışta güncelleme denetimi.
#[tauri::command]
fn set_window_behaviour(settings: tauri::State<'_, SettingsFile>, close_to_tray: bool, check_on_start: bool) -> Result<ShellSettings, String> {
    settings.update(|s| {
        s.close_to_tray = close_to_tray;
        s.check_on_start = check_on_start;
    })
}

/// Otomatik Gönder/Al aralığı (dakika; 0 = yalnız elle). Çalışan hesaplara
/// hemen uygulanır.
#[tauri::command]
fn set_sync_interval(app: tauri::AppHandle, settings: tauri::State<'_, SettingsFile>, minutes: u32) -> Result<ShellSettings, String> {
    if minutes > 24 * 60 {
        return Err("aralık en çok 1440 dakika olabilir".into());
    }
    let saved = settings.update(|s| s.sync_minutes = minutes)?;
    if let Some(runtime) = app.try_state::<Arc<AppRuntime>>() {
        runtime.accounts().set_sync_interval(Some(minutes));
    }
    Ok(saved)
}

/// İmzaları ve hesap başına varsayılanları kaydeder.
#[tauri::command]
fn save_signatures(
    settings: tauri::State<'_, SettingsFile>,
    signatures: Vec<Signature>,
    defaults: std::collections::BTreeMap<String, SignatureDefaults>,
) -> Result<ShellSettings, String> {
    if signatures.iter().any(|s| s.name.trim().is_empty()) {
        return Err("her imzanın bir adı olmalı".into());
    }
    let total: usize = signatures.iter().map(|s| s.html.len()).sum();
    if total > 8 * 1024 * 1024 {
        return Err("imzalar toplam 8 MB'ı aşamaz (görselleri küçültün)".into());
    }
    let known = |id: &Option<String>| id.as_ref().is_none_or(|id| signatures.iter().any(|s| &s.id == id));
    let defaults = defaults.into_iter().filter(|(_, d)| known(&d.new_message) && known(&d.reply)).collect();
    settings.update(|s| {
        s.signatures = signatures;
        s.signature_defaults = defaults;
    })
}

/// Güncelleme klasörünü kaydeder. Parola verilirse Windows kimlik kasasına
/// (`cmdkey`) yazılır; uygulama parolayı saklamaz.
#[tauri::command]
async fn save_update_share(
    settings: tauri::State<'_, SettingsFile>,
    path: String,
    user: Option<String>,
    password: Option<String>,
) -> Result<ShellSettings, String> {
    let path = path.trim();
    if path.is_empty() {
        return settings.update(|s| {
            s.update_share = None;
            s.update_user = None;
        });
    }
    let unc = local_update::normalize_share(path)?;
    let user = user.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty());
    if let (Some(user), Some(password)) = (&user, password.filter(|p| !p.is_empty())) {
        let (host, _) = local_update::share_root(&unc).ok_or("sunucu adı okunamadı")?;
        let user = user.clone();
        tauri::async_runtime::spawn_blocking(move || local_update::remember_credentials(&host, &user, &password))
            .await
            .map_err(|e| e.to_string())??;
    }
    settings.update(|s| {
        s.update_share = Some(unc);
        s.update_user = user;
    })
}

/// Ağ klasöründe bulunan sürüm.
#[derive(serde::Serialize)]
struct ShareUpdate {
    version: String,
    file: String,
    newer: bool,
}

fn current_version(app: &tauri::AppHandle) -> local_update::Version {
    let v = &app.package_info().version;
    (v.major, v.minor, v.patch)
}

fn updater_pubkey(app: &tauri::AppHandle) -> Result<String, String> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(|k| k.as_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "güncelleme açık anahtarı yok".to_owned())
}

async fn find_share_update(app: &tauri::AppHandle) -> Result<Option<local_update::Candidate>, String> {
    let settings = app.state::<SettingsFile>().get();
    let unc = settings.update_share.ok_or("Önce Ayarlar → Güncelleme'de ağ klasörünü girin")?;
    tauri::async_runtime::spawn_blocking(move || {
        let dir = PathBuf::from(&unc);
        if std::fs::read_dir(&dir).is_err()
            && let Some((_, root)) = local_update::share_root(&unc)
        {
            local_update::connect(&root);
        }
        local_update::latest_in(&dir)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Ağ klasöründeki en yeni kurulumu bulur.
#[tauri::command]
async fn check_share_update(app: tauri::AppHandle) -> Result<Option<ShareUpdate>, String> {
    let current = current_version(&app);
    Ok(find_share_update(&app).await?.map(|c| ShareUpdate {
        version: format!("{}.{}.{}", c.version.0, c.version.1, c.version.2),
        file: c.installer.display().to_string(),
        newer: c.version > current,
    }))
}

/// Ağ klasöründeki yeni sürümü doğrular, kurar ve uygulamayı kapatır
/// (kurulum bitince Rustlook yeniden açılır).
#[tauri::command]
async fn install_share_update(app: tauri::AppHandle) -> Result<(), String> {
    let candidate = find_share_update(&app).await?.ok_or("klasörde Rustlook kurulumu yok")?;
    if candidate.version <= current_version(&app) {
        return Err("klasördeki sürüm yüklü olandan yeni değil".into());
    }
    let pubkey = updater_pubkey(&app)?;
    let staged = tauri::async_runtime::spawn_blocking(move || local_update::stage_verified(&candidate, &pubkey))
        .await
        .map_err(|e| e.to_string())??;
    tracing::info!(installer = %staged.display(), "ağ klasöründen güncelleme kuruluyor");
    std::process::Command::new(&staged)
        .args(["/P", "/UPDATE", "/R"])
        .spawn()
        .map_err(|e| format!("kurulum başlatılamadı: {e}"))?;
    if let Some(runtime) = app.try_state::<Arc<AppRuntime>>()
        && let Err(e) = runtime.shutdown().await
    {
        tracing::error!(error = %e, "güncelleme öncesi kapanış hatası");
    }
    app.exit(0);
    Ok(())
}

/// Veri dosyaları (Outlook'taki "Veri Dosyaları" sekmesi gibi).
#[derive(serde::Serialize)]
struct DataFiles {
    /// Etkin kök (`data` ve `index` altında).
    root_dir: String,
    /// Varsayılan kök (uygulama veri klasörü).
    default_root: String,
    /// Kök varsayılan konumda mı?
    is_default: bool,
    data_dir: String,
    database: String,
    size_bytes: u64,
    logs_dir: String,
    pst_files: Vec<PstFileView>,
}

#[derive(serde::Serialize)]
struct PstFileView {
    path: String,
    imported_at: i64,
    summary: Option<String>,
    exists: bool,
    size_bytes: Option<u64>,
}

/// Veri dosyaları kökü (açılışta belirlenir; değişiklik yeniden başlatınca geçerli olur).
struct DataRoot {
    /// Uygulama veri klasörü (günlükler hep burada).
    default: PathBuf,
    /// Etkin kök (taşıma bitince değişir).
    active: Mutex<PathBuf>,
}

impl DataRoot {
    fn active(&self) -> PathBuf {
        self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

/// Veri deposunun ve içe aktarılmış PST dosyalarının konumu.
#[tauri::command]
async fn data_files(app: tauri::AppHandle) -> Result<DataFiles, String> {
    let (default, root) = {
        let roots = app.state::<DataRoot>();
        (roots.default.clone(), roots.active())
    };
    let pst = app.state::<SettingsFile>().get().pst_files;
    tauri::async_runtime::spawn_blocking(move || {
        let store = root.join("data");
        DataFiles {
            root_dir: root.display().to_string(),
            default_root: default.display().to_string(),
            is_default: root == default,
            database: store.join(storage_sync::DATABASE_FILE).display().to_string(),
            size_bytes: data_location::dir_size(&store) + data_location::dir_size(&root.join("index")),
            data_dir: store.display().to_string(),
            logs_dir: default.join("logs").display().to_string(),
            pst_files: pst
                .into_iter()
                .map(|p| {
                    let meta = std::fs::metadata(&p.path).ok();
                    PstFileView {
                        exists: meta.is_some(),
                        size_bytes: meta.map(|m| m.len()),
                        path: p.path,
                        imported_at: p.imported_at,
                        summary: p.summary,
                    }
                })
                .collect(),
        }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Açılıştaki veri taşımasının durumu (UI taşıma ekranını buna göre gösterir).
#[derive(Debug, Clone, Default, serde::Serialize)]
struct MoveView {
    /// "idle" | "moving" | "done" | "failed" | "missing"
    state: &'static str,
    from: Option<String>,
    to: Option<String>,
    copied_bytes: u64,
    total_bytes: u64,
    error: Option<String>,
}

struct MoveStatus(Mutex<MoveView>);

impl MoveStatus {
    fn set(&self, change: impl FnOnce(&mut MoveView)) -> MoveView {
        let mut view = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut view);
        view.clone()
    }
}

#[tauri::command]
fn data_move_status(status: tauri::State<'_, MoveStatus>) -> MoveView {
    status.set(|_| {})
}

/// Taşıma sonucu görüldü: normal arayüze geç.
#[tauri::command]
fn ack_data_move(status: tauri::State<'_, MoveStatus>) {
    status.set(|v| {
        if matches!(v.state, "done" | "failed") {
            *v = MoveView { state: "idle", ..MoveView::default() };
        }
    });
}

/// Seçilen klasörü denetler (taşımadan önce UI onay sorusu için).
#[tauri::command]
async fn check_data_location(app: tauri::AppHandle, path: String) -> Result<data_location::TargetCheck, String> {
    let (current, default) = (app.state::<DataRoot>().active(), app.state::<DataRoot>().default.clone());
    tauri::async_runtime::spawn_blocking(move || data_location::check_target(&current, &default, Path::new(path.trim()), storage_sync::DATABASE_FILE))
        .await
        .map_err(|e| e.to_string())?
}

/// Verileri yeni köke taşımak (veya oradaki verileri kullanmak) için uygulamayı
/// yeniden başlatır. Taşıma, açılışta veritabanı açılmadan önce yapılır.
#[tauri::command]
async fn move_data(app: tauri::AppHandle, path: String, use_existing: bool) -> Result<(), String> {
    let (current, default) = (app.state::<DataRoot>().active(), app.state::<DataRoot>().default.clone());
    let check = {
        let current = current.clone();
        tauri::async_runtime::spawn_blocking(move || data_location::check_target(&current, &default, Path::new(path.trim()), storage_sync::DATABASE_FILE))
            .await
            .map_err(|e| e.to_string())??
    };
    if check.has_existing != use_existing {
        return Err("klasörün durumu değişti; yeniden seçin".into());
    }
    let pending = data_location::PendingMove { from: current.display().to_string(), to: check.root, use_existing };
    tracing::info!(?pending, "veri taşıması yeniden başlatınca yapılacak");
    app.state::<SettingsFile>().update(|s| s.pending_data_move = Some(pending))?;
    restart(&app).await;
    Ok(())
}

/// Varsayılan konumu kullan (seçili disk bulunamadığında). Veri taşımaz.
#[tauri::command]
async fn reset_data_root(app: tauri::AppHandle) -> Result<(), String> {
    app.state::<SettingsFile>().update(|s| {
        s.data_root = None;
        s.pending_data_move = None;
    })?;
    restart(&app).await;
    Ok(())
}

/// Uygulamayı yeniden başlatır.
#[tauri::command]
async fn restart_app(app: tauri::AppHandle) {
    restart(&app).await;
}

async fn restart(app: &tauri::AppHandle) {
    if let Some(runtime) = app.try_state::<Arc<AppRuntime>>()
        && let Err(e) = runtime.shutdown().await
    {
        tracing::error!(error = %e, "yeniden başlatma öncesi kapanış hatası");
    }
    app.request_restart();
}

/// İçe aktarılan PST'yi listeye ekler veya özetini günceller.
#[tauri::command]
fn record_pst(settings: tauri::State<'_, SettingsFile>, path: String, summary: Option<String>) -> Result<(), String> {
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(i64::MAX);
    settings.update(|s| {
        if let Some(entry) = s.pst_files.iter_mut().find(|p| p.path.eq_ignore_ascii_case(&path)) {
            if summary.is_some() {
                entry.summary = summary;
            }
        } else {
            s.pst_files.push(PstEntry { path, imported_at: now, summary });
        }
    })?;
    Ok(())
}

/// PST'yi listeden çıkarır (dosyaya ve aktarılmış öğelere dokunmaz).
#[tauri::command]
fn forget_pst(settings: tauri::State<'_, SettingsFile>, path: String) -> Result<(), String> {
    settings.update(|s| s.pst_files.retain(|p| !p.path.eq_ignore_ascii_case(&path)))?;
    Ok(())
}

/// Dosyayı Gezgin'de seçili gösterir (klasör ise klasörü açar).
#[tauri::command]
fn reveal_path(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let target = PathBuf::from(&path);
    if target.is_dir() {
        app.opener().open_path(path, None::<&str>).map_err(|e| e.to_string())
    } else if target.exists() {
        app.opener().reveal_item_in_dir(target).map_err(|e| e.to_string())
    } else {
        Err(format!("bulunamadı: {path}"))
    }
}

/// İletiyi ayrı pencerede açar (Outlook'ta çift tıklama). Açıksa öne getirir.
#[tauri::command]
async fn open_message_window(app: tauri::AppHandle, message_id: String, title: String) -> Result<(), String> {
    if message_id.is_empty() || !message_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err("geçersiz ileti kimliği".into());
    }
    let label = format!("msg-{message_id}");
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.unminimize();
        let _ = window.set_focus();
        return Ok(());
    }
    let title: String = title.chars().filter(|c| !c.is_control()).take(200).collect();
    let url = tauri::WebviewUrl::App(PathBuf::from(format!("index.html#message={message_id}")));
    tauri::WebviewWindowBuilder::new(&app, label, url)
        .title(if title.trim().is_empty() { "İleti - Rustlook".to_owned() } else { format!("{title} - Rustlook") })
        .inner_size(980.0, 760.0)
        .min_inner_size(560.0, 400.0)
        .decorations(false)
        .center()
        .build()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// İmzaya yapıştırılan uzak görseli (ör. imza oluşturucunun logosu) indirip
/// `data:` adresi olarak döndürür: Outlook gibi görsel iletiye gömülür ve
/// alıcıda "görselleri indir" uyarısı olmadan görünür. En çok 3 MB, yalnız görsel.
#[tauri::command]
async fn fetch_image(url: String) -> Result<String, String> {
    use base64::Engine as _;
    const MAX: usize = 3 * 1024 * 1024;
    let parsed = reqwest::Url::parse(&url).map_err(|e| e.to_string())?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err("yalnızca http(s) görselleri".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent(concat!("Rustlook/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client.get(parsed).send().await.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?;
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or_default().trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp") {
        return Err(format!("görsel değil ({mime})"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX {
            return Err("görsel çok büyük".into());
        }
    }
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes)))
}

/// Windows'ta çift tıklamayla çalışabilen, Outlook'un da engellediği türler.
const BLOCKED_EXTENSIONS: &[&str] = &[
    "exe", "com", "bat", "cmd", "scr", "pif", "cpl", "msi", "msp", "js", "jse", "vbs", "vbe", "wsf", "wsh", "ps1", "psm1",
    "hta", "jar", "lnk", "reg", "inf", "url", "application", "gadget", "msc", "scf", "chm", "dll", "sys",
];

/// Eki geçici klasöre yazıp varsayılan programla açar.
#[tauri::command]
async fn open_attachment(app: tauri::AppHandle, message_id: String, attachment_id: String, filename: String) -> Result<(), String> {
    let clean: String = Path::new(&filename)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    let clean = clean.trim().trim_end_matches('.').to_owned();
    let clean = if clean.is_empty() { "ek".to_owned() } else { clean };
    let extension = Path::new(&clean).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if BLOCKED_EXTENSIONS.contains(&extension.as_str()) {
        return Err(format!("Güvenlik için .{extension} dosyaları doğrudan açılmaz; \"Kaydet\" ile kaydedip denetleyerek açın."));
    }
    let runtime = app.try_state::<Arc<AppRuntime>>().ok_or("çekirdek açılmadı")?;
    let dir = app.path().app_cache_dir().map_err(|e| e.to_string())?.join("ekler").join(&attachment_id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(&clean);
    let request = serde_json::json!({"cmd": "save_attachment", "args": {"message_id": message_id, "attachment_id": attachment_id, "path": target}});
    let reply: serde_json::Value = serde_json::from_str(&runtime.dispatch_json(&request.to_string()).await).map_err(|e| e.to_string())?;
    if reply["ok"] != true {
        return Err(reply["error"]["message"].as_str().unwrap_or("ek kaydedilemedi").to_owned());
    }
    app.opener().open_path(target.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

/// Pencerenin boyutunu ve "ekranı kapla" durumunu kaydeder (açılışta geri gelir).
fn remember_window(window: &tauri::Window) {
    let maximized = window.is_maximized().unwrap_or(false);
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    let settings = window.app_handle().state::<SettingsFile>();
    let previous = settings.get().window;
    let state = if maximized {
        // Ekranı kaplıyken normal boyut bilinmez: öncekini koru.
        WindowState { maximized: true, ..previous.unwrap_or(WindowState { maximized: true, width: 1280.0, height: 800.0 }) }
    } else {
        let Ok(size) = window.inner_size() else { return };
        let scale = window.scale_factor().unwrap_or(1.0);
        let logical = size.to_logical::<f64>(scale);
        WindowState { maximized: false, width: logical.width, height: logical.height }
    };
    if previous != Some(state)
        && let Err(error) = settings.update(|s| s.window = Some(state))
    {
        tracing::warn!(%error, "pencere durumu kaydedilemedi");
    }
}

/// Açılış: son durum (ekranı kaplıyorsa yine kaplar, değilse son boyutla ekranın ortasında).
fn restore_window(app: &tauri::App) {
    let Some(window) = app.get_webview_window("main") else { return };
    match app.state::<SettingsFile>().get().window {
        Some(state) if state.maximized => {
            let _ = window.maximize();
        }
        Some(state) => {
            let _ = window.set_size(tauri::LogicalSize::new(state.width.max(960.0), state.height.max(600.0)));
            let _ = window.center();
        }
        None => {
            let _ = window.center();
        }
    }
    let _ = window.show();
    let _ = window.set_focus();
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Saatin yanındaki simge: tıklayınca pencere açılır; menüde Aç / Çıkış.
fn tray_menu<R: tauri::Runtime, M: tauri::Manager<R>>(app: &M, code: Option<&str>) -> tauri::Result<Menu<R>> {
    let (open_label, quit_label) = language::tray_labels(code);
    let open = MenuItem::with_id(app, "open", open_label, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", quit_label, true, None::<&str>)?;
    Menu::with_items(app, &[&open, &quit])
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let code = app.try_state::<SettingsFile>().and_then(|s| language::resolve(&s));
    let menu = tray_menu(app, code.as_deref())?;
    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("Rustlook")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "quit" => {
                if let Some(window) = app.get_webview_window("main") {
                    remember_window(&window.as_ref().window());
                }
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// Çekirdeği kurar ve pencereye bağlar. Kök eksikse (ör. disk takılı değil)
/// boş bir depo oluşturmak yerine durur ve UI'ya söyler.
fn start_core(app: &tauri::AppHandle, root: PathBuf) {
    let default = app.state::<DataRoot>().default.clone();
    if root != default && !root.join("data").is_dir() {
        let reason = format!("veri klasörü bulunamadı: {}", root.join("data").display());
        tracing::error!(%reason, "çekirdek başlatılmadı");
        app.state::<MoveStatus>().set(|v| {
            *v = MoveView { state: "missing", to: Some(root.display().to_string()), error: Some(reason.clone()), ..MoveView::default() };
        });
        app.manage(StartupFailure(reason));
        return;
    }
    let runtime = match tauri::async_runtime::block_on(compose(root)) {
        Ok(runtime) => {
            let opener = app.clone();
            runtime.accounts().set_url_opener(Arc::new(move |url: &str| {
                opener
                    .opener()
                    .open_url(url, None::<&str>)
                    .map_err(|e| rustlook_core::DomainError::Validation(format!("tarayıcı açılamadı: {e}")))
            }));
            runtime.accounts().set_sync_interval(Some(app.state::<SettingsFile>().get().sync_minutes));
            Arc::new(runtime)
        }
        Err(error) => {
            // Pencere yine açılır; UI nedeni gösterir (sessizce kapanmak yerine).
            tracing::error!(error = %format!("{error:#}"), "çekirdek başlatılamadı");
            app.manage(StartupFailure(format!("{error:#}")));
            return;
        }
    };

    // Çekirdek olayları → pencere. Kanal kapanınca görev biter.
    let handle = app.clone();
    let mut events = runtime.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    // Anımsatıcı çaldı: Outlook gibi pencere öne gelir (tepsideyse açılır).
                    if matches!(event, UiEvent::Changed(rustlook_core::SystemEvent::ReminderFired { .. })) {
                        show_main(&handle);
                        if let Some(window) = handle.get_webview_window("main") {
                            let _ = window.request_user_attention(Some(tauri::UserAttentionType::Critical));
                        }
                    }
                    if let Err(e) = handle.emit("bridge-event", &event) {
                        tracing::warn!(error = %e, "UI olayı iletilemedi");
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(n, "UI olayları atlandı; tam yenileme isteniyor");
                    if let Err(e) = handle.emit("bridge-event", &UiEvent::Resync) {
                        tracing::warn!(error = %e, "UI olayı iletilemedi");
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    app.manage(runtime);
}

async fn compose(root: PathBuf) -> anyhow::Result<AppRuntime> {
    let secrets: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::platform().await.context("işletim sistemi kasası açılamadı")?);
    let keys = Arc::new(
        VaultKeyProvider::open(Arc::clone(&secrets), SECRET_SERVICE)
            .await
            .context("anahtarlar yüklenemedi")?,
    );
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let (events, _) = broadcast::channel::<SystemEvent>(4096);

    let (storage, recovery) = Storage::open(
        StorageConfig::new(root.join("data")),
        Arc::clone(&clock),
        keys.clone(),
        events.clone(),
    )
    .await
    .context("veri deposu açılamadı")?;
    tracing::info!(?recovery, "depo açıldı");
    let storage = Arc::new(storage);

    let index_key = IndexKey::from_database_key(&keys.database_key().await?)?;
    let search = Arc::new(SearchEngine::new(
        SearchEngineConfig {
            root: Some(root.join("index")),
            encryption_key: Some(Arc::new(index_key)),
            ..SearchEngineConfig::default()
        },
        storage.clone(),
    ));

    Ok(AppRuntime::start(RuntimeDeps {
        storage,
        events,
        clock,
        keys,
        secrets,
        search: Some(search),
    })
    .await?)
}

fn main() -> anyhow::Result<()> {
    // Before 0.5.0 the app folders were named after the old identifier; move them first.
    let migration = legacy_dirs::migrate();
    let app = tauri::Builder::default()
        // Aynı veritabanını iki süreç açmasın: ikinci açılış mevcut pencereyi öne getirir.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            bridge,
            check_update,
            install_update,
            app_version,
            shell_settings,
            ui_language,
            set_ui_language,
            set_window_behaviour,
            set_sync_interval,
            save_signatures,
            save_update_share,
            check_share_update,
            install_share_update,
            data_files,
            data_move_status,
            ack_data_move,
            check_data_location,
            move_data,
            reset_data_root,
            restart_app,
            record_pst,
            forget_pst,
            reveal_path,
            open_message_window,
            open_attachment,
            fetch_image
        ])
        .on_window_event(|window, event| {
            // Kapat düğmesi: ayar açıksa yalnızca gizle (simge saatin yanında kalır).
            if let WindowEvent::CloseRequested { .. } = event
                && window.label() == "main"
            {
                remember_window(window);
            }
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
                && window.app_handle().state::<SettingsFile>().get().close_to_tray
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(move |app| {
            let default_root = app.path().app_data_dir()?;
            init_logging(&default_root);
            for line in &migration {
                tracing::info!(%line, "app folder migration");
            }
            app.manage(SettingsFile::load(&app.path().app_config_dir()?));
            app.manage(MoveStatus(Mutex::new(MoveView { state: "idle", ..MoveView::default() })));
            restore_window(app);
            if let Err(error) = build_tray(app) {
                tracing::warn!(%error, "bildirim alanı simgesi oluşturulamadı");
            }
            tracing::info!(version = %app.package_info().version, "Rustlook başlıyor");
            let settings = app.state::<SettingsFile>().get();
            let Some(pending) = settings.pending_data_move.clone() else {
                let root = data_location::resolve(&default_root, settings.data_root.as_deref());
                tracing::info!(root = %root.display(), "veri klasörü");
                app.manage(DataRoot { default: default_root, active: Mutex::new(root.clone()) });
                start_core(app.handle(), root);
                return Ok(());
            };
            // Bekleyen taşıma: pencere açıkken arka planda yap, sonra çekirdeği kur.
            let current = data_location::resolve(&default_root, settings.data_root.as_deref());
            app.manage(DataRoot { default: default_root.clone(), active: Mutex::new(current.clone()) });
            app.state::<MoveStatus>().set(|v| {
                *v = MoveView { state: "moving", from: Some(pending.from.clone()), to: Some(pending.to.clone()), ..MoveView::default() };
            });
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                tracing::info!(?pending, "veri taşıması başlıyor");
                let mut last = std::time::Instant::now();
                let result = data_location::perform(&pending, |p| {
                    handle.state::<MoveStatus>().set(|v| {
                        v.copied_bytes = p.copied_bytes;
                        v.total_bytes = p.total_bytes;
                    });
                    if last.elapsed() > std::time::Duration::from_millis(250) || p.copied_bytes == p.total_bytes {
                        last = std::time::Instant::now();
                        let _ = handle.emit("data-move-progress", p);
                    }
                });
                let settings = handle.state::<SettingsFile>();
                let root = match result {
                    Ok(()) => {
                        tracing::info!(to = %pending.to, "veri taşıması bitti");
                        let to = PathBuf::from(&pending.to);
                        let saved = settings.update(|s| {
                            s.data_root = (to != default_root).then(|| pending.to.clone());
                            s.pending_data_move = None;
                        });
                        if let Err(error) = saved {
                            tracing::error!(%error, "yeni veri konumu kaydedilemedi");
                        }
                        handle.state::<MoveStatus>().set(|v| v.state = "done");
                        to
                    }
                    Err(error) => {
                        tracing::error!(%error, "veri taşıması başarısız; eski konum kullanılıyor");
                        let _ = settings.update(|s| s.pending_data_move = None);
                        handle.state::<MoveStatus>().set(|v| {
                            v.state = "failed";
                            v.error = Some(error);
                        });
                        current
                    }
                };
                *handle.state::<DataRoot>().active.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = root.clone();
                start_core(&handle, root);
                let _ = handle.emit("data-move-done", ());
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .context("Tauri uygulaması kurulamadı")?;

    app.run(|handle, event| {
        if let RunEvent::Exit = event
            && let Some(runtime) = handle.try_state::<Arc<AppRuntime>>()
            && let Err(e) = tauri::async_runtime::block_on(runtime.shutdown())
        {
            tracing::error!(error = %e, "kapanış hatası");
        }
    });
    Ok(())
}
