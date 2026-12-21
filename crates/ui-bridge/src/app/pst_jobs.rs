//! Arayüzden başlatılan PST içe aktarma işleri: arka planda çalışır,
//! ilerlemeyi UI olayı olarak yayınlar, iptal edilebilir ve aynı dosyayla
//! yeniden başlatılınca kaldığı yerden sürer.

use crate::bridge::contract::UiEvent;
use rustlook_core::ids::AccountId;
use rustlook_core::{DomainError, DomainResult};
use pim_core::migration::pst::{PstImportOptions, PstImportProgress, PstImporter};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

/// İlerleme / sonuç bildirimi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportProgressView {
    /// İş.
    pub job_id: u64,
    /// Dosya adı.
    pub file_name: String,
    /// İşlenen öğe.
    pub processed: u64,
    /// Bilinen toplam.
    pub known_total: u64,
    /// Bitti mi.
    pub finished: bool,
    /// Hata (bittiyse).
    pub error: Option<String>,
    /// Özet (bittiyse): "1.234 e-posta, 56 toplantı ...".
    pub summary: Option<String>,
}

/// PST işleri.
pub struct PstJobs {
    importer: Arc<PstImporter>,
    ui: broadcast::Sender<UiEvent>,
    next: AtomicU64,
    running: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    cancel: CancellationToken,
}

impl std::fmt::Debug for PstJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PstJobs").finish_non_exhaustive()
    }
}

impl PstJobs {
    /// Yeni iş yöneticisi.
    #[must_use]
    pub fn new(importer: Arc<PstImporter>, ui: broadcast::Sender<UiEvent>, cancel: CancellationToken) -> Self {
        Self { importer, ui, next: AtomicU64::new(1), running: Arc::new(Mutex::new(HashMap::new())), cancel }
    }

    /// İçe aktarmayı başlatır; iş kimliğini döndürür.
    ///
    /// # Errors
    /// Dosya yoksa.
    pub fn start(&self, path: PathBuf, account: AccountId) -> DomainResult<u64> {
        if !path.is_file() {
            return Err(DomainError::Validation(format!("dosya bulunamadı: {}", path.display())));
        }
        let job_id = self.next.fetch_add(1, Ordering::Relaxed);
        let token = self.cancel.child_token();
        self.running.lock().unwrap_or_else(PoisonError::into_inner).insert(job_id, token.clone());
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("PST").to_owned();
        let (importer, ui, running) = (Arc::clone(&self.importer), self.ui.clone(), Arc::clone(&self.running));
        tokio::spawn(async move {
            let last = Mutex::new(Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now));
            let view = |p: PstImportProgress| ImportProgressView {
                job_id,
                file_name: file_name.clone(),
                processed: p.processed,
                known_total: p.known_total,
                finished: false,
                error: None,
                summary: None,
            };
            let progress = |p: PstImportProgress| {
                let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
                if last.elapsed() >= Duration::from_millis(250) {
                    *last = Instant::now();
                    let _ = ui.send(UiEvent::ImportProgress(view(p)));
                }
            };
            let result = importer.import(path, account, &PstImportOptions::default(), progress, &token).await;
            let mut done = view(PstImportProgress::default());
            done.finished = true;
            match result {
                Ok(report) => {
                    done.processed = report.messages + report.events + report.contacts + report.tasks + report.notes;
                    done.known_total = done.processed;
                    done.summary = Some(format!(
                        "{} e-posta, {} takvim öğesi, {} kişi, {} kişi grubu, {} görev, {} not aktarıldı; {} öğe önceden aktarılmıştı, {} uyarı.",
                        report.messages, report.events, report.contacts, report.groups, report.tasks, report.notes, report.already_imported, report.warning_count
                    ));
                }
                Err(DomainError::Cancelled) => done.error = Some("İptal edildi. Aynı dosyayı yeniden seçerseniz kaldığı yerden sürer.".into()),
                Err(error) => done.error = Some(error.to_string()),
            }
            let _ = ui.send(UiEvent::ImportProgress(done));
            running.lock().unwrap_or_else(PoisonError::into_inner).remove(&job_id);
        });
        Ok(job_id)
    }

    /// İşi iptal eder (o ana kadar aktarılanlar kalır).
    pub fn cancel(&self, job_id: u64) -> bool {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).get(&job_id).map(CancellationToken::cancel).is_some()
    }
}
