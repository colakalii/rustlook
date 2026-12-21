//! One-time move of the app folders from the old bundle identifier
//! (`com.outlookrust.desktop`, versions up to 0.4.x) to `com.rustlook.desktop`.
//!
//! Runs in `main` before Tauri starts, so nothing has the folders open yet. Every
//! entry of an old folder is renamed into the new folder unless the new folder
//! already has an entry with that name; the step is idempotent and an
//! interrupted move simply continues on the next start. Nothing is ever deleted
//! except the old folder once it is empty.

use std::path::{Path, PathBuf};

/// Bundle identifier used before 0.5.0.
pub const OLD_IDENTIFIER: &str = "com.outlookrust.desktop";
/// Current bundle identifier (must match `tauri.conf.json`).
pub const NEW_IDENTIFIER: &str = "com.rustlook.desktop";

/// Base folders Tauri derives app folders from on this platform.
fn base_dirs() -> Vec<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut dirs = Vec::new();
    if cfg!(windows) {
        dirs.extend(env("APPDATA"));
        dirs.extend(env("LOCALAPPDATA"));
    } else if cfg!(target_os = "macos") {
        if let Some(home) = env("HOME") {
            dirs.push(home.join("Library/Application Support"));
            dirs.push(home.join("Library/Caches"));
            dirs.push(home.join("Library/Logs"));
        }
    } else {
        let home = env("HOME");
        dirs.extend(env("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/share"))));
        dirs.extend(env("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config"))));
        dirs.extend(env("XDG_CACHE_HOME").or_else(|| home.as_ref().map(|h| h.join(".cache"))));
    }
    dirs.dedup();
    dirs
}

/// Moves the entries of `old` into `new`. Returns a line per action for the log.
pub fn merge_into(old: &Path, new: &Path) -> Vec<String> {
    let mut report = Vec::new();
    let Ok(entries) = std::fs::read_dir(old) else { return report };
    if let Err(e) = std::fs::create_dir_all(new) {
        report.push(format!("could not create {}: {e}", new.display()));
        return report;
    }
    for entry in entries.flatten() {
        let target = new.join(entry.file_name());
        if target.exists() {
            report.push(format!("kept {} (already present)", target.display()));
            continue;
        }
        match std::fs::rename(entry.path(), &target) {
            Ok(()) => report.push(format!("moved {} -> {}", entry.path().display(), target.display())),
            Err(e) => report.push(format!("could not move {}: {e}", entry.path().display())),
        }
    }
    // Removes the old folder only when it is empty now.
    if std::fs::remove_dir(old).is_ok() {
        report.push(format!("removed empty {}", old.display()));
    }
    report
}

/// Moves every old app folder that still exists. Returns log lines.
pub fn migrate() -> Vec<String> {
    base_dirs()
        .into_iter()
        .filter(|base| base.join(OLD_IDENTIFIER).is_dir())
        .flat_map(|base| merge_into(&base.join(OLD_IDENTIFIER), &base.join(NEW_IDENTIFIER)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_without_overwriting() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("rustlook-legacy-{}", std::process::id()));
        let old = root.join(OLD_IDENTIFIER);
        let new = root.join(NEW_IDENTIFIER);
        std::fs::create_dir_all(old.join("data"))?;
        std::fs::write(old.join("data/outlook.sqlite3"), b"db")?;
        std::fs::write(old.join("shell.json"), b"old")?;
        std::fs::create_dir_all(&new)?;
        std::fs::write(new.join("shell.json"), b"new")?;
        merge_into(&old, &new);
        assert_eq!(std::fs::read(new.join("data/outlook.sqlite3"))?, b"db");
        assert_eq!(std::fs::read(new.join("shell.json"))?, b"new");
        assert!(old.join("shell.json").exists(), "conflicting entry stays in the old folder");
        std::fs::remove_dir_all(&root)
    }
}
