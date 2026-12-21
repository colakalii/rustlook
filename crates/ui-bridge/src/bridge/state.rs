//! Reaktif görünüm durumu.
//!
//! İki parça:
//!
//! - [`ViewState`]: seçili hesap/klasör/ileti, görünüm ve takvim aralığı.
//!   UI niyetleri ([`Intent`]) saf bir indirgeyiciden geçer; sonuç
//!   `tokio::sync::watch` ile yayınlanır (Tauri kabuğu ve testler abone olur).
//! - [`invalidations`]: commit sonrası [`SystemEvent`]'i hangi sorguların
//!   yenilenmesi gerektiğine ([`QueryKey`]) çevirir. Olaylar kimlik taşıdığı
//!   için UI yalnız görünür ve etkilenen sorguyu yeniden çalıştırır; olay
//!   kanalı taşarsa ([`QueryKey::All`]) her şey yenilenir, veri kaybolmaz.

use rustlook_core::SystemEvent;
use rustlook_core::ids::{AccountId, AddressBookId, CalendarId, FolderId, MessageId, TaskListId};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// Ana görünüm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    /// Posta.
    #[default]
    Mail,
    /// Takvim.
    Calendar,
    /// Kişiler.
    Contacts,
    /// Görevler.
    Tasks,
}

/// UI durum anlık görüntüsü.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ViewState {
    /// Görünüm.
    pub view: View,
    /// Seçili hesap.
    pub account: Option<AccountId>,
    /// Seçili klasör.
    pub folder: Option<FolderId>,
    /// Seçili ileti(ler) (ilki okuma bölmesinde).
    pub selection: Vec<MessageId>,
    /// Takvim aralığı (UTC ms).
    pub calendar_range: Option<(i64, i64)>,
    /// Arama sorgusu.
    pub search: Option<String>,
    /// Her değişiklikte artar.
    pub revision: u64,
}

/// UI niyeti.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "intent", content = "args", rename_all = "snake_case")]
pub enum Intent {
    /// Görünüm değiştir.
    Show(View),
    /// Hesap seç (klasör ve seçim sıfırlanır).
    SelectAccount(AccountId),
    /// Klasör seç (seçim ve arama sıfırlanır).
    SelectFolder(FolderId),
    /// İleti seç.
    Select(Vec<MessageId>),
    /// Takvim aralığı.
    CalendarRange(i64, i64),
    /// Arama (boş = aramayı kapat).
    Search(String),
}

impl ViewState {
    /// Saf indirgeyici: niyet sonrası yeni durum (değişmediyse aynı revizyon).
    #[must_use]
    pub fn reduce(&self, intent: &Intent) -> Self {
        let mut next = self.clone();
        match intent {
            Intent::Show(view) => next.view = *view,
            Intent::SelectAccount(account) => {
                if next.account != Some(*account) {
                    next.account = Some(*account);
                    next.folder = None;
                    next.selection.clear();
                }
            }
            Intent::SelectFolder(folder) => {
                if next.folder != Some(*folder) {
                    next.folder = Some(*folder);
                    next.selection.clear();
                    next.search = None;
                }
            }
            Intent::Select(ids) => next.selection.clone_from(ids),
            Intent::CalendarRange(from, to) if to > from => next.calendar_range = Some((*from, *to)),
            Intent::CalendarRange(..) => {}
            Intent::Search(query) => next.search = Some(query.trim().to_owned()).filter(|q| !q.is_empty()),
        }
        if next != *self {
            next.revision = self.revision + 1;
        }
        next
    }

    /// Silinen/taşınan iletileri seçimden çıkarır.
    fn drop_selected(&mut self, removed: &[MessageId]) -> bool {
        let before = self.selection.len();
        self.selection.retain(|id| !removed.contains(id));
        before != self.selection.len()
    }
}

/// Yenilenecek sorgu.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "query", content = "id", rename_all = "snake_case")]
pub enum QueryKey {
    /// Hesap listesi.
    Accounts,
    /// Hesabın klasör ağacı (sayaçlar dahil).
    Folders(AccountId),
    /// Klasörün ileti listesi.
    MessageList(FolderId),
    /// Tek ileti (okuma bölmesi).
    Message(MessageId),
    /// Takvim ızgarası.
    Calendar(CalendarId),
    /// Adres defteri (kişiler + gruplar).
    Contacts(AddressBookId),
    /// Görev listesi.
    Tasks(TaskListId),
    /// Notlar.
    Notes,
    /// Hatırlatıcılar.
    Reminders,
    /// Giden kutusu / gönderim durumu.
    Outbox(AccountId),
    /// Her şey (olay kanalı taştı).
    All,
}

/// Olayın etkilediği sorgular.
#[must_use]
pub fn invalidations(event: &SystemEvent) -> Vec<QueryKey> {
    match event {
        SystemEvent::AccountChanged { account_id, .. } => vec![QueryKey::Accounts, QueryKey::Folders(*account_id)],
        SystemEvent::FolderTreeChanged { account_id } => vec![QueryKey::Folders(*account_id)],
        SystemEvent::FolderChanged { folder_id, updated, removed, .. } => {
            let mut keys = vec![QueryKey::MessageList(*folder_id)];
            keys.extend(updated.iter().chain(removed).map(|id| QueryKey::Message(*id)));
            keys
        }
        SystemEvent::MessagesIngested { account_id, .. } => vec![QueryKey::Folders(*account_id)],
        SystemEvent::OutboxChanged { account_id } | SystemEvent::CommandUpdated { account_id, .. } => {
            vec![QueryKey::Outbox(*account_id), QueryKey::Folders(*account_id)]
        }
        SystemEvent::CalendarChanged { calendar_id, .. } => vec![QueryKey::Calendar(*calendar_id)],
        SystemEvent::ContactsChanged { address_book_id } => vec![QueryKey::Contacts(*address_book_id)],
        SystemEvent::TasksChanged { task_list_id } => vec![QueryKey::Tasks(*task_list_id)],
        SystemEvent::NotesChanged { .. } => vec![QueryKey::Notes],
        SystemEvent::RemindersChanged | SystemEvent::ReminderFired { .. } => vec![QueryKey::Reminders],
        // Konuşma toplamları ve arama dizini UI sorgusunu doğrudan etkilemez.
        _ => Vec::new(),
    }
}

/// Yayınlanan görünüm durumu.
#[derive(Debug)]
pub struct StateStore {
    tx: watch::Sender<ViewState>,
}

impl Default for StateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl StateStore {
    /// Boş durum.
    #[must_use]
    pub fn new() -> Self {
        Self { tx: watch::Sender::new(ViewState::default()) }
    }

    /// Abonelik.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<ViewState> {
        self.tx.subscribe()
    }

    /// Anlık durum.
    #[must_use]
    pub fn snapshot(&self) -> ViewState {
        self.tx.borrow().clone()
    }

    /// Niyeti uygular; değiştiyse abonelere duyurur.
    pub fn dispatch(&self, intent: &Intent) -> ViewState {
        self.tx.send_if_modified(|state| {
            let next = state.reduce(intent);
            let changed = next != *state;
            *state = next;
            changed
        });
        self.snapshot()
    }

    /// Commit olayını durumla uzlaştırır (silinen ileti seçimden düşer) ve
    /// yenilenecek sorguları döndürür.
    pub fn observe(&self, event: &SystemEvent) -> Vec<QueryKey> {
        if let SystemEvent::FolderChanged { removed, .. } = event
            && !removed.is_empty()
        {
            self.tx.send_if_modified(|state| {
                let changed = state.drop_selected(removed);
                if changed {
                    state.revision += 1;
                }
                changed
            });
        }
        invalidations(event)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn reducer_resets_dependent_selection() {
        let store = StateStore::new();
        let mut rx = store.subscribe();
        let (account, folder, message) = (AccountId::new(), FolderId::new(), MessageId::new());
        store.dispatch(&Intent::SelectAccount(account));
        store.dispatch(&Intent::SelectFolder(folder));
        store.dispatch(&Intent::Select(vec![message]));
        assert!(rx.has_changed().unwrap());
        let state = rx.borrow_and_update().clone();
        assert_eq!((state.folder, state.selection.len(), state.revision), (Some(folder), 1, 3));
        // Aynı niyet: değişiklik yok, abone uyanmaz.
        store.dispatch(&Intent::Select(vec![message]));
        assert!(!rx.has_changed().unwrap());
        store.dispatch(&Intent::SelectAccount(AccountId::new()));
        let state = store.snapshot();
        assert_eq!((state.folder, state.selection.is_empty()), (None, true));
    }

    #[test]
    fn removed_message_leaves_selection_and_invalidates() {
        let store = StateStore::new();
        let (folder, message) = (FolderId::new(), MessageId::new());
        store.dispatch(&Intent::Select(vec![message]));
        let keys = store.observe(&SystemEvent::FolderChanged { folder_id: folder, inserted: vec![], updated: vec![], removed: vec![message] });
        assert_eq!(keys, vec![QueryKey::MessageList(folder), QueryKey::Message(message)]);
        assert!(store.snapshot().selection.is_empty());
        assert_eq!(serde_json::to_value(QueryKey::MessageList(folder)).unwrap()["query"], "message_list");
    }
}
