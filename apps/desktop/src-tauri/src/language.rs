//! Interface language (Turkish, English, German, Spanish).
//!
//! The installer lets the user pick a language and stores the Windows LCID in
//! `HKCU\Software\Rustlook\InstallerLanguage` (see `windows/hooks.nsh`). The app
//! adopts that choice the first time it sees it; afterwards the language picked in
//! Settings → General wins until the installer records a different language.

use crate::shell_settings::SettingsFile;

/// Supported language codes.
pub const SUPPORTED: [&str; 4] = ["tr", "en", "de", "es"];

/// Normalizes a language code; unknown codes yield `None`.
pub fn normalize(code: &str) -> Option<&'static str> {
    let lower = code.trim().to_ascii_lowercase();
    let primary = lower.split(['-', '_']).next().unwrap_or_default();
    SUPPORTED.into_iter().find(|c| *c == primary)
}

/// Maps a Windows LCID (as NSIS writes `$LANGUAGE`) to a language code.
pub fn from_lcid(lcid: &str) -> Option<&'static str> {
    let value: u32 = lcid.trim().parse().ok()?;
    // The primary language id is the low 10 bits of the LCID.
    match value & 0x3ff {
        0x1f => Some("tr"),
        0x09 => Some("en"),
        0x07 => Some("de"),
        0x0a => Some("es"),
        _ => None,
    }
}

/// LCID the installer recorded, if any.
#[cfg(windows)]
fn installer_lcid() -> Option<String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\Rustlook").ok()?;
    key.get_value::<String, _>("InstallerLanguage").ok()
}

#[cfg(not(windows))]
fn installer_lcid() -> Option<String> {
    None
}

/// Resolves the interface language and remembers the decision in `shell.json`.
/// Returns `None` when nothing was chosen yet (the UI then follows the system language).
pub fn resolve(settings: &SettingsFile) -> Option<String> {
    let current = settings.get();
    let installer = installer_lcid();
    if let Some(lcid) = installer {
        if current.installer_language_seen.as_deref() != Some(lcid.as_str()) {
            if let Some(code) = from_lcid(&lcid) {
                let _ = settings.update(|s| {
                    s.language = Some(code.to_owned());
                    s.installer_language_seen = Some(lcid.clone());
                });
                return Some(code.to_owned());
            }
        }
    }
    current.language.as_deref().and_then(normalize).map(str::to_owned)
}

/// Tray menu labels: (open, quit).
pub fn tray_labels(code: Option<&str>) -> (&'static str, &'static str) {
    match code.and_then(normalize) {
        Some("tr") => ("Rustlook'u aç", "Çıkış"),
        Some("de") => ("Rustlook öffnen", "Beenden"),
        Some("es") => ("Abrir Rustlook", "Salir"),
        _ => ("Open Rustlook", "Quit"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcid_and_codes() {
        assert_eq!(from_lcid("1055"), Some("tr"));
        assert_eq!(from_lcid("1033"), Some("en"));
        assert_eq!(from_lcid("1031"), Some("de"));
        assert_eq!(from_lcid("1034"), Some("es"));
        assert_eq!(from_lcid("3082"), Some("es"));
        assert_eq!(from_lcid("1036"), None);
        assert_eq!(normalize("de-DE"), Some("de"));
        assert_eq!(normalize("fr"), None);
    }
}
