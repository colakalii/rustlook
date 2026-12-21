//! Olay veri yolu mesajları.
//!
//! [`SystemEvent`]'ler yalnızca veritabanı işlemi commit edildikten **sonra**
//! `tokio::sync::broadcast` ile yayınlanır. Olaylar yük değil kimlik taşır;
//! aboneler güncel veriyi okuma havuzundan çeker. Bu yüzden `Lagged` alan bir
//! abone veri kaybetmez, yalnızca yeniden sorgulaması gerekir.

use crate::ids::{
    AccountId, AddressBookId, CalendarId, CommandId, EventId, FolderId, MessageId, ReminderId, TaskListId, ThreadId,
};
use crate::model::pim::ReminderTarget;
use crate::model::queue::CommandState;

/// Commit edilmiş bir değişikliği duyuran olay.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SystemEvent {
    /// Hesap eklendi, güncellendi veya silindi.
    AccountChanged {
        /// Hesap.
        account_id: AccountId,
        /// Silindi mi.
        removed: bool,
    },
    /// Hesabın klasör ağacı değişti.
    FolderTreeChanged {
        /// Hesap.
        account_id: AccountId,
    },
    /// Bir klasörün içeriği değişti.
    FolderChanged {
        /// Klasör.
        folder_id: FolderId,
        /// Eklenen e-postalar.
        inserted: Vec<MessageId>,
        /// Güncellenen e-postalar.
        updated: Vec<MessageId>,
        /// Klasörden çıkan e-postalar.
        removed: Vec<MessageId>,
    },
    /// Yeni e-postalar kalıcı hale geldi (kural motoru ve arama bunu dinler).
    MessagesIngested {
        /// Hesap.
        account_id: AccountId,
        /// Yeni e-postalar.
        message_ids: Vec<MessageId>,
    },
    /// Konuşmanın toplu alanları değişti.
    ThreadChanged {
        /// Konuşma.
        thread_id: ThreadId,
    },
    /// Çevrimdışı kuyruğa komut eklendi veya kuyruk durumu değişti.
    OutboxChanged {
        /// Hesap.
        account_id: AccountId,
    },
    /// Bir komut son durumuna ulaştı veya yeniden planlandı.
    CommandUpdated {
        /// Komut.
        command_id: CommandId,
        /// Hesap.
        account_id: AccountId,
        /// Yeni durum.
        state: CommandState,
        /// Yerel değişiklik geri alındı mı.
        rolled_back: bool,
    },
    /// Takvim içeriği değişti (etkinlik eklendi, güncellendi, silindi veya
    /// oluşum önbelleği yeniden yazıldı).
    CalendarChanged {
        /// Takvim.
        calendar_id: CalendarId,
        /// Etkilenen etkinlikler.
        event_ids: Vec<EventId>,
    },
    /// Adres defteri değişti.
    ContactsChanged {
        /// Adres defteri.
        address_book_id: AddressBookId,
    },
    /// Görev listesi değişti.
    TasksChanged {
        /// Liste.
        task_list_id: TaskListId,
    },
    /// Notlar değişti.
    NotesChanged {
        /// Hesap (`None` = yerel notlar).
        account_id: Option<AccountId>,
    },
    /// Hatırlatıcılar değişti (daemon bir sonraki tetiklemeyi yeniden hesaplar).
    RemindersChanged,
    /// Bir hatırlatıcı çaldı (arayüz bildirim gösterir).
    ReminderFired {
        /// Hatırlatıcı.
        reminder_id: ReminderId,
        /// Bağlı öğe.
        target: ReminderTarget,
        /// İlgili oluşumun/son tarihin başlangıcı (UTC ms).
        occurrence_start: Option<i64>,
    },
    /// İndekslenmeyi bekleyen arama belgeleri var.
    SearchDocumentsDirty {
        /// Hesap (`None` = yerel notlar).
        account_id: Option<AccountId>,
    },
}
