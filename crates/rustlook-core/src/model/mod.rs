//! Domain modelleri.
//!
//! Enum'ların metin gösterimi (`as_str`) veritabanındaki `CHECK` kısıtlarıyla
//! birebir aynıdır; `storage-sync` testleri her değeri şemaya yazarak bunu doğrular.

pub mod account;
pub mod backup;
pub mod blob;
pub mod folder;
pub mod import;
pub mod mail;
pub mod pim;
pub mod queue;
pub mod sync;

pub use account::{AccountKind, AccountSyncState, AuthKind, NewAccount};
pub use backup::{BackupRunStatus, BackupSchedule};
pub use blob::{BlobHash, BlobRef};
pub use folder::{FolderRole, NewFolder};
pub use import::{ImportItemKind, ImportRun, ImportRunState, ImportSourceKind, ImportedItem};
pub use mail::{
    BodyState, EmailAddress, FlagChange, Importance, MessageFlags, MessageSummary, NewAttachment,
    NewMessage, RecipientKind, normalize_subject,
};
pub use pim::{
    AttendeeRole, AttendeeStatus, ContactEmail, ContactGroup, ContactGroupMember, ContactPhone, ContactRecord, EventAttendee, EventInstance, EventRecord,
    EventStatus, EventVisibility, MyResponse, NewAddressBook, NewCalendar, NewTaskList, NoteFormat, NoteRecord,
    ReminderRecord, ReminderState, ReminderTarget, ReminderTrigger, ShowAs, TaskPriority, TaskRecord, TaskStatus,
};
pub use queue::{
    AppendPayload, CommandResult, CommandState, DsnRequest, LeasedCommand, MovePayload, MoveRollback, NewCommand, OpKind,
    SendPayload, SetFlagsPayload, SetFlagsRollback, TargetKind,
};
pub use sync::{
    CursorKind, FolderSyncState, Pop3Seen, RemoteFlagUpdate, RemoteItemUpdate, RemoteLocation, SyncFolder,
};
