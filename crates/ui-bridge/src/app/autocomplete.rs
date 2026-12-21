//! Alıcı otomatik tamamlama.
//!
//! - Outlook'un otomatik tamamlama listesini bulma ve içe aktarma: Outlook 2010+
//!   `%LOCALAPPDATA%\Microsoft\Outlook\RoamCache\Stream_Autocomplete_*.dat`,
//!   Outlook 2003/2007 `%APPDATA%\Microsoft\Outlook\*.nk2`. İkisi de aynı ikili
//!   biçimdedir ([MS-OXOCFG] "autocomplete stream"; NK2): başlık, satır sayısı,
//!   her satırda MAPI özellik değerleri.
//! - Öneri: hesabın kişileri (içe aktarılanlar dahil) + Gönderilmiş Öğeler'deki alıcılar.
//!
//! İçe aktarılan adresler hesabın "Önerilen Kişiler (Outlook)" adres defterine
//! kişi olarak yazılır; zaten bir kişide bulunan adresler atlanır.

use rustlook_core::ids::{AccountId, AddressBookId, ContactId};
use rustlook_core::model::{ContactEmail, ContactRecord, NewAddressBook};
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use storage_sync::Storage;

const MAGIC: u32 = 0xBAAD_F00D;
const MAX_FILE: u64 = 64 * 1024 * 1024;
const BOOK_REMOTE_ID: &str = "outlook-autocomplete";
const BOOK_NAME: &str = "Önerilen Kişiler (Outlook)";

const PR_DISPLAY_NAME: u16 = 0x3001;
const PR_ADDRTYPE: u16 = 0x3002;
const PR_EMAIL_ADDRESS: u16 = 0x3003;
const PR_SMTP_ADDRESS: u16 = 0x39FE;
const PR_NICK_DISPLAY: u16 = 0x6001;
const PR_NICK_EMAIL: u16 = 0x6003;

/// Otomatik tamamlama listesindeki bir adres.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteEntry {
    /// Görünen ad.
    pub name: Option<String>,
    /// SMTP adresi.
    pub address: String,
}

/// Bilgisayarda bulunan Outlook otomatik tamamlama dosyası.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutocompleteSource {
    /// Dosya yolu.
    pub path: String,
    /// `roamcache` (Outlook 2010+) veya `nk2` (Outlook 2003/2007).
    pub kind: String,
    /// İçindeki geçerli e-posta adresi sayısı.
    pub entries: u64,
    /// Son değişiklik (epoch ms).
    pub modified_at: Option<i64>,
}

#[derive(Default)]
struct Row_ {
    props: Vec<(u16, Value)>,
}

enum Value {
    Text(String),
    Other,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn u32(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.data.get(self.pos..self.pos + 4)?.try_into().ok()?;
        self.pos += 4;
        Some(u32::from_le_bytes(bytes))
    }
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let end = self.pos.checked_add(n)?;
        let bytes = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(bytes)
    }
}

/// Değeri 8 baytlık birleşimin ardından "4 bayt uzunluk + veri" olarak gelen türler.
const fn is_variable(prop_type: u16) -> bool {
    matches!(prop_type, 0x001E | 0x001F | 0x0102 | 0x0048 | 0x00FB | 0x00FD | 0x00FE) || prop_type & 0x1000 != 0
}

fn utf16(bytes: &[u8]) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&units).trim_end_matches('\0').trim().to_owned()
}

fn ansi(bytes: &[u8]) -> String {
    let (text, _, _) = encoding_rs::WINDOWS_1254.decode(bytes);
    text.trim_end_matches('\0').trim().to_owned()
}

fn parse_rows(data: &[u8], count_at: usize) -> Option<Vec<Row_>> {
    let mut r = Reader { data, pos: count_at };
    let rows = r.u32()?;
    // Her satır en az 4 bayt: saçma sayılar erken elenir.
    if u64::from(rows) * 4 > data.len() as u64 {
        return None;
    }
    let mut out = Vec::with_capacity(rows.min(100_000) as usize);
    for _ in 0..rows {
        let props = r.u32()?;
        if u64::from(props) * 16 > (data.len() - r.pos) as u64 {
            return None;
        }
        let mut row = Row_::default();
        for _ in 0..props {
            let tag = r.u32()?;
            let _reserved = r.u32()?;
            let _union = r.take(8)?;
            let prop_type = (tag & 0xFFFF) as u16;
            let prop_id = (tag >> 16) as u16;
            if is_variable(prop_type) {
                let len = r.u32()? as usize;
                let bytes = r.take(len)?;
                let value = match prop_type {
                    0x001F => Value::Text(utf16(bytes)),
                    0x001E => Value::Text(ansi(bytes)),
                    _ => Value::Other,
                };
                row.props.push((prop_id, value));
            }
        }
        out.push(row);
    }
    Some(out)
}

fn plausible_address(text: &str) -> Option<String> {
    let text = text.trim().trim_start_matches("SMTP:").trim_start_matches("smtp:").trim();
    let text = text.trim_matches(|c| c == '<' || c == '>' || c == '\'' || c == '"');
    let (local, domain) = text.split_once('@')?;
    let ok = !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && text.len() <= 254
        && !text.chars().any(|c| c.is_whitespace() || c.is_control() || c == '<' || c == '>' || c == ',' || c == ';');
    ok.then(|| text.to_owned())
}

/// Otomatik tamamlama akışını (Stream_Autocomplete .dat / .nk2) çözer.
///
/// # Errors
/// Dosya bu biçimde değilse.
pub fn parse_stream(data: &[u8]) -> DomainResult<Vec<AutocompleteEntry>> {
    let magic = data.get(..4).and_then(|b| <[u8; 4]>::try_from(b).ok()).map(u32::from_le_bytes);
    if magic != Some(MAGIC) {
        return Err(DomainError::Validation("Outlook otomatik tamamlama dosyası değil".into()));
    }
    // NK2 / RoamCache: 12 baytlık başlık (imza, sürüm, sürüm) + satır sayısı. Bazı
    // sürümler sayıyı 8. baytta tutar; hangisi tutarlı ayrışıyorsa o kullanılır.
    let rows = parse_rows(data, 12)
        .or_else(|| parse_rows(data, 8))
        .ok_or_else(|| DomainError::Validation("otomatik tamamlama dosyası çözülemedi".into()))?;
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for row in rows {
        let text = |id: u16| {
            row.props.iter().find_map(|(p, v)| match v {
                Value::Text(t) if *p == id && !t.is_empty() => Some(t.as_str()),
                _ => None,
            })
        };
        let smtp_type = text(PR_ADDRTYPE).is_none_or(|t| t.eq_ignore_ascii_case("SMTP"));
        let address = text(PR_SMTP_ADDRESS)
            .and_then(plausible_address)
            .or_else(|| text(PR_EMAIL_ADDRESS).filter(|_| smtp_type).and_then(plausible_address))
            .or_else(|| text(PR_NICK_EMAIL).and_then(plausible_address));
        let Some(address) = address else { continue };
        if !seen.insert(address.to_lowercase()) {
            continue;
        }
        let name = text(PR_DISPLAY_NAME)
            .or_else(|| text(PR_NICK_DISPLAY))
            .map(|n| n.trim_matches(|c| c == '\'' || c == '"').trim().to_owned())
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&address));
        entries.push(AutocompleteEntry { name, address });
    }
    Ok(entries)
}

fn read_file(path: &Path) -> DomainResult<Vec<u8>> {
    let meta = std::fs::metadata(path).map_err(|e| DomainError::io("otomatik tamamlama dosyası", &e))?;
    if meta.len() > MAX_FILE {
        return Err(DomainError::Validation("otomatik tamamlama dosyası çok büyük".into()));
    }
    std::fs::read(path).map_err(|e| DomainError::io("otomatik tamamlama dosyası", &e))
}

fn candidates() -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    let mut add_dir = |dir: PathBuf, kind: &'static str, matches: fn(&str) -> bool| {
        if let Ok(read) = std::fs::read_dir(&dir) {
            for entry in read.flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if matches(&name) && entry.file_type().is_ok_and(|t| t.is_file()) {
                    out.push((entry.path(), kind));
                }
            }
        }
    };
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        add_dir(PathBuf::from(local).join("Microsoft").join("Outlook").join("RoamCache"), "roamcache", |n| {
            n.starts_with("stream_autocomplete") && n.ends_with(".dat")
        });
    }
    if let Some(roaming) = std::env::var_os("APPDATA") {
        add_dir(PathBuf::from(roaming).join("Microsoft").join("Outlook"), "nk2", |n| n.ends_with(".nk2"));
    }
    out
}

/// Bilgisayardaki Outlook otomatik tamamlama dosyalarını bulur (boş olanlar hariç).
#[must_use]
pub fn scan() -> Vec<AutocompleteSource> {
    let mut found: Vec<AutocompleteSource> = candidates()
        .into_iter()
        .filter_map(|(path, kind)| {
            let data = read_file(&path).ok()?;
            let entries = parse_stream(&data).ok()?.len() as u64;
            let modified_at = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_millis()).ok());
            (entries > 0).then(|| AutocompleteSource { path: path.display().to_string(), kind: kind.into(), entries, modified_at })
        })
        .collect();
    found.sort_by_key(|s| std::cmp::Reverse(s.modified_at));
    found
}

/// Kullanıcının seçtiği dosyayı denetler: geçerli bir otomatik tamamlama
/// listesiyse kaç adres içerdiğini döndürür.
///
/// # Errors
/// Dosya okunamaz ya da bu biçimde değilse.
pub fn inspect(path: &Path) -> DomainResult<AutocompleteSource> {
    let entries = parse_stream(&read_file(path)?)?.len() as u64;
    let modified_at = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok());
    let nk2 = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("nk2"));
    Ok(AutocompleteSource { path: path.display().to_string(), kind: if nk2 { "nk2" } else { "roamcache" }.into(), entries, modified_at })
}

async fn autocomplete_book(storage: &Storage, account_id: AccountId) -> DomainResult<AddressBookId> {
    let existing: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM address_books WHERE account_id = ? AND remote_id = ?")
            .bind(account_id.as_uuid())
            .bind(BOOK_REMOTE_ID)
            .fetch_optional(storage.read().pool())
            .await
            .map_err(|e| DomainError::storage("adres defteri", e.to_string()))?;
    if let Some(id) = existing {
        return Ok(AddressBookId::from_uuid(id));
    }
    let id = AddressBookId::new();
    storage
        .writer()
        .upsert_address_book(NewAddressBook {
            id,
            account_id,
            remote_id: Some(BOOK_REMOTE_ID.into()),
            name: BOOK_NAME.into(),
            is_default: false,
        })
        .await?;
    Ok(id)
}

/// Dosyadaki adresleri hesabın kişilerine ekler; eklenen sayısını döndürür.
///
/// # Errors
/// Dosya okunamaz/çözülemezse veya depolama hatası.
pub async fn import(storage: &Storage, account_id: AccountId, path: &Path) -> DomainResult<u64> {
    let entries = parse_stream(&read_file(path)?)?;
    let known: HashSet<String> = sqlx::query_scalar(
        "SELECT e.address_normalized FROM contact_emails e JOIN contacts c ON c.id = e.contact_id \
           JOIN address_books b ON b.id = c.address_book_id WHERE b.account_id = ?",
    )
    .bind(account_id.as_uuid())
    .fetch_all(storage.read().pool())
    .await
    .map_err(|e| DomainError::storage("kişi adresleri", e.to_string()))?
    .into_iter()
    .collect();
    let fresh: Vec<AutocompleteEntry> = entries.into_iter().filter(|e| !known.contains(&e.address.to_lowercase())).collect();
    if fresh.is_empty() {
        return Ok(0);
    }
    let book = autocomplete_book(storage, account_id).await?;
    let mut added = 0;
    for entry in fresh {
        storage
            .writer()
            .save_contact(ContactRecord {
                id: ContactId::new(),
                address_book_id: book,
                display_name: entry.name.clone().unwrap_or_else(|| entry.address.clone()),
                emails: vec![ContactEmail { address: entry.address, label: None, is_primary: true }],
                ..ContactRecord::default()
            })
            .await?;
        added += 1;
    }
    Ok(added)
}

fn like_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// Yazılan metne uyan alıcılar: kişiler önce, sonra en sık yazılan gönderilmiş alıcılar.
///
/// # Errors
/// Depolama hatası.
pub async fn suggest(storage: &Storage, account_id: Option<AccountId>, query: &str, limit: usize) -> DomainResult<Vec<AutocompleteEntry>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let prefix = format!("{}%", like_escape(&query.to_lowercase()));
    let anywhere = format!("%{}%", like_escape(query));
    let account = account_id.map(|a| a.as_uuid());
    let rows = sqlx::query(
        "SELECT name, address, norm, score FROM ( \
           SELECT c.display_name AS name, e.address AS address, e.address_normalized AS norm, 1000000 AS score \
             FROM contact_emails e JOIN contacts c ON c.id = e.contact_id JOIN address_books b ON b.id = c.address_book_id \
            WHERE (?1 IS NULL OR b.account_id = ?1) \
              AND (e.address_normalized LIKE ?2 ESCAPE '\\' OR c.display_name LIKE ?3 ESCAPE '\\') \
           UNION ALL \
           SELECT MAX(r.display_name), MAX(r.address), r.address_normalized, COUNT(*) \
             FROM message_recipients r JOIN messages m ON m.id = r.message_id JOIN folders f ON f.id = m.folder_id \
            WHERE f.role = 'sent' AND r.kind IN ('to', 'cc', 'bcc') AND (?1 IS NULL OR m.account_id = ?1) \
              AND (r.address_normalized LIKE ?2 ESCAPE '\\' OR r.display_name LIKE ?3 ESCAPE '\\') \
            GROUP BY r.address_normalized \
         ) ORDER BY score DESC LIMIT 200",
    )
    .bind(account)
    .bind(&prefix)
    .bind(&anywhere)
    .fetch_all(storage.read().pool())
    .await
    .map_err(|e| DomainError::storage("alıcı önerisi", e.to_string()))?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        let norm: String = row.try_get("norm").unwrap_or_default();
        if !seen.insert(norm) {
            continue;
        }
        let address: String = row.try_get("address").unwrap_or_default();
        let name: Option<String> = row.try_get("name").ok().flatten();
        out.push(AutocompleteEntry { name: name.filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&address)), address });
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prop_text(out: &mut Vec<u8>, id: u16, text: &str) {
        out.extend_from_slice(&((u32::from(id) << 16) | 0x001F).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&[0; 8]);
        let mut bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        bytes.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&bytes);
    }

    fn prop_int(out: &mut Vec<u8>, id: u16) {
        out.extend_from_slice(&((u32::from(id) << 16) | 0x0003).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&[7, 0, 0, 0, 0, 0, 0, 0]);
    }

    fn sample() -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&MAGIC.to_le_bytes());
        f.extend_from_slice(&0x0A_u32.to_le_bytes());
        f.extend_from_slice(&0x01_u32.to_le_bytes());
        f.extend_from_slice(&3_u32.to_le_bytes());
        // 1: SMTP
        f.extend_from_slice(&4_u32.to_le_bytes());
        prop_text(&mut f, PR_DISPLAY_NAME, "Ayşe Yılmaz");
        prop_text(&mut f, PR_ADDRTYPE, "SMTP");
        prop_text(&mut f, PR_EMAIL_ADDRESS, "ayse@ornek.com.tr");
        prop_int(&mut f, 0x3FFD);
        // 2: Exchange (EX) + SMTP adresi
        f.extend_from_slice(&4_u32.to_le_bytes());
        prop_text(&mut f, PR_DISPLAY_NAME, "Mehmet Kaya");
        prop_text(&mut f, PR_ADDRTYPE, "EX");
        prop_text(&mut f, PR_EMAIL_ADDRESS, "/o=Org/ou=Exchange/cn=Recipients/cn=mkaya");
        prop_text(&mut f, PR_SMTP_ADDRESS, "mehmet.kaya@ornek.com.tr");
        // 3: EX, SMTP yok → atlanır
        f.extend_from_slice(&2_u32.to_le_bytes());
        prop_text(&mut f, PR_ADDRTYPE, "EX");
        prop_text(&mut f, PR_EMAIL_ADDRESS, "/o=Org/cn=x");
        // Kuyruk (metadata)
        f.extend_from_slice(&[0; 12]);
        f
    }

    #[test]
    fn parses_autocomplete_stream() {
        let entries = parse_stream(&sample()).unwrap();
        assert_eq!(
            entries,
            vec![
                AutocompleteEntry { name: Some("Ayşe Yılmaz".into()), address: "ayse@ornek.com.tr".into() },
                AutocompleteEntry { name: Some("Mehmet Kaya".into()), address: "mehmet.kaya@ornek.com.tr".into() },
            ]
        );
    }

    #[test]
    fn rejects_other_files_and_truncation() {
        assert!(parse_stream(b"PK\x03\x04 zip").is_err());
        let data = sample();
        assert!(parse_stream(&data[..40]).is_err());
    }

    #[test]
    fn validates_addresses() {
        assert_eq!(plausible_address("SMTP:Deniz@X.com"), Some("Deniz@X.com".into()));
        assert_eq!(plausible_address("'a@b.co'"), Some("a@b.co".into()));
        assert_eq!(plausible_address("not an address"), None);
        assert_eq!(plausible_address("a b@c.com"), None);
    }
}
