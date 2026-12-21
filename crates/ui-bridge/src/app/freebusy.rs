//! Toplantı planlama için birleşik uygunluk: kendi hesaplarımız yerel
//! takvimden, diğer katılımcılar hesabın sunucusundan (Graph `getSchedule`,
//! EWS `GetUserAvailability`). Sunucusu uygunluk sunmayan hesaplarda (IMAP,
//! POP3) dış katılımcılar "bilinmiyor" döner.

use mail_protocols::availability::{AvailabilityService, BusyStatus};
use rustlook_core::DomainResult;
use rustlook_core::ids::AccountId;
use rustlook_core::model::ShowAs;
use pim_core::freebusy::{local_busy, merge_busy};
use pim_core::ical::BusyPeriod;
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use storage_sync::Storage;

/// Katılımcının uygunluğu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttendeeBusy {
    /// Adres.
    pub address: String,
    /// Birleştirilmiş dolu dönemler.
    pub busy: Vec<BusyPeriod>,
    /// Bilgi alınamadıysa nedeni.
    pub unknown: Option<String>,
}

/// Uygunluk arayıcı.
pub struct AvailabilityLookup {
    storage: Arc<Storage>,
    remotes: RwLock<HashMap<AccountId, Arc<dyn AvailabilityService>>>,
}

impl std::fmt::Debug for AvailabilityLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AvailabilityLookup").finish_non_exhaustive()
    }
}

fn show_as(status: BusyStatus) -> ShowAs {
    match status {
        BusyStatus::Free => ShowAs::Free,
        BusyStatus::Tentative => ShowAs::Tentative,
        BusyStatus::OutOfOffice => ShowAs::OutOfOffice,
        BusyStatus::WorkingElsewhere => ShowAs::WorkingElsewhere,
        BusyStatus::Busy | BusyStatus::Unknown => ShowAs::Busy,
    }
}

impl AvailabilityLookup {
    /// Yeni arayıcı.
    #[must_use]
    pub fn new(storage: Arc<Storage>) -> Self {
        Self { storage, remotes: RwLock::new(HashMap::new()) }
    }

    /// Hesabın uzak uygunluk servisini kaydeder.
    pub fn register(&self, account: AccountId, service: Arc<dyn AvailabilityService>) {
        self.remotes.write().unwrap_or_else(PoisonError::into_inner).insert(account, service);
    }

    /// `account` adına katılımcıların `[from, to)` uygunluğu (girdi sırasıyla).
    ///
    /// # Errors
    /// Aralık geçersizse veya depolama hatası. Uzak servis hatası kişilere
    /// "bilinmiyor" olarak yazılır.
    pub async fn lookup(&self, account: AccountId, attendees: &[String], from: i64, to: i64) -> DomainResult<Vec<AttendeeBusy>> {
        let own: HashMap<String, AccountId> =
            self.storage.read().accounts().await?.into_iter().map(|a| (a.email_address.to_lowercase(), a.id)).collect();
        let mut results: Vec<Option<AttendeeBusy>> = vec![None; attendees.len()];
        let mut remote_queries = Vec::new();
        for (index, address) in attendees.iter().enumerate() {
            if let Some(id) = own.get(&address.trim().to_lowercase()) {
                let busy = local_busy(&self.storage, *id, from, to).await?;
                if let Some(slot) = results.get_mut(index) {
                    *slot = Some(AttendeeBusy { address: address.clone(), busy, unknown: None });
                }
            } else {
                remote_queries.push((index, address.clone()));
            }
        }
        if !remote_queries.is_empty() {
            let service = self.remotes.read().unwrap_or_else(PoisonError::into_inner).get(&account).cloned();
            let addresses: Vec<String> = remote_queries.iter().map(|(_, a)| a.clone()).collect();
            let answers = match &service {
                Some(service) => service.availability(&addresses, from, to).await.map_err(|e| e.to_string()),
                None => Err("bu hesap türü uzak uygunluk sunmuyor".to_owned()),
            };
            for (position, (index, address)) in remote_queries.into_iter().enumerate() {
                let entry = match &answers {
                    Ok(list) => match list.get(position) {
                        Some(answer) => {
                            let periods: Vec<BusyPeriod> = answer
                                .busy
                                .iter()
                                .map(|w| BusyPeriod { start: w.start_ms.max(from), end: w.end_ms.min(to), show_as: show_as(w.status) })
                                .filter(|p| p.end > p.start)
                                .collect();
                            AttendeeBusy { address, busy: merge_busy(&periods), unknown: answer.error.clone() }
                        }
                        None => AttendeeBusy { address, busy: Vec::new(), unknown: Some("yanıtta yok".into()) },
                    },
                    Err(reason) => AttendeeBusy { address, busy: Vec::new(), unknown: Some(reason.clone()) },
                };
                if let Some(slot) = results.get_mut(index) {
                    *slot = Some(entry);
                }
            }
        }
        Ok(results.into_iter().flatten().collect())
    }
}

/// Bir hesap adına [`pim_core::freebusy::FreeBusyProvider`] (boş zaman bulucu için).
#[derive(Debug, Clone)]
pub struct AccountFreeBusy {
    lookup: Arc<AvailabilityLookup>,
    account: AccountId,
}

impl AccountFreeBusy {
    /// Yeni sağlayıcı.
    #[must_use]
    pub const fn new(lookup: Arc<AvailabilityLookup>, account: AccountId) -> Self {
        Self { lookup, account }
    }
}

#[async_trait::async_trait]
impl pim_core::freebusy::FreeBusyProvider for AccountFreeBusy {
    async fn busy(&self, addresses: &[String], from: i64, to: i64) -> DomainResult<HashMap<String, Vec<BusyPeriod>>> {
        Ok(self
            .lookup
            .lookup(self.account, addresses, from, to)
            .await?
            .into_iter()
            .filter(|a| a.unknown.is_none())
            .map(|a| (a.address.trim().to_lowercase(), a.busy))
            .collect())
    }
}
