//! Bileşim kökü: hizmetleri kurar, arka plan işçilerini başlatır ve kapatır.
//!
//! Depolama (SQLCipher anahtarı, blob anahtarları) kabuk tarafından açılır ve
//! [`RuntimeDeps`] ile verilir; böylece çalışma zamanı testlerde geçici bir
//! klasörle, üretimde işletim sistemi kasasıyla aynı şekilde kurulur.
//!
//! Açılışta sırasıyla:
//! 1. Arama dizini doğrulanır (`Indexer::verify`: eksik/bozuk dizin yeniden
//!    kurulur) ve indeksleyici başlar.
//! 2. Gelen posta kuralları ve kural yan etkileri (iletme, otomatik yanıt,
//!    bildirim, kopyalama) bağlanır.
//! 3. Hatırlatıcı daemon'u ve zamanlanmış yedek başlar.
//! 4. Depo olayları UI olaylarına çevrilir ([`UiEvent`]).
//!
//! Kapatma: iptal belirteci tüm işçileri durdurur, sonra depolama kapanır.

use crate::app::accounts::AccountManager;
use crate::app::pst_jobs::PstJobs;
use crate::app::rules_admin::RuleAdmin;
use crate::app::send::UserMailer;
use pim_core::migration::pst::PstImporter;
use crate::app::freebusy::AvailabilityLookup;
use crate::app::itip::ItipSender;
use crate::app::outbox::Outbox;
use crate::app::rule_effects::{Notification, Notifier, RuleEffects};
use crate::bridge::contract::UiEvent;
use crate::bridge::shortcuts::ShortcutEngine;
use crate::bridge::state::StateStore;
use rustlook_core::ports::{Clock, KeyProvider};
use rustlook_core::secret::SecretStore;
use rustlook_core::{DomainResult, SystemEvent};
use pim_core::calendar::{CalendarConfig, CalendarService};
use pim_core::groups::ContactGroupService;
use pim_core::itip::ItipService;
use pim_core::reminders::{ReminderDaemon, ReminderDaemonConfig};
use rules_engine::RuleRunner;
use search_engine::SearchEngine;
use search_engine::indexer::{Indexer, IndexerConfig};
use std::sync::{Arc, Mutex};
use storage_sync::backup::schedule::BackupScheduler;
use storage_sync::{RuleDispatcher, Storage};
use tokio::sync::{Notify, broadcast, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// UI olay kanalının kapasitesi (taşarsa UI [`UiEvent::Resync`] alır).
const UI_EVENT_CAPACITY: usize = 1024;
/// Kural yan etkisi kuyruğu.
const EFFECT_QUEUE: usize = 256;
/// Yedek parolasının kasa servis adı.
/// Keyring service name. Kept from the project's former working name because existing
/// installs store their database key and passwords under it; do not rename.
pub const SECRET_SERVICE: &str = "outlookrust";

/// Kabuğun sağladığı bağımlılıklar.
pub struct RuntimeDeps {
    /// Açılmış depolama.
    pub storage: Arc<Storage>,
    /// Depolamanın olay kanalı (`Storage::open`'a verilen).
    pub events: broadcast::Sender<SystemEvent>,
    /// Saat.
    pub clock: Arc<dyn Clock>,
    /// Blob anahtarları (yedek için).
    pub keys: Arc<dyn KeyProvider>,
    /// İşletim sistemi kasası (yedek parolası).
    pub secrets: Arc<dyn SecretStore>,
    /// Arama motoru (yoksa arama kapalı).
    pub search: Option<Arc<SearchEngine>>,
}

impl std::fmt::Debug for RuntimeDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeDeps").field("search", &self.search.is_some()).finish_non_exhaustive()
    }
}

/// UI olay kanalına bildirim yazan gösterici.
struct ChannelNotifier(broadcast::Sender<UiEvent>);

impl Notifier for ChannelNotifier {
    fn notify(&self, n: Notification) {
        // Dinleyen yoksa bildirim düşer; kalıcı veri değildir.
        let _ = self.0.send(UiEvent::Notification { message_id: n.message_id, title: n.title, body: n.body });
    }
}

/// Çalışan uygulama.
pub struct AppRuntime {
    pub(crate) storage: Arc<Storage>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) outbox: Arc<Outbox>,
    pub(crate) calendar: CalendarService,
    pub(crate) itip: ItipSender,
    pub(crate) availability: Arc<AvailabilityLookup>,
    pub(crate) groups: ContactGroupService,
    pub(crate) follow_ups: pim_core::follow_up::FollowUpService,
    pub(crate) backups: Arc<BackupScheduler>,
    pub(crate) search: Option<Arc<SearchEngine>>,
    pub(crate) shortcuts: Mutex<ShortcutEngine>,
    pub(crate) accounts: Arc<AccountManager>,
    pub(crate) mailer: UserMailer,
    pub(crate) rules: RuleAdmin,
    pub(crate) pst: PstJobs,
    pub(crate) state: StateStore,
    ui_events: broadcast::Sender<UiEvent>,
    cancel: CancellationToken,
    tasks: Mutex<JoinSet<()>>,
}

impl std::fmt::Debug for AppRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppRuntime").finish_non_exhaustive()
    }
}

impl AppRuntime {
    /// Hizmetleri kurar ve arka plan işçilerini başlatır.
    ///
    /// # Errors
    /// Arama dizini doğrulaması veya depolama hatası.
    pub async fn start(deps: RuntimeDeps) -> DomainResult<Self> {
        let RuntimeDeps { storage, events, clock, keys, secrets, search } = deps;
        let cancel = CancellationToken::new();
        let mut tasks = JoinSet::new();
        let (ui_events, _) = broadcast::channel(UI_EVENT_CAPACITY);

        // 1. Arama: doğrula (Faz 5 şartı), sonra indeksle.
        if let Some(engine) = &search {
            let accounts: Vec<_> = storage.read().accounts().await?.into_iter().map(|a| a.id).collect();
            let indexer = Indexer::new(Arc::clone(engine), Arc::clone(&storage) as Arc<dyn search_engine::ports::SearchSource>, IndexerConfig::default());
            let rebuilt = indexer.verify(&accounts).await?;
            tracing::info!(rebuilt, "arama dizini doğrulandı");
            let wake = Arc::new(Notify::new());
            wake.notify_one();
            tasks.spawn(search_engine::storage_adapter::wake_on_events(events.subscribe(), Arc::clone(&wake), Arc::new(Notify::new()), cancel.clone()));
            tasks.spawn(indexer.run(wake, cancel.clone()));
        }

        // 2. Kurallar + yan etkiler.
        let outbox = Arc::new(Outbox::new(Arc::clone(&storage), Arc::clone(&clock)));
        let (effects_tx, effects_rx) = mpsc::channel(EFFECT_QUEUE);
        let runner = Arc::new(RuleRunner::new(Arc::clone(&storage) as Arc<dyn rules_engine::RuleStore>));
        let rules = RuleAdmin::new(Arc::clone(&storage), Arc::clone(&runner));
        let dispatcher = RuleDispatcher::new(Arc::clone(&storage), runner, Some(effects_tx));
        tasks.spawn(dispatcher.run(events.subscribe(), cancel.clone()));
        let notifier: Arc<dyn Notifier> = Arc::new(ChannelNotifier(ui_events.clone()));
        let effects = RuleEffects::new(Arc::clone(&storage), Arc::clone(&outbox), notifier, Arc::clone(&clock));
        tasks.spawn(effects.run(effects_rx, cancel.clone()));

        // 3. Hatırlatıcılar ve zamanlanmış yedek.
        let reminders = ReminderDaemon::new(Arc::clone(&storage), Arc::clone(&clock), events.clone(), ReminderDaemonConfig::default());
        tasks.spawn(reminders.run(events.subscribe(), cancel.clone()));
        let backups = BackupScheduler::new(Arc::clone(&storage), keys, Arc::clone(&secrets), Arc::clone(&clock), SECRET_SERVICE);
        let backups = Arc::new(backups);
        tasks.spawn(Arc::clone(&backups).run(cancel.clone()));

        // 4. Depo olayları → UI olayları.
        tasks.spawn(forward_events(events.subscribe(), ui_events.clone(), cancel.clone()));

        let calendar = CalendarService::new(Arc::clone(&storage), Arc::clone(&clock), CalendarConfig::default());
        let itip = ItipSender::new(Arc::clone(&storage), ItipService::new(calendar.clone()), Arc::clone(&outbox), Arc::clone(&clock));

        // 5. Hesap işçileri (açılışı bekletmemek için arka planda başlar).
        let accounts = Arc::new(AccountManager::new(
            Arc::clone(&storage),
            Arc::clone(&clock),
            secrets,
            Arc::clone(&outbox),
            ui_events.clone(),
            cancel.clone(),
        ));
        {
            let accounts = Arc::clone(&accounts);
            tasks.spawn(async move {
                if let Err(error) = accounts.start_all().await {
                    tracing::warn!(%error, "hesap işçileri başlatılamadı");
                }
            });
        }
        // 6. Eski sürümlerde "�" ile kaydedilmiş önizlemeleri onar (arka planda).
        {
            let storage = Arc::clone(&storage);
            let now = clock.now_ms();
            let stop = cancel.clone();
            tasks.spawn(async move {
                tokio::select! {
                    () = stop.cancelled() => {}
                    result = crate::app::repair::repair_broken_snippets(storage, now) => match result {
                        Ok(0) => {}
                        Ok(fixed) => tracing::info!(fixed, "bozuk önizlemeler onarıldı"),
                        Err(error) => tracing::warn!(%error, "önizleme onarımı"),
                    },
                }
            });
        }
        let importer = Arc::new(PstImporter::new(Arc::clone(&storage), calendar.clone(), Arc::clone(&clock)));
        let pst = PstJobs::new(importer, ui_events.clone(), cancel.clone());
        let mailer = UserMailer::new(Arc::clone(&storage), Arc::clone(&outbox), Arc::clone(&clock));
        Ok(Self {
            accounts,
            mailer,
            rules,
            pst,
            groups: ContactGroupService::new(Arc::clone(&storage)),
            follow_ups: pim_core::follow_up::FollowUpService::new(Arc::clone(&storage), Arc::clone(&clock)),
            availability: Arc::new(AvailabilityLookup::new(Arc::clone(&storage))),
            storage,
            clock,
            outbox,
            calendar,
            itip,
            backups,
            search,
            shortcuts: Mutex::new(ShortcutEngine::with_defaults()),
            state: StateStore::new(),
            ui_events,
            cancel,
            tasks: Mutex::new(tasks),
        })
    }

    /// UI olaylarına abone olur.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<UiEvent> {
        self.ui_events.subscribe()
    }

    /// Görünüm durumu.
    #[must_use]
    pub const fn state(&self) -> &StateStore {
        &self.state
    }

    /// Giden kutusu (hesap işçileri tetikleyicilerini buraya kaydeder).
    #[must_use]
    pub fn outbox(&self) -> &Arc<Outbox> {
        &self.outbox
    }

    /// Hesap yöneticisi.
    #[must_use]
    pub fn accounts(&self) -> &Arc<AccountManager> {
        &self.accounts
    }

    /// Uzak uygunluk kaydı (Graph/EWS hesapları için).
    #[must_use]
    pub fn availability(&self) -> &Arc<AvailabilityLookup> {
        &self.availability
    }

    /// İşçileri durdurur ve depolamayı kapatır.
    ///
    /// # Errors
    /// Depolama kapanış hatası.
    pub async fn shutdown(&self) -> DomainResult<()> {
        self.accounts.stop_all().await;
        self.cancel.cancel();
        let mut tasks = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        while tasks.join_next().await.is_some() {}
        self.storage.shutdown().await
    }
}

impl Drop for AppRuntime {
    /// [`AppRuntime::shutdown`] çağrılmadan bırakılırsa en azından işçilere
    /// dur sinyali verilir. Düzgün kapanış (yazıcı kuyruğunun boşaltılması,
    /// bağlantıların kapanması) için kabuk çıkışta `shutdown`'ı beklemelidir.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Depo olaylarını UI kanalına aktarır; kaçırılan olaylar `Resync` olur.
async fn forward_events(mut events: broadcast::Receiver<SystemEvent>, ui: broadcast::Sender<UiEvent>, cancel: CancellationToken) {
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            event = events.recv() => event,
        };
        match event {
            Ok(event) => {
                let _ = ui.send(UiEvent::Changed(event));
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let _ = ui.send(UiEvent::Resync);
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}
