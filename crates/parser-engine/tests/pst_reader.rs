//! Gerçek PST dosyalarıyla okuyucu testleri.
//!
//! - `Empty.pst`: `outlook-pst` örneği (Unicode, boş).
//! - `dist-list.pst`: java-libpst test verisi (kişi ve dağıtım listesi).

use rustlook_core::DomainResult;
use parser_engine::pst::convert::{self, PstKind};
use parser_engine::pst::{PstEvent, PstReadOptions, read_pst};
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pst").join(name)
}

async fn collect(name: &str) -> DomainResult<(Vec<PstEvent>, parser_engine::pst::PstSummary)> {
    let (mut rx, handle) = read_pst(fixture(name), PstReadOptions::default());
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    let summary = tokio::task::spawn_blocking(move || handle.join())
        .await
        .map_err(|e| rustlook_core::DomainError::Validation(e.to_string()))?
        .map_err(|_| rustlook_core::DomainError::Validation("okuyucu çöktü".into()))??;
    Ok((events, summary))
}

#[tokio::test]
async fn empty_pst_lists_default_folders() -> DomainResult<()> {
    let (events, summary) = collect("Empty.pst").await?;
    assert!(summary.unicode);
    assert_eq!(summary.items, 0);
    let Some(PstEvent::Store(store)) = events.first() else { panic!("ilk olay depo olmalı: {events:?}") };
    assert!(!store.fingerprint.is_empty());
    let folders: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            PstEvent::Folder(f) => Some(format!("{}|{:?}", f.name, f.container_class)),
            _ => None,
        })
        .collect();
    assert!(folders.iter().any(|f| f.starts_with("Deleted Items")), "{folders:?}");
    Ok(())
}

#[tokio::test]
async fn dist_list_pst_items_convert() -> DomainResult<()> {
    let (events, summary) = collect("dist-list.pst").await?;
    assert_eq!((summary.folders, summary.items), (12, 3));
    let items: Vec<&parser_engine::pst::PstItem> = events
        .iter()
        .filter_map(|e| match e {
            PstEvent::Item(item) => Some(item.as_ref()),
            _ => None,
        })
        .collect();
    let kinds: Vec<PstKind> = items.iter().map(|i| convert::kind(&i.props)).collect();
    assert_eq!(kinds, vec![PstKind::Appointment, PstKind::Contact, PstKind::DistributionList]);

    // Haftalık (Salı) seri: bir oluşum silinmiş, iki oluşum taşınmış.
    let appointment = items.first().and_then(|i| convert::appointment(i, 1254, "yedek"));
    let Some(a) = appointment else { panic!("randevu dönüştürülemedi") };
    assert_eq!(a.subject, "Test appointment");
    assert_eq!(a.timezone.as_deref(), Some("Pacific Standard Time"));
    assert_eq!(a.start_utc, 1_470_150_000_000); // 2016-08-02 08:00 PDT
    assert_eq!(a.reminder_minutes, Some(15));
    let Some(r) = a.recurrence else { panic!("tekrar yok") };
    assert_eq!(r.rrule, "FREQ=WEEKLY;BYDAY=TU;WKST=SU");
    assert_eq!(r.deleted.iter().map(ToString::to_string).collect::<Vec<_>>(), vec!["2016-08-09 08:00:00"]);
    assert_eq!(r.exceptions.len(), 2);

    let contact = items.get(1).map(|i| convert::contact(i, 1254));
    let Some(c) = contact else { panic!("kişi yok") };
    assert_eq!(c.record.display_name, "contact name 1");
    assert_eq!(c.record.emails.first().map(|e| e.address.as_str()), Some("contact1@rjohnson.id.au"));
    // Alt düğümü olmayan dağıtım listesi içerik tablosu özetinden gelir.
    assert_eq!(items.get(2).and_then(|i| i.props.text(0x0037)), Some("test dist list"));
    let warnings = events.iter().filter(|e| matches!(e, PstEvent::Warning(_))).count();
    assert_eq!(u64::try_from(warnings).unwrap_or(0), summary.warnings);
    Ok(())
}

#[tokio::test]
async fn ost_and_non_pst_files_get_clear_errors() {
    // java-libpst `example-2013.ost` dosyasının ilk 4 KB'ı.
    let ost = collect("ost-2013-header.ost").await;
    assert!(matches!(&ost, Err(e) if e.to_string().contains("OST")), "{ost:?}");
    let not_pst = collect("../../../Cargo.toml").await;
    assert!(matches!(&not_pst, Err(e) if e.to_string().contains("değil")), "{not_pst:?}");
}
