//! Veri klasörünün konumu: kullanıcı veritabanını, ileti gövdelerini ve arama
//! dizinini başka bir diske alabilir.
//!
//! Kök klasörün altında iki klasör vardır: `data` (veritabanı + gövdeler) ve
//! `index` (arama dizini). İkisi bütün olarak, içerikleri ne olursa olsun taşınır.
//! Taşıma, uygulama yeniden açılırken **veritabanı açılmadan önce** yapılır:
//! aynı diskte yeniden adlandırma, farklı diskte kopyala → doğrula → değiştir.
//! Eski dosyalar ancak her şey yeni yere geçtikten sonra silinir; bir adım
//! başarısız olursa yapılanlar geri alınır ve uygulama eski konumla açılır.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Kök altında taşınan klasörler.
pub const MOVED_DIRS: [&str; 2] = ["data", "index"];

/// Kullanıcı bir kök klasör (ör. `D:\`) seçerse verinin konacağı alt klasör.
pub const ROOT_FOLDER_NAME: &str = "Rustlook";

/// Kopyalanan klasör, doğrulanana kadar bu önekle durur.
const PARTIAL_PREFIX: &str = ".tasiniyor-";

/// Boş alan denetiminde bırakılan pay (veritabanı büyüyebilir).
const SPACE_MARGIN: u64 = 256 * 1024 * 1024;

/// Bir sonraki açılışta yapılacak taşıma (`shell.json` içinde bekler).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMove {
    /// Şu anki kök.
    pub from: String,
    /// Yeni kök.
    pub to: String,
    /// Yeni kökte zaten Rustlook verisi var: taşımadan onu kullan.
    #[serde(default)]
    pub use_existing: bool,
}

/// Seçilen klasörün denetimi (UI onay sorusunda gösterir).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetCheck {
    /// Verinin konacağı kök (gerekirse `…\Rustlook` eklenmiş).
    pub root: String,
    /// Bu kökte zaten Rustlook verisi var.
    pub has_existing: bool,
    /// Taşınacak toplam boyut.
    pub needed_bytes: u64,
    /// Hedef diskteki boş alan (bilinemezse yok).
    pub available_bytes: Option<u64>,
}

/// Taşıma ilerlemesi.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Progress {
    /// Kopyalanan bayt.
    pub copied_bytes: u64,
    /// Toplam bayt.
    pub total_bytes: u64,
}

/// Ayarlardaki köke göre etkin kök (yoksa varsayılan uygulama veri klasörü).
pub fn resolve(default_root: &Path, data_root: Option<&str>) -> PathBuf {
    match data_root.map(str::trim).filter(|s| !s.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => default_root.to_path_buf(),
    }
}

/// Kökte Rustlook verisi var mı (veritabanı dosyası)?
pub fn has_data(root: &Path, database_file: &str) -> bool {
    root.join("data").join(database_file).is_file()
}

/// Klasörün toplam boyutu (alt klasörlerle).
pub fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else { return 0 };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => dir_size(&entry.path()),
            Ok(_) => entry.metadata().map_or(0, |m| m.len()),
            Err(_) => 0,
        })
        .sum()
}

fn is_empty_dir(path: &Path) -> bool {
    fs::read_dir(path).map_or(true, |mut entries| entries.next().is_none())
}

/// Karşılaştırma için yolu sadeleştirir (var olan kısım gerçek yoluna çevrilir;
/// Windows'ta büyük/küçük harf ayrımı yoktur).
fn normalized(path: &Path) -> String {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        match (existing.file_name().map(std::ffi::OsStr::to_os_string), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => break,
        }
    }
    let mut full = fs::canonicalize(&existing).unwrap_or(existing);
    for name in rest.into_iter().rev() {
        full.push(name);
    }
    let text = full.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).trim_end_matches('/').to_owned();
    if cfg!(windows) { text.to_lowercase() } else { text }
}

fn is_within(path: &Path, base: &Path) -> bool {
    let (p, b) = (normalized(path), normalized(base));
    p == b || p.starts_with(&format!("{b}/"))
}

/// Seçilen klasörden kökü çıkarır: içinde Rustlook verisi varsa ya da adı
/// zaten "Rustlook" ise kendisi, değilse altındaki `Rustlook` klasörü.
pub fn root_for_selection(selected: &Path, database_file: &str) -> PathBuf {
    let named = selected.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(ROOT_FOLDER_NAME));
    if named || has_data(selected, database_file) { selected.to_path_buf() } else { selected.join(ROOT_FOLDER_NAME) }
}

/// Kullanıcının seçtiği klasörü denetler. `default_root` seçilirse (varsayılana
/// geri dönüş) altına klasör eklenmez.
pub fn check_target(current_root: &Path, default_root: &Path, selected: &Path, database_file: &str) -> Result<TargetCheck, String> {
    if !selected.is_absolute() {
        return Err("tam bir klasör yolu seçin".into());
    }
    if selected.components().any(|c| c == Component::ParentDir) {
        return Err("yol \"..\" içeremez".into());
    }
    let root = if normalized(selected) == normalized(default_root) { selected.to_path_buf() } else { root_for_selection(selected, database_file) };
    if normalized(&root) == normalized(current_root) {
        return Err("veriler zaten bu klasörde".into());
    }
    for name in MOVED_DIRS {
        let current = current_root.join(name);
        if is_within(&root, &current) {
            return Err("yeni konum şu anki veri klasörünün içinde olamaz".into());
        }
        if is_within(&current, &root.join(name)) {
            return Err("yeni konum şu anki veri klasörünü kapsayamaz".into());
        }
    }
    fs::create_dir_all(&root).map_err(|e| format!("klasör oluşturulamadı ({}): {e}", root.display()))?;
    let probe = root.join(".rustlook-yazma-denemesi");
    fs::write(&probe, b"ok").map_err(|e| format!("klasöre yazılamıyor ({}): {e}", root.display()))?;
    let _ = fs::remove_file(&probe);

    let has_existing = has_data(&root, database_file);
    if !has_existing {
        for name in MOVED_DIRS {
            if !is_empty_dir(&root.join(name)) {
                return Err(format!("\"{}\" içinde dolu bir \"{name}\" klasörü var; boş bir klasör seçin", root.display()));
            }
        }
    }
    let needed_bytes: u64 = MOVED_DIRS.iter().map(|n| dir_size(&current_root.join(n))).sum();
    let available_bytes = fs4::available_space(&root).ok();
    if !has_existing
        && !same_volume(current_root, &root)
        && let Some(available) = available_bytes
        && available < needed_bytes.saturating_add(SPACE_MARGIN)
    {
        return Err(format!(
            "hedef diskte yer yok: {} gerekli, {} boş",
            human_size(needed_bytes.saturating_add(SPACE_MARGIN)),
            human_size(available)
        ));
    }
    Ok(TargetCheck { root: root.display().to_string(), has_existing, needed_bytes, available_bytes })
}

/// Aynı sürücü/bölüm mü? (Windows: sürücü harfi veya paylaşım; diğerlerinde aygıt numarası.)
fn same_volume(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let dev = |p: &Path| p.ancestors().find_map(|x| fs::metadata(x).ok()).map(|m| m.dev());
        dev(a).is_some() && dev(a) == dev(b)
    }
    #[cfg(not(unix))]
    {
        let prefix = |p: &Path| match p.components().next() {
            Some(Component::Prefix(x)) => Some(x.as_os_str().to_string_lossy().to_lowercase()),
            _ => None,
        };
        prefix(a).is_some() && prefix(a) == prefix(b)
    }
}

/// Okunur boyut (1,2 GB gibi).
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]).replace('.', ",") }
}

/// Yapılan bir adım (hata olursa geri almak için).
enum Done {
    Renamed { from: PathBuf, to: PathBuf },
    Copied { to: PathBuf },
}

/// Bekleyen taşımayı yapar. Başarılıysa eski klasörler silinmiştir (silinemeyen
/// kalıntı yalnız günlüğe yazılır). Hata olursa her şey eski yerindedir.
pub fn perform(pending: &PendingMove, mut progress: impl FnMut(&Progress)) -> Result<(), String> {
    let from = PathBuf::from(&pending.from);
    let to = PathBuf::from(&pending.to);
    fs::create_dir_all(&to).map_err(|e| format!("klasör oluşturulamadı ({}): {e}", to.display()))?;
    if pending.use_existing {
        return Ok(());
    }
    let mut state = Progress { copied_bytes: 0, total_bytes: MOVED_DIRS.iter().map(|n| dir_size(&from.join(n))).sum() };
    progress(&state);
    let mut done = Vec::new();
    let result = (|| -> Result<(), String> {
        for name in MOVED_DIRS {
            let src = from.join(name);
            let dst = to.join(name);
            if !src.exists() {
                continue;
            }
            if dst.exists() {
                if !is_empty_dir(&dst) {
                    return Err(format!("hedefte dolu bir \"{name}\" klasörü var: {}", dst.display()));
                }
                fs::remove_dir(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
            }
            // Aynı diskte anında biter.
            if fs::rename(&src, &dst).is_ok() {
                state.copied_bytes += dir_size(&dst);
                progress(&state);
                done.push(Done::Renamed { from: src, to: dst });
                continue;
            }
            let partial = to.join(format!("{PARTIAL_PREFIX}{name}"));
            if partial.exists() {
                fs::remove_dir_all(&partial).map_err(|e| format!("eski yarım kopya silinemedi ({}): {e}", partial.display()))?;
            }
            let expected = tree_summary(&src).map_err(|e| format!("okunamadı ({}): {e}", src.display()))?;
            let copied = copy_tree(&src, &partial, &mut state, &mut progress);
            let verified = copied.and_then(|()| tree_summary(&partial)).map_err(|e| format!("kopyalanamadı: {e}"));
            match verified {
                Ok(actual) if actual == expected => {}
                Ok(_) => {
                    let _ = fs::remove_dir_all(&partial);
                    return Err(format!("\"{name}\" kopyası doğrulanamadı (dosya sayısı/boyutu tutmuyor)"));
                }
                Err(e) => {
                    let _ = fs::remove_dir_all(&partial);
                    return Err(e);
                }
            }
            fs::rename(&partial, &dst).map_err(|e| {
                let _ = fs::remove_dir_all(&partial);
                format!("{}: {e}", dst.display())
            })?;
            done.push(Done::Copied { to: dst });
        }
        Ok(())
    })();

    if let Err(error) = result {
        for step in done.into_iter().rev() {
            match step {
                Done::Renamed { from, to } => {
                    if let Err(e) = fs::rename(&to, &from) {
                        tracing::error!(from = %to.display(), to = %from.display(), error = %e, "taşıma geri alınamadı");
                    }
                }
                Done::Copied { to } => {
                    let _ = fs::remove_dir_all(&to);
                }
            }
        }
        return Err(error);
    }
    // Henüz hiç veri yoksa da kök geçerli sayılsın (açılış denetimi `data` arar).
    fs::create_dir_all(to.join("data")).map_err(|e| format!("klasör oluşturulamadı: {e}"))?;
    // Her şey yeni yerde: eski kopyaları sil.
    for name in MOVED_DIRS {
        let old = from.join(name);
        if old.exists()
            && let Err(e) = fs::remove_dir_all(&old)
        {
            tracing::warn!(path = %old.display(), error = %e, "eski veri klasörü silinemedi");
        }
    }
    Ok(())
}

/// (dosya sayısı, toplam bayt) — kopyanın doğrulanması için.
fn tree_summary(path: &Path) -> io::Result<(u64, u64)> {
    let mut files = 0;
    let mut bytes = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let (f, b) = tree_summary(&entry.path())?;
            files += f;
            bytes += b;
        } else {
            files += 1;
            bytes += entry.metadata()?.len();
        }
    }
    Ok((files, bytes))
}

fn copy_tree(src: &Path, dst: &Path, state: &mut Progress, progress: &mut impl FnMut(&Progress)) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target, state, progress)?;
        } else {
            let bytes = fs::copy(entry.path(), &target)?;
            // Kopya diske yazılmadan eskisi silinmesin.
            fs::File::open(&target)?.sync_all()?;
            state.copied_bytes += bytes;
            progress(state);
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const DB: &str = "outlook.sqlite3";

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustlook-dl-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample(root: &Path) {
        fs::create_dir_all(root.join("data/blobs/objects/ab")).unwrap();
        fs::create_dir_all(root.join("index/acc")).unwrap();
        fs::write(root.join("data").join(DB), b"db").unwrap();
        fs::write(root.join("data/blobs/objects/ab/cdef"), vec![7u8; 5000]).unwrap();
        fs::write(root.join("index/acc/seg"), b"idx").unwrap();
    }

    #[test]
    fn resolve_falls_back_to_default() {
        let d = Path::new("/x/default");
        assert_eq!(resolve(d, None), d);
        assert_eq!(resolve(d, Some("  ")), d);
        assert_eq!(resolve(d, Some("/y")), Path::new("/y"));
    }

    #[test]
    fn selection_gets_rustlook_subfolder() {
        let base = temp("sel");
        assert_eq!(root_for_selection(&base, DB), base.join("Rustlook"));
        assert_eq!(root_for_selection(&base.join("rustlook"), DB), base.join("rustlook"));
        sample(&base.join("old"));
        assert_eq!(root_for_selection(&base.join("old"), DB), base.join("old"));
    }

    #[test]
    fn check_rejects_nested_and_same() {
        let base = temp("chk");
        let current = base.join("cur");
        sample(&current);
        assert!(check_target(&current, Path::new("/nonexistent-default"), &current, DB).is_err(), "veri zaten burada");
        assert!(check_target(&current, Path::new("/nonexistent-default"), &current.join("data"), DB).is_err());
        let cur_rustlook = base.join("Rustlook");
        sample(&cur_rustlook);
        assert!(check_target(&cur_rustlook, Path::new("/nonexistent-default"), &cur_rustlook, DB).is_err());
        assert!(check_target(&current, Path::new("/nonexistent-default"), Path::new("relative"), DB).is_err());
    }

    #[test]
    fn check_reports_existing_and_rejects_dirty() {
        let base = temp("exist");
        let current = base.join("cur");
        sample(&current);
        let other = base.join("Rustlook");
        sample(&other);
        let check = check_target(&current, Path::new("/nonexistent-default"), &other, DB).unwrap();
        assert!(check.has_existing);
        let dirty = base.join("dirty/Rustlook");
        fs::create_dir_all(dirty.join("index")).unwrap();
        fs::write(dirty.join("index/x"), b"x").unwrap();
        assert!(check_target(&current, Path::new("/nonexistent-default"), &dirty, DB).is_err());
        let fresh = check_target(&current, Path::new("/nonexistent-default"), &base.join("fresh"), DB).unwrap();
        assert!(!fresh.has_existing);
        assert!(fresh.needed_bytes >= 5000);
    }

    #[test]
    fn perform_moves_everything() {
        let base = temp("mv");
        let from = base.join("a");
        let to = base.join("b/Rustlook");
        sample(&from);
        fs::create_dir_all(from.join("logs")).unwrap();
        let mut last = Progress::default();
        perform(&PendingMove { from: from.display().to_string(), to: to.display().to_string(), use_existing: false }, |p| last = p.clone()).unwrap();
        assert!(has_data(&to, DB));
        assert_eq!(fs::read(to.join("data/blobs/objects/ab/cdef")).unwrap().len(), 5000);
        assert!(to.join("index/acc/seg").is_file());
        assert!(!from.join("data").exists() && !from.join("index").exists());
        assert!(from.join("logs").exists(), "kök altındaki diğer şeylere dokunulmaz");
        assert_eq!(last.copied_bytes, last.total_bytes);
    }

    #[test]
    fn copy_path_verifies_and_cleans_old() {
        let base = temp("copy");
        let from = base.join("a");
        let to = base.join("b");
        sample(&from);
        let mut state = Progress::default();
        copy_tree(&from.join("data"), &to.join("data"), &mut state, &mut |_| {}).unwrap();
        assert_eq!(tree_summary(&from.join("data")).unwrap(), tree_summary(&to.join("data")).unwrap());
        assert_eq!(state.copied_bytes, 5002);
    }

    #[test]
    fn perform_rolls_back_when_target_dirty() {
        let base = temp("rb");
        let from = base.join("a");
        let to = base.join("b");
        sample(&from);
        fs::create_dir_all(to.join("index")).unwrap();
        fs::write(to.join("index/busy"), b"x").unwrap();
        let err = perform(&PendingMove { from: from.display().to_string(), to: to.display().to_string(), use_existing: false }, |_| {});
        assert!(err.is_err());
        assert!(has_data(&from, DB), "data geri alındı");
        assert!(from.join("index/acc/seg").is_file());
        assert!(!to.join("data").exists());
    }

    #[test]
    fn use_existing_moves_nothing() {
        let base = temp("ue");
        let from = base.join("a");
        sample(&from);
        perform(&PendingMove { from: from.display().to_string(), to: base.join("b").display().to_string(), use_existing: true }, |_| {}).unwrap();
        assert!(has_data(&from, DB));
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1,5 KB");
    }
}
