//! Çevrimdışı komut kuyruğu: kiralama kuralları, geri çekilme, geri alma, bağımlı iptali.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{Harness, T0, message};
use rustlook_core::DomainError;
use rustlook_core::ids::AccountId;
use rustlook_core::model::{CommandResult, CommandState, FlagChange, FolderRole, NewCommand, OpKind, TargetKind};

fn command(account_id: AccountId, target: uuid::Uuid, depends_on: Option<rustlook_core::ids::CommandId>) -> NewCommand {
    NewCommand {
        account_id,
        op_kind: OpKind::CreateFolder,
        target_kind: TargetKind::Folder,
        target_id: target,
        payload: serde_json::json!({ "name": "x" }),
        rollback: None,
        idempotency_key: None,
        coalesce_key: None,
        depends_on,
        base_revision: None,
    }
}

#[tokio::test]
async fn lease_respects_fifo_and_dependencies() {
    let h = Harness::new().await;
    let account = h.account().await;
    let w = h.storage.writer();
    let target = uuid::Uuid::now_v7();
    let first = w.enqueue_command(command(account, target, None)).await.unwrap();
    let _same_target = w.enqueue_command(command(account, target, None)).await.unwrap();
    let dependent = w.enqueue_command(command(account, uuid::Uuid::now_v7(), Some(first))).await.unwrap();

    let leased = w.lease_commands(account, "worker-1", 10).await.unwrap();
    assert_eq!(leased.iter().map(|c| c.id).collect::<Vec<_>>(), vec![first]);
    assert_eq!(leased[0].attempt, 1);
    assert!(w.lease_commands(account, "worker-1", 10).await.unwrap().is_empty());

    let state = w
        .complete_command(first, "worker-1", CommandResult::Succeeded { new_remote_uid: None, new_remote_id: None })
        .await
        .unwrap();
    assert_eq!(state, CommandState::Succeeded);
    let mut next: Vec<_> = w.lease_commands(account, "worker-1", 10).await.unwrap().into_iter().map(|c| c.id).collect();
    next.sort();
    assert_eq!(next.len(), 2);
    assert!(next.contains(&dependent));
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn transient_failure_backs_off_then_retries() {
    let h = Harness::new().await;
    let account = h.account().await;
    let w = h.storage.writer();
    let id = w.enqueue_command(command(account, uuid::Uuid::now_v7(), None)).await.unwrap();
    w.lease_commands(account, "w", 1).await.unwrap();
    let state = w
        .complete_command(id, "w", CommandResult::TransientFailure { error: "ağ".into() })
        .await
        .unwrap();
    assert_eq!(state, CommandState::Failed);
    assert!(w.lease_commands(account, "w", 1).await.unwrap().is_empty(), "geri çekilme süresi dolmadı");

    h.clock.advance(16 * 60 * 1000);
    let again = w.lease_commands(account, "w", 1).await.unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].attempt, 2);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn permanent_failure_rolls_back_and_cancels_dependents() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let w = h.storage.writer();
    let msg = w.ingest_messages(account, inbox, vec![message(1, T0, "r@x")]).await.unwrap()[0];
    w.set_flags(vec![msg], FlagChange { read: Some(true), ..FlagChange::default() }).await.unwrap();
    let leased = w.lease_commands(account, "w", 10).await.unwrap();
    assert_eq!(leased.len(), 1);
    let flags_cmd = leased[0].id;
    let dependent = w.enqueue_command(command(account, uuid::Uuid::now_v7(), Some(flags_cmd))).await.unwrap();
    let grandchild = w.enqueue_command(command(account, uuid::Uuid::now_v7(), Some(dependent))).await.unwrap();

    let mut events = h.events.subscribe();
    let state = w
        .complete_command(flags_cmd, "w", CommandResult::PermanentFailure { error: "reddedildi".into() })
        .await
        .unwrap();
    assert_eq!(state, CommandState::Dead);
    assert!(!h.storage.read().message_summary(msg).await.unwrap().flags.read, "yerel değişiklik geri alınmalı");
    assert_eq!(h.storage.read().command_state(dependent).await.unwrap(), CommandState::Cancelled);
    assert_eq!(h.storage.read().command_state(grandchild).await.unwrap(), CommandState::Cancelled);

    let mut rolled_back = false;
    while let Ok(event) = events.try_recv() {
        if let rustlook_core::SystemEvent::CommandUpdated { command_id, rolled_back: rb, .. } = event {
            rolled_back |= command_id == flags_cmd && rb;
        }
    }
    assert!(rolled_back);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_or_foreign_completion_is_conflict() {
    let h = Harness::new().await;
    let account = h.account().await;
    let w = h.storage.writer();
    let id = w.enqueue_command(command(account, uuid::Uuid::now_v7(), None)).await.unwrap();
    w.lease_commands(account, "w1", 1).await.unwrap();

    let foreign = w.complete_command(id, "w2", CommandResult::Succeeded { new_remote_uid: None, new_remote_id: None }).await;
    assert!(matches!(foreign, Err(DomainError::Conflict(_))));

    // Kira dolar, başka işçi alır; eski işçinin geç yanıtı reddedilir.
    h.clock.advance(61_000);
    assert_eq!(w.release_expired_leases().await.unwrap(), 1);
    assert_eq!(w.lease_commands(account, "w2", 1).await.unwrap().len(), 1);
    let stale = w.complete_command(id, "w1", CommandResult::Succeeded { new_remote_uid: None, new_remote_id: None }).await;
    assert!(matches!(stale, Err(DomainError::Conflict(_))));
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn move_success_sets_new_uid() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let archive = h.folder(account, "Arşiv", FolderRole::Archive).await;
    let w = h.storage.writer();
    let msg = w.ingest_messages(account, inbox, vec![message(5, T0, "u@x")]).await.unwrap()[0];
    w.move_messages(vec![msg], archive).await.unwrap();
    let leased = w.lease_commands(account, "w", 1).await.unwrap();
    w.complete_command(leased[0].id, "w", CommandResult::Succeeded { new_remote_uid: Some(99), new_remote_id: None })
        .await
        .unwrap();
    assert_eq!(h.count("SELECT remote_uid FROM messages").await, 99);
    h.storage.shutdown().await.unwrap();
}
