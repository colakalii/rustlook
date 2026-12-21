//! Outlook otomatik tamamlama listesini içe aktarma ve alıcı önerisi.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use rustlook_core::SystemEvent;
use rustlook_core::config::StorageConfig;
use rustlook_core::ids::AccountId;
use rustlook_core::model::{AccountKind, AuthKind, NewAccount};
use rustlook_core::ports::{BlobKey, ManualClock, StaticKeyProvider};
use std::sync::Arc;
use storage_sync::Storage;
use tokio::sync::broadcast;
use ui_bridge::app::autocomplete::{import, inspect, suggest};

fn prop_text(out: &mut Vec<u8>, id: u16, text: &str) {
    out.extend_from_slice(&((u32::from(id) << 16) | 0x001F).to_le_bytes());
    out.extend_from_slice(&[0; 12]);
    let mut bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    bytes.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&bytes);
}

fn stream(rows: &[(&str, &str)]) -> Vec<u8> {
    let mut f = Vec::new();
    for v in [0xBAAD_F00D_u32, 0x0A, 0x01, u32::try_from(rows.len()).unwrap()] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    for (name, address) in rows {
        f.extend_from_slice(&3_u32.to_le_bytes());
        prop_text(&mut f, 0x3001, name);
        prop_text(&mut f, 0x3002, "SMTP");
        prop_text(&mut f, 0x3003, address);
    }
    f.extend_from_slice(&[0; 12]);
    f
}

#[tokio::test]
async fn imports_outlook_autocomplete_and_suggests() {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("k", [1; 32], [2; 32]).unwrap()));
    let (events, _) = broadcast::channel::<SystemEvent>(64);
    let (storage, _) =
        Storage::open(StorageConfig::new(dir.path().join("data")), Arc::new(ManualClock::new(1_798_000_000_000)), keys, events)
            .await
            .unwrap();
    let account = AccountId::new();
    storage
        .writer()
        .upsert_account(NewAccount {
            id: account,
            kind: AccountKind::ImapSmtp,
            display_name: "Ben".into(),
            email_address: "ben@ornek.com".into(),
            auth_kind: AuthKind::Password,
            credential_ref: "keyring:x".into(),
            config: serde_json::json!({}),
        })
        .await
        .unwrap();
    let file = dir.path().join("Stream_Autocomplete_0_ABC.dat");
    std::fs::write(&file, stream(&[("Ayşe Yılmaz", "ayse@ornek.com.tr"), ("Burak Demir", "burak@firma.com")])).unwrap();

    assert_eq!(inspect(&file).unwrap().entries, 2);
    assert!(inspect(&dir.path().join("yok.dat")).is_err());
    assert_eq!(import(&storage, account, &file).await.unwrap(), 2);
    // İkinci kez: hepsi zaten kişi → eklenmez.
    assert_eq!(import(&storage, account, &file).await.unwrap(), 0);

    let by_address = suggest(&storage, Some(account), "ays", 8).await.unwrap();
    assert_eq!(by_address.len(), 1);
    assert_eq!(by_address[0].address, "ayse@ornek.com.tr");
    assert_eq!(by_address[0].name.as_deref(), Some("Ayşe Yılmaz"));
    let by_name = suggest(&storage, None, "Demir", 8).await.unwrap();
    assert_eq!(by_name[0].address, "burak@firma.com");
    assert!(suggest(&storage, Some(AccountId::new()), "ays", 8).await.unwrap().is_empty(), "başka hesap");
    assert!(suggest(&storage, Some(account), "50%_", 8).await.unwrap().is_empty());
    storage.shutdown().await.unwrap();
}
