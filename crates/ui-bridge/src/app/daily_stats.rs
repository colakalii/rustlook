//! Günlük istatistikler: verilen gün aralığında gelen postaların toplamı,
//! okunan/okunmayan ve yanıtlanmayan sayıları (gün içinde posta kaçırılmış
//! mı görmek için).
//!
//! - Aynı ileti birden çok klasörde olabilir (Gmail'de Gelen Kutusu + Tüm
//!   Postalar): `Message-ID` ile bir kez sayılır, biri okunduysa okunmuş sayılır.
//! - Gönderilmiş, Taslaklar, Giden ve Önemsiz klasörleri ile kullanıcının
//!   kendi gönderdikleri sayılmaz. Çöp Kutusu'ndakiler "silinen" sayılır.
//! - Yanıtlandı: `\Answered` bayrağı veya Gönderilmiş'te `In-Reply-To`
//!   başlığı bu iletiyi gösteren bir posta varsa (Gmail web `\Answered`
//!   koymaz). Bülten/liste postaları (`List-Unsubscribe`) ve `noreply`
//!   adreslerinden gelenler yanıt beklemez.

use rustlook_core::ids::{AccountId, MessageId};
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use storage_sync::Storage;

/// Listelerde gösterilecek en çok ileti.
const MAX_ITEMS: usize = 200;

/// Bir hesabın günlük sayıları.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyCounts {
    /// Hesap (`None`: tüm hesaplar).
    pub account_id: Option<AccountId>,
    /// Gelen (silinenler dahil).
    pub total: u32,
    /// Okunmuş.
    pub read: u32,
    /// Okunmamış.
    pub unread: u32,
    /// Yanıt bekleyen (bülten ve silinenler hariç).
    pub unanswered: u32,
    /// Yanıtlanan.
    pub answered: u32,
    /// Bülten/liste postası.
    pub bulk: u32,
    /// Sonradan silinen (Çöp Kutusu'nda).
    pub deleted: u32,
}

/// Listede gösterilen ileti.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyItem {
    /// İleti.
    pub message_id: MessageId,
    /// Hesap.
    pub account_id: AccountId,
    /// Konu.
    pub subject: String,
    /// Gönderen adı veya adresi.
    pub from: String,
    /// Geliş anı.
    pub received_at: i64,
    /// Okundu mu.
    pub is_read: bool,
    /// Yanıtlandı mı.
    pub answered: bool,
}

/// Günlük istatistik.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyStats {
    /// Aralık başı (UTC ms).
    pub from: i64,
    /// Aralık sonu (hariç).
    pub to: i64,
    /// Tüm hesaplar.
    pub total: DailyCounts,
    /// Hesap başına.
    pub accounts: Vec<DailyCounts>,
    /// Okunmamışlar (yeniden eskiye).
    pub unread_items: Vec<DailyItem>,
    /// Yanıt bekleyenler (yeniden eskiye).
    pub unanswered_items: Vec<DailyItem>,
}

/// Sorgudan okunan satır.
struct Row1 {
    id: MessageId,
    account: AccountId,
    key: String,
    subject: String,
    from: String,
    received_at: i64,
    is_read: bool,
    is_answered: bool,
    bulk: bool,
    trash: bool,
}

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> DomainError {
    move |e| DomainError::Storage { context, message: e.to_string(), transient: false }
}

/// `<abc@x>` → `abc@x` (küçük harf).
fn norm_id(value: &str) -> String {
    value.trim().trim_matches(|c| c == '<' || c == '>').trim().to_ascii_lowercase()
}

/// `[from, to)` aralığında gelenlerin istatistiği.
///
/// # Errors
/// Aralık geçersizse veya depolama hatası.
pub async fn daily_stats(storage: &Storage, from: i64, to: i64) -> DomainResult<DailyStats> {
    if to <= from || to - from > 31 * 86_400_000 {
        return Err(DomainError::Validation("geçersiz gün aralığı".into()));
    }
    let pool = storage.read().pool();
    let rows = sqlx::query(
        "SELECT m.id, m.account_id, m.message_id_header, m.subject, m.from_name, m.from_address, m.received_at, \
                m.is_read, m.is_answered, (m.list_unsubscribe IS NOT NULL OR lower(COALESCE(m.from_address, '')) LIKE '%noreply%' \
                 OR lower(COALESCE(m.from_address, '')) LIKE '%no-reply%' OR lower(COALESCE(m.from_address, '')) LIKE '%donotreply%' \
                 OR lower(COALESCE(m.from_address, '')) LIKE '%do-not-reply%' OR lower(COALESCE(m.from_address, '')) LIKE 'mailer-daemon@%' \
                 OR lower(COALESCE(m.from_address, '')) LIKE 'postmaster@%') AS bulk, f.role = 'trash' AS trash \
         FROM messages m JOIN folders f ON f.id = m.folder_id JOIN accounts a ON a.id = m.account_id \
         WHERE m.received_at >= ?1 AND m.received_at < ?2 AND m.is_pending_delete = 0 AND m.is_draft = 0 \
           AND f.role NOT IN ('sent', 'drafts', 'outbox', 'junk') \
           AND lower(COALESCE(m.from_address, '')) <> lower(a.email_address) \
         ORDER BY m.received_at DESC",
    )
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(db("günlük istatistik"))?;

    // Aynı iletinin kopyaları birleştirilir.
    let mut merged: Vec<Row1> = Vec::new();
    let mut index: HashMap<(AccountId, String), usize> = HashMap::new();
    for row in rows {
        let id = MessageId::from_uuid(row.try_get::<uuid::Uuid, _>("id").map_err(db("günlük istatistik"))?);
        let account = AccountId::from_uuid(row.try_get::<uuid::Uuid, _>("account_id").map_err(db("günlük istatistik"))?);
        let header: Option<String> = row.try_get("message_id_header").unwrap_or_default();
        let key = header.as_deref().map(norm_id).filter(|k| !k.is_empty()).unwrap_or_else(|| id.to_string());
        let name: Option<String> = row.try_get("from_name").unwrap_or_default();
        let address: Option<String> = row.try_get("from_address").unwrap_or_default();
        let item = Row1 {
            id,
            account,
            key: key.clone(),
            subject: row.try_get("subject").unwrap_or_default(),
            from: name.filter(|n| !n.trim().is_empty()).or(address).unwrap_or_default(),
            received_at: row.try_get("received_at").unwrap_or_default(),
            is_read: row.try_get("is_read").unwrap_or_default(),
            is_answered: row.try_get("is_answered").unwrap_or_default(),
            bulk: row.try_get("bulk").unwrap_or_default(),
            trash: row.try_get("trash").unwrap_or_default(),
        };
        match index.get(&(account, key.clone())) {
            Some(&i) => {
                let Some(existing) = merged.get_mut(i) else { continue };
                existing.is_read |= item.is_read;
                existing.is_answered |= item.is_answered;
                existing.bulk |= item.bulk;
                // Bir kopyası Çöp Kutusu dışında duruyorsa silinmiş sayılmaz.
                existing.trash &= item.trash;
                if existing.trash {
                    existing.id = item.id;
                }
            }
            None => {
                index.insert((account, key), merged.len());
                merged.push(item);
            }
        }
    }

    // Gönderilmiş'teki yanıtların gösterdiği iletiler.
    let replies: Vec<(uuid::Uuid, String)> = sqlx::query_as(
        "SELECT m.account_id, m.in_reply_to FROM messages m JOIN folders f ON f.id = m.folder_id \
         WHERE f.role IN ('sent', 'outbox') AND m.in_reply_to IS NOT NULL AND m.received_at >= ?1",
    )
    .bind(from)
    .fetch_all(pool)
    .await
    .map_err(db("gönderilen yanıtlar"))?;
    let replied: HashSet<(AccountId, String)> = replies
        .into_iter()
        .flat_map(|(account, header)| {
            let account = AccountId::from_uuid(account);
            header.split_whitespace().map(norm_id).filter(|k| !k.is_empty()).map(move |k| (account, k)).collect::<Vec<_>>()
        })
        .collect();

    let mut stats = DailyStats { from, to, ..DailyStats::default() };
    let mut per_account: Vec<DailyCounts> = Vec::new();
    for row in &merged {
        let answered = row.is_answered || replied.contains(&(row.account, row.key.clone()));
        let slot = match per_account.iter().position(|c| c.account_id == Some(row.account)) {
            Some(i) => i,
            None => {
                per_account.push(DailyCounts { account_id: Some(row.account), ..DailyCounts::default() });
                per_account.len() - 1
            }
        };
        for counts in [&mut stats.total].into_iter().chain(per_account.get_mut(slot)) {
            counts.total += 1;
            if row.is_read { counts.read += 1 } else { counts.unread += 1 }
            if row.trash {
                counts.deleted += 1;
            } else if row.bulk {
                counts.bulk += 1;
            } else if answered {
                counts.answered += 1;
            } else {
                counts.unanswered += 1;
            }
        }
        let item = || DailyItem {
            message_id: row.id,
            account_id: row.account,
            subject: row.subject.clone(),
            from: row.from.clone(),
            received_at: row.received_at,
            is_read: row.is_read,
            answered,
        };
        if !row.is_read && !row.trash && stats.unread_items.len() < MAX_ITEMS {
            stats.unread_items.push(item());
        }
        if !row.trash && !row.bulk && !answered && stats.unanswered_items.len() < MAX_ITEMS {
            stats.unanswered_items.push(item());
        }
    }
    stats.accounts = per_account;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::norm_id;

    #[test]
    fn message_ids_are_normalized() {
        assert_eq!(norm_id(" <ABC@x.com> "), "abc@x.com");
        assert_eq!(norm_id("abc@x.com"), "abc@x.com");
    }
}
