//! Yerel ağ klasöründen güncelleme (ör. `\\192.0.2.10\Paylasim\rustlook`).
//!
//! Klasördeki en yeni `Rustlook_<sürüm>_x64-setup.exe` ve yanındaki `.sig`
//! dosyası bulunur. İmza, uygulamaya gömülü güncelleme açık anahtarıyla
//! (minisign) doğrulanmadan hiçbir kurulum çalıştırılmaz. Kurulum önce geçici
//! klasöre kopyalanır, imza **kopya** üzerinde doğrulanır ve kopya çalıştırılır.

use base64::Engine as _;
use std::path::{Path, PathBuf};

/// Sürüm: `ana.yan.yama`.
pub type Version = (u64, u64, u64);

/// "1.2.3" → (1, 2, 3). Ek (`-beta`) varsa yok sayılır.
pub fn parse_version(text: &str) -> Option<Version> {
    let core = text.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next().unwrap_or(Some(0))?);
    parts.next().is_none().then_some(version)
}

/// Kullanıcının yazdığı yolu UNC biçimine getirir:
/// `192.0.2.10/Paylasim/rustlook`, `\\192.0.2.10\Paylasim\rustlook` veya
/// `smb://192.0.2.10/Paylasim/rustlook` → `\\192.0.2.10\Paylasim\rustlook`.
pub fn normalize_share(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    let without_scheme = trimmed.strip_prefix("smb://").or_else(|| trimmed.strip_prefix("file://")).unwrap_or(trimmed);
    let parts: Vec<&str> = without_scheme.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let [host, share, rest @ ..] = parts.as_slice() else {
        return Err("klasör “sunucu/paylaşım/klasör” biçiminde olmalı".into());
    };
    let host_ok = host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !host_ok {
        return Err(format!("geçersiz sunucu adı: {host}"));
    }
    if parts.iter().any(|p| *p == ".." || p.contains(':')) {
        return Err("klasör yolunda “..” veya “:” olamaz".into());
    }
    let mut unc = format!(r"\\{host}\{share}");
    for part in rest {
        unc.push('\\');
        unc.push_str(part);
    }
    Ok(unc)
}

/// UNC yolunun sunucu ve paylaşım kökü: (`192.0.2.10`, `\\192.0.2.10\Paylasim`).
pub fn share_root(unc: &str) -> Option<(String, String)> {
    let mut parts = unc.trim_start_matches('\\').split('\\');
    let host = parts.next()?.to_owned();
    let share = parts.next()?;
    Some((host.clone(), format!(r"\\{host}\{share}")))
}

/// Klasörde bulunan kurulum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Sürüm.
    pub version: Version,
    /// Kurulum dosyası.
    pub installer: PathBuf,
    /// İmza dosyası.
    pub signature: PathBuf,
}

/// `Rustlook_0.2.0_x64-setup.exe` → 0.2.0.
pub fn version_from_file_name(name: &str) -> Option<Version> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix("-setup.exe")?;
    let mut fields = stem.split('_');
    let product = fields.next()?;
    if product != "rustlook" {
        return None;
    }
    parse_version(fields.next()?)
}

/// Klasördeki en yeni imzalı kurulum.
pub fn latest_in(dir: &Path) -> Result<Option<Candidate>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{} okunamadı: {e}", dir.display()))?;
    let mut best: Option<Candidate> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(version) = version_from_file_name(&name) else { continue };
        let installer = entry.path();
        let signature = dir.join(format!("{name}.sig"));
        if !signature.is_file() {
            tracing::warn!(file = %name, "imza dosyası yok; atlandı");
            continue;
        }
        if best.as_ref().is_none_or(|b| version > b.version) {
            best = Some(Candidate { version, installer, signature });
        }
    }
    Ok(best)
}

/// `data`'nın imzasını gömülü açık anahtarla doğrular. İmzanın güvenilir
/// yorumundaki dosya adı da `file_name` olmalıdır (eski bir sürümün yeni adla
/// konmasını engeller).
pub fn verify(pubkey_b64: &str, signature_b64: &str, data: &[u8], file_name: &str) -> Result<(), String> {
    let decode = |text: &str| -> Result<String, String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(|e| format!("base64: {e}"))?;
        String::from_utf8(bytes).map_err(|_| "imza metni UTF-8 değil".to_owned())
    };
    let key = minisign_verify::PublicKey::decode(&decode(pubkey_b64)?).map_err(|e| format!("açık anahtar: {e}"))?;
    let signature = minisign_verify::Signature::decode(&decode(signature_b64)?).map_err(|e| format!("imza: {e}"))?;
    key.verify(data, &signature, true).map_err(|e| format!("imza doğrulanamadı: {e}"))?;
    let signed_file = signature
        .trusted_comment()
        .split('\t')
        .find_map(|field| field.strip_prefix("file:"))
        .unwrap_or_default();
    if !signed_file.eq_ignore_ascii_case(file_name) {
        return Err(format!("imza başka bir dosya için ({signed_file})"));
    }
    Ok(())
}

#[cfg(windows)]
fn hidden(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW)
}

/// Paylaşım için kullanıcı adı ve parolayı Windows Kimlik Bilgisi
/// Yöneticisi'ne kaydeder (`cmdkey`). Uygulama parolayı saklamaz.
#[cfg(windows)]
pub fn remember_credentials(host: &str, user: &str, password: &str) -> Result<(), String> {
    let status = hidden(std::process::Command::new("cmdkey").arg(format!("/add:{host}")).arg(format!("/user:{user}")).arg(format!("/pass:{password}")))
        .status()
        .map_err(|e| format!("cmdkey çalıştırılamadı: {e}"))?;
    if status.success() { Ok(()) } else { Err("kimlik bilgisi kaydedilemedi (cmdkey)".into()) }
}

/// Windows dışı: desteklenmez.
#[cfg(not(windows))]
pub fn remember_credentials(_host: &str, _user: &str, _password: &str) -> Result<(), String> {
    Err("ağ kimlik bilgisi kaydı yalnızca Windows'ta".into())
}

/// Paylaşıma bağlanır (kayıtlı kimlik bilgisiyle). Zaten bağlıysa sorun yok.
#[cfg(windows)]
pub fn connect(root: &str) {
    let result = hidden(std::process::Command::new("net").arg("use").arg(root)).status();
    if let Err(error) = result {
        tracing::warn!(%error, "net use çalıştırılamadı");
    }
}

/// Windows dışı: bir şey yapılmaz.
#[cfg(not(windows))]
pub fn connect(_root: &str) {}

/// Kurulumu geçici klasöre kopyalar, imzasını doğrular; çalıştırılabilir kopyanın yolunu döndürür.
pub fn stage_verified(candidate: &Candidate, pubkey_b64: &str) -> Result<PathBuf, String> {
    let file_name = candidate
        .installer
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or("kurulum dosya adı yok")?;
    let dir = std::env::temp_dir().join("rustlook-update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("geçici klasör: {e}"))?;
    let staged = dir.join(&file_name);
    std::fs::copy(&candidate.installer, &staged).map_err(|e| format!("kurulum kopyalanamadı: {e}"))?;
    let data = std::fs::read(&staged).map_err(|e| format!("kurulum okunamadı: {e}"))?;
    let signature = std::fs::read_to_string(&candidate.signature).map_err(|e| format!("imza okunamadı: {e}"))?;
    if let Err(error) = verify(pubkey_b64, &signature, &data, &file_name) {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_paths_are_normalized() {
        for input in [r"192.0.2.10/Paylasim/rustlook", r"\\192.0.2.10\Paylasim\rustlook\", "smb://192.0.2.10/Paylasim/rustlook"] {
            assert_eq!(normalize_share(input).as_deref(), Ok(r"\\192.0.2.10\Paylasim\rustlook"));
        }
        assert!(normalize_share("sunucu").is_err());
        assert!(normalize_share(r"\\h\s\..\x").is_err());
        assert_eq!(
            share_root(r"\\192.0.2.10\Paylasim\rustlook"),
            Some(("192.0.2.10".to_owned(), r"\\192.0.2.10\Paylasim".to_owned()))
        );
    }

    #[test]
    fn versions_come_from_installer_names() {
        assert_eq!(version_from_file_name("Rustlook_0.2.0_x64-setup.exe"), Some((0, 2, 0)));
        assert_eq!(version_from_file_name("rustlook_1.10.3_x64-setup.EXE"), Some((1, 10, 3)));
        assert_eq!(version_from_file_name("Other_9.9.9_x64-setup.exe"), None);
        assert_eq!(version_from_file_name("Rustlook_0.2.0_x64-setup.exe.sig"), None);
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
    }
}
