//! Sunucu klasör ağacını yerel klasörlere eşleme (Graph ve EWS ortak).

use rustlook_core::DomainResult;
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{FolderRole, NewFolder};
use rustlook_core::ports::MailSyncStore;
use std::collections::HashMap;

/// Sunucudan gelen tek klasör.
#[derive(Debug, Clone, Copy)]
pub struct RemoteFolder<'a> {
    /// Sunucu kimliği.
    pub id: &'a str,
    /// Üst klasörün sunucu kimliği.
    pub parent_id: Option<&'a str>,
    /// Görünen ad.
    pub name: &'a str,
}

/// Klasörleri, üstler alttan önce oluşacak şekilde ekler veya günceller.
/// Sayfa içinde üst klasör alttan sonra gelebilir; ilerleme durunca (döngü
/// veya listede olmayan üst) kalanlar köke yerleştirilir.
///
/// # Errors
/// Depolama hatası.
pub async fn apply_remote_folders(
    store: &dyn MailSyncStore,
    account_id: AccountId,
    folders: &[RemoteFolder<'_>],
    roles: &HashMap<String, FolderRole>,
) -> DomainResult<()> {
    let mut local: HashMap<String, FolderId> = store
        .sync_folders(account_id)
        .await?
        .into_iter()
        .filter_map(|f| f.remote_id.map(|r| (r, f.id)))
        .collect();
    let mut pending: Vec<&RemoteFolder<'_>> = folders.iter().collect();
    let mut stalled = false;
    while !pending.is_empty() {
        let before = pending.len();
        let mut deferred = Vec::new();
        for folder in pending {
            let parent_pending = folder
                .parent_id
                .is_some_and(|p| !local.contains_key(p) && folders.iter().any(|f| f.id == p));
            if parent_pending && !stalled {
                deferred.push(folder);
                continue;
            }
            let id = local.get(folder.id).copied().unwrap_or_else(FolderId::new);
            store
                .upsert_folder(NewFolder {
                    id,
                    account_id,
                    parent_id: folder.parent_id.and_then(|p| local.get(p).copied()),
                    remote_id: Some(folder.id.to_owned()),
                    name: folder.name.to_owned(),
                    role: roles.get(folder.id).copied().unwrap_or(FolderRole::Custom),
                })
                .await?;
            local.insert(folder.id.to_owned(), id);
        }
        stalled = deferred.len() == before;
        pending = deferred;
    }
    Ok(())
}
