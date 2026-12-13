//! Live integration tests for the Postgres single-writer project claim (ADR-228).
//!
//! Each test creates an isolated schema via `fresh_schema` and drops it at the end, and runs
//! cleanly against both direct Postgres and a transaction-mode connection pooler.

#![cfg(feature = "postgres")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{count, drop_schema, fresh_schema, live_url};
use khive_db_postgres::{
    OpenMode, PostgresStore, PostgresStores, TransferSummary, WriterClaimStatus, WRITER_CLAIM_TABLE,
};
use khive_storage::{
    DeleteMode, Edge, EdgeRelation, Entity, EntityStore, Event, EventOutcome, EventStore,
    GraphStore, LinkId, Note, NoteStore, PostgresUrl, StorageError, SubstrateKind,
};
use khive_types::EventKind;
use serde_json::json;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Barrier};
use tokio_postgres::types::Type;
use uuid::Uuid;

fn sample_entity(name: &str) -> Entity {
    Entity {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "concept".to_owned(),
        entity_type: Some("claim_test".to_owned()),
        name: name.to_owned(),
        description: Some("writer claim test entity".to_owned()),
        properties: Some(json!({"source": "writer_claim"})),
        tags: vec!["claim".to_owned()],
        created_at: 1_000,
        updated_at: 1_000,
        version: 1,
        deleted_at: None,
        merged_into: None,
        merge_event_id: None,
        content_ref: None,
        aliases: Vec::new(),
    }
}

fn held_holder(
    stores: &PostgresStores,
    expected_project: &str,
    expected_lease: Duration,
) -> String {
    match stores.writer_claim_status() {
        WriterClaimStatus::Held {
            project,
            holder,
            lease,
        } => {
            assert_eq!(project, expected_project);
            assert_eq!(lease, expected_lease);
            assert!(
                Uuid::parse_str(&holder).is_ok(),
                "generated holder identity must be a UUID, got '{holder}'"
            );
            holder
        }
        other => panic!("expected Held for '{expected_project}', got {other:?}"),
    }
}

fn assert_lost_error(err: StorageError, project: &str) {
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(
                message.contains(project),
                "expected project '{project}' in error: {message}"
            );
            assert!(
                message.to_ascii_lowercase().contains("lost"),
                "expected lost-claim wording in error: {message}"
            );
        }
        other => panic!("expected Conflict for lost writer claim, got {other:?}"),
    }
}

fn assert_not_taken_error(err: StorageError, expected_op: &str) {
    match err {
        StorageError::Conflict {
            operation, message, ..
        } => {
            assert_eq!(
                operation, expected_op,
                "expected operation '{expected_op}', got '{operation}' ({message})"
            );
            assert!(
                message.contains("has not taken"),
                "expected not-taken wording in error: {message}"
            );
            assert!(
                !message.to_ascii_lowercase().contains("lost"),
                "expected not-taken error rather than lost: {message}"
            );
        }
        other => panic!("expected Conflict for untaken writer claim, got {other:?}"),
    }
}

fn url_with_host_port(base: &PostgresUrl, host: &str, port: u16) -> PostgresUrl {
    let mut text = String::from("postgres://");
    if let Some(user) = base.user() {
        text.push_str(user);
        if let Some(password) = base.password() {
            text.push(':');
            text.push_str(password);
        }
        text.push('@');
    }
    text.push_str(&format!("{host}:{port}"));
    if let Some(db) = base.database() {
        text.push('/');
        text.push_str(db);
    }
    if !base.params().is_empty() {
        text.push('?');
        for (index, (name, value)) in base.params().iter().enumerate() {
            if index > 0 {
                text.push('&');
            }
            text.push_str(name);
            text.push('=');
            text.push_str(value);
        }
    }
    PostgresUrl::parse(&text).expect("valid proxy Postgres URL")
}

async fn claim_row_state(admin: &mut PostgresStore, project: &str) -> Option<(String, bool)> {
    let schema = admin.schema().to_owned();
    let tx = admin.read_transaction().await.expect("read claim row");
    let rows = tx
        .query_typed(
            &format!(
                "SELECT holder, expires_at > clock_timestamp() \
                 FROM \"{schema}\".{WRITER_CLAIM_TABLE} \
                 WHERE project = $1"
            ),
            &[(&project, Type::TEXT)],
        )
        .await
        .expect("query claim row");
    assert!(
        rows.len() <= 1,
        "primary key on project admits at most one claim row, got {}",
        rows.len()
    );
    let result = rows.first().map(|row| {
        let holder: String = row.get(0);
        let in_future: bool = row.get(1);
        (holder, in_future)
    });
    tx.commit().await.expect("commit claim row read");
    result
}

#[tokio::test]
async fn second_holder_is_refused_with_holder_host_and_ages_and_clones_share_state() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_conflict");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_a_clone = stores_a.clone();
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    assert_eq!(stores_a.writer_claim_status(), WriterClaimStatus::None);
    let lease = Duration::from_secs(10);
    stores_a
        .take_writer_claim("proj-alpha", "worker-a@host-alpha.local", lease)
        .await
        .expect("holder A takes claim");

    let holder_a = held_holder(&stores_a, "proj-alpha", lease);
    let expected_held = WriterClaimStatus::Held {
        project: "proj-alpha".to_owned(),
        holder: holder_a.clone(),
        lease,
    };
    assert_eq!(stores_a.writer_claim_status(), expected_held);
    assert_eq!(stores_a_clone.writer_claim_status(), expected_held);

    let err = stores_b
        .take_writer_claim("proj-alpha", "worker-b@host-beta.local", lease)
        .await
        .expect_err("second holder must be refused");
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("proj-alpha"), "{message}");
            assert!(message.contains("worker-a@host-alpha.local"), "{message}");
            assert!(
                !message.contains(&holder_a),
                "refusal should name the holder label rather than printing its UUID: {message}"
            );
            assert!(message.contains("claimed"), "{message}");
            assert!(message.contains("heartbeat"), "{message}");
        }
        other => panic!("expected Conflict on contested claim, got {other:?}"),
    }
    assert_eq!(stores_b.writer_claim_status(), WriterClaimStatus::None);

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn same_holder_reclaims_and_distinct_projects_in_same_schema_are_independent() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_reclaim_indep");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let lease = Duration::from_secs(10);
    stores_a
        .take_writer_claim("proj-one", "host-a", lease)
        .await
        .expect("first claim");
    let holder_a = held_holder(&stores_a, "proj-one", lease);
    stores_a
        .take_writer_claim("proj-one", "host-a-updated", lease)
        .await
        .expect("same holder claiming again succeeds");
    assert_eq!(held_holder(&stores_a, "proj-one", lease), holder_a);

    stores_b
        .take_writer_claim("proj-two", "host-b", lease)
        .await
        .expect("different project in same schema is independent");
    let holder_b = held_holder(&stores_b, "proj-two", lease);
    assert_ne!(
        holder_a, holder_b,
        "separately opened handles must mint distinct holder identities"
    );

    let e_a = sample_entity("from-proj-one");
    let e_b = sample_entity("from-proj-two");
    stores_a
        .upsert_entity(e_a.clone())
        .await
        .expect("A writes under proj-one");
    stores_b
        .upsert_entity(e_b.clone())
        .await
        .expect("B writes under proj-two");

    assert!(stores_b
        .get_entity(e_a.id)
        .await
        .expect("read A's entity")
        .is_some());
    assert!(stores_a
        .get_entity(e_b.id)
        .await
        .expect("read B's entity")
        .is_some());

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn expired_claim_superseded_by_second_holder_refuses_per_call_write_write_unit_and_renew() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_expired_lost");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_a_clone = stores_a.clone();
    let stores_a_unit_first = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A2"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-expire", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-expire", lease);
    stores_a_unit_first
        .take_writer_claim("proj-expire-unit", "host-a2", lease)
        .await
        .expect("A2 takes claim");
    let holder_a2 = held_holder(&stores_a_unit_first, "proj-expire-unit", lease);

    // Verify a valid write works before expiry so we have a readable row later.
    let before_expiry = sample_entity("before-expiry");
    stores_a
        .upsert_entity(before_expiry.clone())
        .await
        .expect("write before expiry succeeds");

    // Wait past the 2s lease without renewing.
    tokio::time::sleep(Duration::from_millis(2_300)).await;

    // Second holder supersedes both expired projects.
    stores_b
        .take_writer_claim("proj-expire", "host-b", Duration::from_secs(10))
        .await
        .expect("B supersedes expired proj-expire");
    let stores_b2 = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B2"),
    );
    stores_b2
        .take_writer_claim("proj-expire-unit", "host-b2", Duration::from_secs(10))
        .await
        .expect("B2 supersedes expired proj-expire-unit");

    // 1. Per-call write on A discovers the lost claim in its transaction, rolls back, and refuses.
    let refused_entity = sample_entity("must-not-exist");
    let err = stores_a
        .upsert_entity(refused_entity.clone())
        .await
        .expect_err("per-call write after lost claim must refuse");
    assert_lost_error(err, "proj-expire");

    // The row A tried to write is absent when read through B.
    assert!(
        stores_b
            .get_entity(refused_entity.id)
            .await
            .expect("read through B")
            .is_none(),
        "refused write must not have persisted"
    );

    // Status is Lost across all clones of A.
    let expected_lost = WriterClaimStatus::Lost {
        project: "proj-expire".to_owned(),
        holder: holder_a,
    };
    assert_eq!(stores_a.writer_claim_status(), expected_lost);
    assert_eq!(stores_a_clone.writer_claim_status(), expected_lost);

    // Subsequent write_unit() on A refuses immediately without touching the database.
    let err = stores_a
        .write_unit()
        .await
        .expect_err("write_unit on lost handle must refuse");
    assert_lost_error(err, "proj-expire");

    // Subsequent renew_writer_claim() on A also refuses.
    let err = stores_a
        .renew_writer_claim()
        .await
        .expect_err("renew on lost handle must refuse");
    assert_lost_error(err, "proj-expire");

    // Reads are never checked: A can still read even after losing the claim.
    assert!(
        stores_a
            .get_entity(before_expiry.id)
            .await
            .expect("reads remain allowed on lost handle")
            .is_some(),
        "reads must continue working on a lost handle"
    );

    // Even if B releases the claim, A stays Lost and never reclaims on its own.
    stores_b
        .release_writer_claim()
        .await
        .expect("B releases claim");
    let err = stores_a
        .upsert_entity(sample_entity("still-refused"))
        .await
        .expect_err("lost handle must not reclaim on its own after B releases");
    assert_lost_error(err, "proj-expire");

    // 2. Directly exercise write_unit() discovering a lost claim from the database.
    let err = stores_a_unit_first
        .write_unit()
        .await
        .expect_err("write_unit after lost claim must refuse");
    assert_lost_error(err, "proj-expire-unit");
    assert_eq!(
        stores_a_unit_first.writer_claim_status(),
        WriterClaimStatus::Lost {
            project: "proj-expire-unit".to_owned(),
            holder: holder_a2,
        }
    );
    let err = stores_a_unit_first
        .renew_writer_claim()
        .await
        .expect_err("renew on A2 after write_unit lost must refuse");
    assert_lost_error(err, "proj-expire-unit");

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn spawned_renewal_keeps_claim_alive_past_lease_and_exits_when_handle_drops() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_renewal");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-renew", "holder-a@host-a", lease)
        .await
        .expect("A takes claim");
    let renewal_task = stores_a.spawn_writer_claim_renewal();

    // Sleep well past the 2s lease (5 seconds total).
    tokio::time::sleep(Duration::from_secs(5)).await;

    assert!(
        stores_a.writer_claim_status().is_held(),
        "claim should remain held after 5s with renewal running"
    );
    let err = stores_b
        .take_writer_claim("proj-renew", "holder-b@host-b", lease)
        .await
        .expect_err("second holder must still be refused while renewal is running");
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("holder-a@host-a"), "{message}");
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    // Dropping the last strong handle lets the weak-referenced renewal task exit cleanly.
    drop(stores_a);
    tokio::time::timeout(Duration::from_secs(3), renewal_task)
        .await
        .expect("renewal task should stop once handle is dropped")
        .expect("renewal task should not panic");

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn shared_lock_in_write_unit_blocks_takeover_past_lease_until_commit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_shared_lock");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-lock", "host-a", lease)
        .await
        .expect("A takes 2s lease");

    // A opens a write_unit() while the lease is live (taking FOR SHARE on the claim row)
    // and writes an entity without committing yet.
    let unit = stores_a
        .write_unit()
        .await
        .expect("A opens write_unit while lease is live");
    let entity_a = sample_entity("written-in-held-unit");
    unit.upsert_entity(entity_a.clone())
        .await
        .expect("write inside open write_unit");

    // Keep the unit open past the 2s lease.
    tokio::time::sleep(Duration::from_millis(2_200)).await;

    // Now B tries to take the claim. Because A still holds FOR SHARE on the row, B must block.
    let stores_b_task = stores_b.clone();
    let mut b_claim = tokio::spawn(async move {
        stores_b_task
            .take_writer_claim("proj-lock", "host-b", Duration::from_secs(10))
            .await
    });

    // Assert B's claim is still pending 1 second past the lease while A's unit remains open.
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut b_claim)
            .await
            .is_err(),
        "holder B's take_writer_claim must remain blocked while holder A's write_unit is open"
    );

    // A commits its unit, releasing FOR SHARE and making its row durable.
    unit.commit().await.expect("A commits write_unit");

    // B's claim immediately completes with success.
    tokio::time::timeout(Duration::from_secs(5), b_claim)
        .await
        .expect("B's take_writer_claim should finish promptly after A commits")
        .expect("B task did not panic")
        .expect("B's take_writer_claim succeeds after A commits");

    assert!(stores_b.writer_claim_status().is_held());

    // A's committed row is present when read through B.
    let persisted = stores_b
        .get_entity(entity_a.id)
        .await
        .expect("B reads A's entity");
    assert_eq!(
        persisted.as_ref().map(|e| e.name.as_str()),
        Some("written-in-held-unit")
    );

    // A's next write discovers the claim is gone and refuses.
    let entity_after = sample_entity("a-after-takeover");
    let err = stores_a
        .upsert_entity(entity_after.clone())
        .await
        .expect_err("A's next write after B took claim must refuse");
    assert_lost_error(err, "proj-lock");
    assert!(stores_a.writer_claim_status().is_lost());
    assert!(
        stores_b
            .get_entity(entity_after.id)
            .await
            .expect("B checks absent row")
            .is_none(),
        "A's refused write must not be present"
    );

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn release_lets_another_holder_claim_immediately_and_resets_handle_to_unclaimed() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_release");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    // Take a long lease so expiry cannot explain B succeeding.
    let long_lease = Duration::from_secs(60);
    stores_a
        .take_writer_claim("proj-release", "host-a", long_lease)
        .await
        .expect("A takes claim");

    stores_a
        .release_writer_claim()
        .await
        .expect("A releases claim");
    assert_eq!(stores_a.writer_claim_status(), WriterClaimStatus::None);

    // Another holder claims immediately without waiting for the 60s lease.
    stores_b
        .take_writer_claim("proj-release", "host-b", long_lease)
        .await
        .expect("B claims immediately after A's release");

    // After release, A holds no claim and refuses data writes until it takes a new claim.
    let unclaimed_write = sample_entity("after-release-unclaimed");
    let err = stores_a
        .upsert_entity(unclaimed_write.clone())
        .await
        .expect_err("released handle without a claim must refuse writes");
    match err {
        StorageError::Conflict {
            operation, message, ..
        } => {
            assert_eq!(operation, "upsert_entity");
            assert!(
                message.contains("has not taken"),
                "expected not-taken message, got {message}"
            );
            assert!(
                !message.to_ascii_lowercase().contains("lost"),
                "expected not-taken error rather than lost, got {message}"
            );
        }
        other => panic!("expected Conflict on released unclaimed handle, got {other:?}"),
    }
    assert!(
        stores_b
            .get_entity(unclaimed_write.id)
            .await
            .expect("read after refused write")
            .is_none(),
        "refused write after release must not persist"
    );

    // Once A takes a new claim on an independent project, checks resume for that new claim.
    stores_a
        .take_writer_claim("proj-second", "host-a", Duration::from_secs(2))
        .await
        .expect("A takes new claim on proj-second");
    assert!(stores_a.writer_claim_status().is_held());
    stores_a
        .upsert_entity(sample_entity("under-new-claim"))
        .await
        .expect("write succeeds under new claim");

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn take_writer_claim_refuses_on_read_only_store_without_touching_database() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_readonly");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let ro_stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only"),
    );

    let err = ro_stores
        .take_writer_claim("proj-ro", "host-ro", Duration::from_secs(5))
        .await
        .expect_err("read-only store must refuse take_writer_claim");
    match err {
        StorageError::Unsupported {
            operation, message, ..
        } => {
            assert_eq!(operation, "take_writer_claim");
            assert!(message.contains("read-only"), "{message}");
        }
        other => panic!("expected Unsupported on read-only store, got {other:?}"),
    }
    assert_eq!(ro_stores.writer_claim_status(), WriterClaimStatus::None);

    let rows = count(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".{WRITER_CLAIM_TABLE}"),
    )
    .await;
    assert_eq!(rows, 0, "read-only refusal must not write any claim row");

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn spawned_renewal_marks_lost_and_exits_when_claim_row_disappears() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_renew_lost");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let lease = Duration::from_millis(600);
    stores_a
        .take_writer_claim("proj-vanish", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-vanish", lease);
    let renewal_task = stores_a.spawn_writer_claim_renewal();

    // Remove the claim row externally (simulating takeover or admin revocation).
    {
        let tx = admin
            .write_transaction("simulate_claim_loss")
            .await
            .expect("admin tx");
        tx.batch_execute(&format!(
            "DELETE FROM \"{schema}\".{WRITER_CLAIM_TABLE} WHERE project = 'proj-vanish'"
        ))
        .await
        .expect("delete claim row");
        tx.commit().await.expect("commit delete");
    }

    // Renewal ticks every 200ms, sees 0 rows updated, marks LOST, and exits promptly.
    tokio::time::timeout(Duration::from_secs(3), renewal_task)
        .await
        .expect("renewal task should stop once claim is lost")
        .expect("renewal task should not panic");

    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Lost {
            project: "proj-vanish".to_owned(),
            holder: holder_a,
        }
    );

    // Subsequent write refuses immediately without querying the database.
    let err = stores_a
        .upsert_entity(sample_entity("after-renewal-lost"))
        .await
        .expect_err("write after renewal-detected loss must refuse");
    assert_lost_error(err, "proj-vanish");

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn expired_own_claim_renews_in_place_on_per_call_write() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_stall_write");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-stall-write", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-stall-write", lease);

    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        claim_row_state(&mut admin, "proj-stall-write").await,
        Some((holder_a.clone(), false)),
        "claim row should be expired before the next write"
    );

    let entity = sample_entity("written-after-stall");
    stores_a
        .upsert_entity(entity.clone())
        .await
        .expect("per-call write should renew expired own claim in place");

    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Held {
            project: "proj-stall-write".to_owned(),
            holder: holder_a.clone(),
            lease,
        }
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-stall-write").await,
        Some((holder_a, true)),
        "claim row expiry should be back in the future after write"
    );
    assert!(
        stores_a
            .get_entity(entity.id)
            .await
            .expect("read written entity")
            .is_some(),
        "entity written after in-place renewal must be persisted"
    );

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn expired_own_claim_renews_in_place_on_write_unit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_stall_unit");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-stall-unit", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-stall-unit", lease);

    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        claim_row_state(&mut admin, "proj-stall-unit").await,
        Some((holder_a.clone(), false)),
        "claim row should be expired before opening write_unit"
    );

    let unit = stores_a
        .write_unit()
        .await
        .expect("write_unit should renew expired own claim in place");
    let entity = sample_entity("unit-written-after-stall");
    unit.upsert_entity(entity.clone())
        .await
        .expect("upsert inside write_unit");
    unit.commit()
        .await
        .expect("commit write_unit after in-place renewal");

    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Held {
            project: "proj-stall-unit".to_owned(),
            holder: holder_a.clone(),
            lease,
        }
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-stall-unit").await,
        Some((holder_a, true)),
        "claim row expiry should be back in the future after write_unit commit"
    );
    assert!(
        stores_a
            .get_entity(entity.id)
            .await
            .expect("read unit entity")
            .is_some(),
        "entity committed in write_unit must be persisted"
    );

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn expired_own_claim_renews_directly_and_stays_held() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_stall_renew");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-stall-renew", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-stall-renew", lease);

    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        claim_row_state(&mut admin, "proj-stall-renew").await,
        Some((holder_a.clone(), false)),
        "claim row should be expired before renew_writer_claim"
    );

    stores_a
        .renew_writer_claim()
        .await
        .expect("renew_writer_claim should renew expired own claim");

    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Held {
            project: "proj-stall-renew".to_owned(),
            holder: holder_a.clone(),
            lease,
        }
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-stall-renew").await,
        Some((holder_a, true)),
        "claim row expiry should be back in the future after renewal"
    );

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn expired_claim_taken_by_second_holder_refuses_first_holder_renewal_and_write() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_taken_renew");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-taken-renew", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-taken-renew", lease);

    tokio::time::sleep(Duration::from_secs(3)).await;

    let lease_b = Duration::from_secs(10);
    stores_b
        .take_writer_claim("proj-taken-renew", "host-b", lease_b)
        .await
        .expect("B takes expired claim");
    let holder_b = held_holder(&stores_b, "proj-taken-renew", lease_b);
    assert_ne!(holder_a, holder_b);

    let err = stores_a
        .renew_writer_claim()
        .await
        .expect_err("A's renewal after B took claim must refuse");
    assert_lost_error(err, "proj-taken-renew");

    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Lost {
            project: "proj-taken-renew".to_owned(),
            holder: holder_a,
        }
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-taken-renew").await,
        Some((holder_b, true)),
        "claim row must still name the second holder"
    );

    let refused = sample_entity("refused-after-lost-renew");
    let err = stores_a
        .upsert_entity(refused.clone())
        .await
        .expect_err("A's next write after lost renewal must refuse");
    assert_lost_error(err, "proj-taken-renew");
    assert!(
        stores_b
            .get_entity(refused.id)
            .await
            .expect("read through B")
            .is_none(),
        "refused write must not persist"
    );

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn deleted_claim_row_refuses_next_write_and_marks_lost() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_deleted_row");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );

    let lease = Duration::from_secs(10);
    stores_a
        .take_writer_claim("proj-deleted", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-deleted", lease);

    {
        let tx = admin
            .write_transaction("delete_claim_row")
            .await
            .expect("admin tx");
        tx.batch_execute(&format!(
            "DELETE FROM \"{schema}\".{WRITER_CLAIM_TABLE} WHERE project = 'proj-deleted'"
        ))
        .await
        .expect("delete claim row");
        tx.commit().await.expect("commit delete");
    }

    let refused = sample_entity("after-row-deleted");
    let err = stores_a
        .upsert_entity(refused.clone())
        .await
        .expect_err("write after claim row deleted must refuse");
    assert_lost_error(err, "proj-deleted");
    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Lost {
            project: "proj-deleted".to_owned(),
            holder: holder_a,
        }
    );
    assert!(
        stores_a
            .get_entity(refused.id)
            .await
            .expect("read entity")
            .is_none(),
        "refused write must not persist"
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-deleted").await,
        None,
        "refused write must not recreate the deleted claim row"
    );

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn spawned_renewal_renews_expired_own_claim_after_stall() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_timer_stall");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-timer-stall", "host-a", lease)
        .await
        .expect("A takes claim");
    let holder_a = held_holder(&stores_a, "proj-timer-stall", lease);

    // Simulate a stall past the lease before the timer ticks.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        claim_row_state(&mut admin, "proj-timer-stall").await,
        Some((holder_a.clone(), false))
    );

    let renewal_task = stores_a.spawn_writer_claim_renewal();
    tokio::time::sleep(Duration::from_secs(1)).await;

    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Held {
            project: "proj-timer-stall".to_owned(),
            holder: holder_a.clone(),
            lease,
        }
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-timer-stall").await,
        Some((holder_a, true)),
        "timer tick after stall should renew the expired own claim"
    );

    drop(stores_a);
    tokio::time::timeout(Duration::from_secs(3), renewal_task)
        .await
        .expect("renewal task should stop once handle is dropped")
        .expect("renewal task should not panic");

    drop_schema(&mut admin).await;
}

/// This race assumes the winning lease stays live until both calls return. In
/// `src/writer_claim.rs` the write checks the database clock under a row lock,
/// a miss renews by holder even after expiry, and takeover rechecks under
/// `FOR UPDATE`. The three SQL excerpts, in that order, are
///
/// ```text
/// WHERE project = $1 AND holder = $2 AND expires_at > clock_timestamp() FOR KEY SHARE
///
/// SET heartbeat_at = clock_timestamp(), expires_at = clock_timestamp() + ($3 * interval '1 second')
/// WHERE project = $1 AND holder = $2 RETURNING holder
///
/// WHERE {table}.expires_at <= clock_timestamp() OR {table}.holder = EXCLUDED.holder RETURNING holder
/// ```
/// A second expiry would allow B to take over legally after A's successful write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn race_between_expired_write_and_second_holder_takeover_leaves_one_winner() {
    let Some(url) = live_url() else { return };

    // Run 20 rounds in 4 batches of 5 concurrent schemas so all 20 rounds complete well within
    // the suite time budget while staying gentle on pooler connections.
    const TOTAL_ROUNDS: usize = 20;
    const BATCH_SIZE: usize = 5;

    for batch_start in (0..TOTAL_ROUNDS).step_by(BATCH_SIZE) {
        let mut handles = Vec::with_capacity(BATCH_SIZE);
        for round in batch_start..(batch_start + BATCH_SIZE).min(TOTAL_ROUNDS) {
            let url = url.clone();
            handles.push(tokio::spawn(async move {
                let schema = fresh_schema(&format!("wc_race_{round}"));
                let project = format!("proj-race-{round}");
                let stores_a = PostgresStores::new(
                    PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                        .await
                        .expect("open A"),
                );
                let stores_b = PostgresStores::new(
                    PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                        .await
                        .expect("open B"),
                );

                let lease = Duration::from_secs(60);
                stores_a
                    .take_writer_claim(&project, "host-a", lease)
                    .await
                    .expect("A takes claim");
                let holder_a = held_holder(&stores_a, &project, lease);

                // Expire only the initial claim. A short renewed lease could expire again
                // before B runs, permitting both operations to succeed in sequence.
                let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                    .await
                    .expect("open admin");
                let tx = admin.write_transaction("expire_initial_claim").await.expect("admin tx");
                let expired = tx
                    .query_typed(
                        &format!(
                            "UPDATE \"{schema}\".{WRITER_CLAIM_TABLE} \
                             SET expires_at = clock_timestamp() \
                             WHERE project = $1 AND holder = $2 RETURNING 1"
                        ),
                        &[(&project, Type::TEXT), (&holder_a, Type::TEXT)],
                    )
                    .await
                    .expect("expire A's initial claim");
                assert_eq!(expired.len(), 1, "round {round}: expire exactly A's claim");
                tx.commit().await.expect("commit initial expiry");

                let barrier = Arc::new(Barrier::new(2));
                let entity = sample_entity(&format!("race-entity-{round}"));

                let a_stores = stores_a.clone();
                let a_barrier = Arc::clone(&barrier);
                let a_entity = entity.clone();

                let b_stores = stores_b.clone();
                let b_barrier = Arc::clone(&barrier);
                let b_project = project.clone();

                let (write_res, take_res) = if round % 2 == 0 {
                    let task_a = tokio::spawn(async move {
                        a_barrier.wait().await;
                        a_stores.upsert_entity(a_entity).await
                    });
                    let task_b = tokio::spawn(async move {
                        b_barrier.wait().await;
                        b_stores
                            .take_writer_claim(&b_project, "host-b", lease)
                            .await
                    });
                    (
                        task_a.await.expect("task A did not panic"),
                        task_b.await.expect("task B did not panic"),
                    )
                } else {
                    let task_b = tokio::spawn(async move {
                        b_barrier.wait().await;
                        b_stores
                            .take_writer_claim(&b_project, "host-b", lease)
                            .await
                    });
                    let task_a = tokio::spawn(async move {
                        a_barrier.wait().await;
                        a_stores.upsert_entity(a_entity).await
                    });
                    (
                        task_a.await.expect("task A did not panic"),
                        task_b.await.expect("task B did not panic"),
                    )
                };

                let entity_present = stores_b
                    .get_entity(entity.id)
                    .await
                    .expect("check entity presence")
                    .is_some();
                let status_a = stores_a.writer_claim_status();
                let status_b = stores_b.writer_claim_status();

                drop(stores_a);
                drop(stores_b);

                let row = claim_row_state(&mut admin, &project)
                    .await
                    .expect("claim row must exist after race");
                drop_schema(&mut admin).await;

                let (winner, in_future) = row;
                assert!(
                    in_future,
                    "round {round}: winning claim for '{winner}' must have expiry in the future"
                );
                if winner == holder_a {
                    assert!(
                        write_res.is_ok(),
                        "round {round}: row names holder A so write must have succeeded, got {write_res:?}"
                    );
                    assert!(
                        matches!(take_res, Err(StorageError::Conflict { .. })),
                        "round {round}: row names holder A so second holder must be refused, got {take_res:?}"
                    );
                    assert!(entity_present, "round {round}: holder A's entity must exist");
                    assert!(status_a.is_held(), "round {round}: holder A must be Held");
                    assert!(status_b.is_none(), "round {round}: holder B must be None");
                } else {
                    let holder_b = match &status_b {
                        WriterClaimStatus::Held { holder, .. } => holder.clone(),
                        other => panic!(
                            "round {round}: row names unexpected holder '{winner}' while holder B is {other:?}"
                        ),
                    };
                    assert_eq!(
                        winner, holder_b,
                        "round {round}: winning row must name holder A or holder B"
                    );
                    let err = write_res.expect_err(
                        "row names holder B so holder A's write must have refused",
                    );
                    assert_lost_error(err, &project);
                    assert!(
                        take_res.is_ok(),
                        "round {round}: row names holder B so takeover must have succeeded, got {take_res:?}"
                    );
                    assert!(
                        !entity_present,
                        "round {round}: holder A's refused entity must be absent"
                    );
                    assert!(status_a.is_lost(), "round {round}: holder A must be Lost");
                    assert!(status_b.is_held(), "round {round}: holder B must be Held");
                }
            }));
        }

        for handle in handles {
            handle.await.expect("race round task did not panic");
        }
    }
}

#[tokio::test]
async fn unclaimed_read_write_handle_refuses_writes_and_write_unit_then_writes_after_taking_claim()
{
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_unclaimed");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open unclaimed read-write handle"),
    );
    assert_eq!(stores.writer_claim_status(), WriterClaimStatus::None);

    // Reads succeed while no claim is held.
    let entity_one = sample_entity("first-after-claim");
    assert!(stores
        .get_entity(entity_one.id)
        .await
        .expect("read without claim must succeed")
        .is_none());

    // Per-call writes across every storage trait refuse with the caller's operation name.
    let err = stores
        .upsert_entity(entity_one.clone())
        .await
        .expect_err("upsert_entity without claim must refuse");
    assert_not_taken_error(err, "upsert_entity");

    let err = stores
        .insert_entity_if_absent(entity_one.clone())
        .await
        .expect_err("insert_entity_if_absent without claim must refuse");
    assert_not_taken_error(err, "insert_entity_if_absent");

    let err = stores
        .delete_entity(entity_one.id, DeleteMode::Soft)
        .await
        .expect_err("delete_entity without claim must refuse");
    assert_not_taken_error(err, "delete_entity");

    let note = Note::new("default", "observation", "blocked note");
    let err = stores
        .upsert_note(note)
        .await
        .expect_err("upsert_note without claim must refuse");
    assert_not_taken_error(err, "upsert_note");

    let now = chrono::Utc::now();
    let edge = Edge {
        id: LinkId::from(Uuid::new_v4()),
        namespace: "default".to_owned(),
        source_id: entity_one.id,
        target_id: Uuid::new_v4(),
        relation: EdgeRelation::Supports,
        weight: 1.0,
        created_at: now,
        updated_at: now,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    };
    let err = stores
        .upsert_edge(edge)
        .await
        .expect_err("upsert_edge without claim must refuse");
    assert_not_taken_error(err, "upsert_edge");

    let event = Event::new(
        "default",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "actor",
    )
    .with_outcome(EventOutcome::Success)
    .with_target(entity_one.id);
    let err = stores
        .append_event(event)
        .await
        .expect_err("append_event without claim must refuse");
    assert_not_taken_error(err, "append_event");

    // write_unit() also refuses without a claim.
    let err = stores
        .write_unit()
        .await
        .expect_err("write_unit without claim must refuse");
    assert_not_taken_error(err, "write_unit");

    // Status stays None (never Lost) and every data table remains untouched.
    assert_eq!(stores.writer_claim_status(), WriterClaimStatus::None);
    for table in ["entities", "notes", "graph_edges", "events"] {
        assert_eq!(
            count(
                &mut admin,
                &format!("SELECT count(*) FROM \"{schema}\".{table}")
            )
            .await,
            0,
            "{table} must be unchanged after refused writes"
        );
    }

    // After taking the writer claim, the same handle writes via per-call methods and write_unit().
    stores
        .take_writer_claim("proj-unclaimed", "host-a", Duration::from_secs(10))
        .await
        .expect("take writer claim");
    assert!(stores.writer_claim_status().is_held());

    stores
        .upsert_entity(entity_one.clone())
        .await
        .expect("per-call write succeeds after taking claim");

    let entity_two = sample_entity("second-in-unit");
    let unit = stores
        .write_unit()
        .await
        .expect("write_unit succeeds after taking claim");
    unit.upsert_entity(entity_two.clone())
        .await
        .expect("upsert inside write_unit");
    unit.commit().await.expect("commit write_unit");

    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        2
    );
    assert!(stores
        .get_entity(entity_one.id)
        .await
        .expect("read entity one")
        .is_some());
    assert!(stores
        .get_entity(entity_two.id)
        .await
        .expect("read entity two")
        .is_some());

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn unclaimed_second_handle_refuses_with_not_taken_while_first_holds_claim() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_second_unclaimed");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    stores_a
        .take_writer_claim("proj-shared", "host-a", Duration::from_secs(10))
        .await
        .expect("A takes claim");

    let entity_a = sample_entity("written-by-holder-a");
    stores_a
        .upsert_entity(entity_a.clone())
        .await
        .expect("A writes under its claim");

    // B never took the claim on the same schema and project: reads work, writes refuse with
    // "not taken" rather than "lost".
    assert_eq!(stores_b.writer_claim_status(), WriterClaimStatus::None);
    assert!(stores_b
        .get_entity(entity_a.id)
        .await
        .expect("B reads A's entity without a claim")
        .is_some());

    let entity_b = sample_entity("blocked-on-unclaimed-b");
    let err = stores_b
        .upsert_entity(entity_b.clone())
        .await
        .expect_err("unclaimed B must refuse per-call write while A holds claim");
    assert_not_taken_error(err, "upsert_entity");

    let err = stores_b
        .write_unit()
        .await
        .expect_err("unclaimed B must refuse write_unit while A holds claim");
    assert_not_taken_error(err, "write_unit");

    assert_eq!(
        stores_b.writer_claim_status(),
        WriterClaimStatus::None,
        "unclaimed handle must stay None rather than transitioning to Lost"
    );
    assert!(stores_a
        .get_entity(entity_b.id)
        .await
        .expect("check B's entity absent")
        .is_none());
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        1,
        "only A's entity should exist"
    );

    drop(stores_a);
    drop(stores_b);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn ndjson_import_refuses_without_claim_and_succeeds_after_taking_claim() {
    let Some(url) = live_url() else { return };
    let src_schema = fresh_schema("wc_import_src");
    let dst_schema = fresh_schema("wc_import_dst");
    let mut admin_src = PostgresStore::open(&url, &src_schema, OpenMode::ReadWrite)
        .await
        .expect("open admin src");
    let mut admin_dst = PostgresStore::open(&url, &dst_schema, OpenMode::ReadWrite)
        .await
        .expect("open admin dst");

    let src_stores = PostgresStores::new(
        PostgresStore::open(&url, &src_schema, OpenMode::ReadWrite)
            .await
            .expect("open src stores"),
    );
    src_stores
        .take_writer_claim("proj-src", "host-src", Duration::from_secs(10))
        .await
        .expect("src takes claim");

    let seeded = sample_entity("exported-entity");
    src_stores
        .upsert_entity(seeded.clone())
        .await
        .expect("seed src entity");
    let ndjson = src_stores.export_ndjson().await.expect("export src");
    assert!(!ndjson.is_empty());

    let dst_stores = PostgresStores::new(
        PostgresStore::open(&url, &dst_schema, OpenMode::ReadWrite)
            .await
            .expect("open dst stores"),
    );
    assert_eq!(dst_stores.writer_claim_status(), WriterClaimStatus::None);

    // Export (read) succeeds without a claim.
    assert!(dst_stores
        .export_ndjson()
        .await
        .expect("export without claim succeeds")
        .is_empty());

    // Import refuses without a claim and leaves the destination empty.
    let err = dst_stores
        .import_ndjson(&ndjson)
        .await
        .expect_err("import_ndjson without claim must refuse");
    assert_not_taken_error(err, "import_ndjson");
    assert_eq!(
        count(
            &mut admin_dst,
            &format!("SELECT count(*) FROM \"{dst_schema}\".entities")
        )
        .await,
        0,
        "destination must remain empty after refused import"
    );

    // Taking the claim allows import_ndjson to succeed.
    dst_stores
        .take_writer_claim("proj-dst", "host-dst", Duration::from_secs(10))
        .await
        .expect("dst takes claim");
    let summary = dst_stores
        .import_ndjson(&ndjson)
        .await
        .expect("import_ndjson succeeds with claim");
    assert_eq!(
        summary,
        TransferSummary {
            entities: 1,
            ..TransferSummary::default()
        }
    );
    let imported = dst_stores
        .get_entity(seeded.id)
        .await
        .expect("read imported entity")
        .expect("imported entity present");
    assert_eq!(imported.name, "exported-entity");
    assert_eq!(
        dst_stores.export_ndjson().await.expect("re-export dst"),
        ndjson
    );

    drop(src_stores);
    drop(dst_stores);
    drop_schema(&mut admin_src).await;
    drop_schema(&mut admin_dst).await;
}

#[tokio::test]
async fn unclaimed_read_write_handle_refuses_without_touching_server() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_no_server");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind proxy listener");
    let proxy_port = listener.local_addr().expect("proxy addr").port();
    let upstream_host = url.host().to_owned();
    let upstream_port = url.port();
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let proxy_task = tokio::spawn(async move {
        let mut active_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    for task in active_tasks {
                        task.abort();
                    }
                    break;
                }
                accepted = listener.accept() => {
                    let Ok((mut inbound, _)) = accepted else { break };
                    let target = format!("{upstream_host}:{upstream_port}");
                    active_tasks.push(tokio::spawn(async move {
                        if let Ok(mut outbound) = TcpStream::connect(&target).await {
                            let _ = copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    }));
                }
            }
        }
    });

    let proxy_url = url_with_host_port(&url, "127.0.0.1", proxy_port);
    let stores = PostgresStores::new(
        PostgresStore::open(&proxy_url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write store via proxy"),
    );

    // Confirm reads work while connected.
    assert!(stores
        .get_entity(Uuid::new_v4())
        .await
        .expect("read while connected")
        .is_none());

    // Sever the TCP connection to Postgres.
    let _ = shutdown_tx.send(());
    let _ = proxy_task.await;

    // A real database read now fails with a Driver error.
    let read_err = stores
        .get_entity(Uuid::new_v4())
        .await
        .expect_err("read must fail once connection is severed");
    assert!(
        matches!(read_err, StorageError::Driver { .. }),
        "expected Driver error on closed connection, got {read_err:?}"
    );

    // Every write path still returns the not-taken Conflict refusal without touching the closed
    // connection or sending any statement to the server.
    let err = stores
        .upsert_entity(sample_entity("no-server-upsert"))
        .await
        .expect_err("upsert_entity must refuse locally");
    assert_not_taken_error(err, "upsert_entity");

    let err = stores
        .write_unit()
        .await
        .expect_err("write_unit must refuse locally");
    assert_not_taken_error(err, "write_unit");

    let err = stores
        .import_ndjson("")
        .await
        .expect_err("import_ndjson must refuse locally");
    assert_not_taken_error(err, "import_ndjson");

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn two_handles_with_same_label_refuse_second_and_only_holder_and_clone_can_write() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_same_label");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_a_clone = stores_a.clone();
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let lease = Duration::from_secs(10);
    let shared_label = "worker@shared-host:4242";
    stores_a
        .take_writer_claim("proj-same-label", shared_label, lease)
        .await
        .expect("first handle claims project");
    let holder_a = held_holder(&stores_a, "proj-same-label", lease);
    assert_eq!(
        stores_a_clone.writer_claim_status(),
        stores_a.writer_claim_status(),
        "clone must share holder identity and Held status"
    );

    // A separately opened handle supplying the exact same label must be refused while A is live.
    let err = stores_b
        .take_writer_claim("proj-same-label", shared_label, lease)
        .await
        .expect_err("second handle with same label must be refused");
    match err {
        StorageError::Conflict {
            operation, message, ..
        } => {
            assert_eq!(operation, "take_writer_claim");
            assert!(message.contains("proj-same-label"), "{message}");
            assert!(message.contains(shared_label), "{message}");
            assert!(
                !message.contains(&holder_a),
                "refusal must show the label rather than another holder's UUID: {message}"
            );
            assert!(message.contains("claimed"), "{message}");
            assert!(message.contains("heartbeat"), "{message}");
        }
        other => panic!("expected Conflict for same-label contender, got {other:?}"),
    }
    assert_eq!(stores_b.writer_claim_status(), WriterClaimStatus::None);

    // Only the holding handle and its clone can write; the refused second handle cannot.
    let entity_a = sample_entity("written-by-holder-a");
    stores_a
        .upsert_entity(entity_a.clone())
        .await
        .expect("holder A writes");

    let entity_clone = sample_entity("written-by-clone-per-call");
    stores_a_clone
        .upsert_entity(entity_clone.clone())
        .await
        .expect("clone of holding handle performs per-call write");

    let entity_clone_unit = sample_entity("written-by-clone-unit");
    let unit = stores_a_clone
        .write_unit()
        .await
        .expect("clone of holding handle opens write_unit");
    unit.upsert_entity(entity_clone_unit.clone())
        .await
        .expect("clone writes inside write_unit");
    unit.commit().await.expect("clone commits write_unit");

    let entity_b = sample_entity("blocked-on-second-handle");
    let err = stores_b
        .upsert_entity(entity_b.clone())
        .await
        .expect_err("refused second handle must not write");
    assert_not_taken_error(err, "upsert_entity");

    let err = stores_b
        .write_unit()
        .await
        .expect_err("refused second handle must not open write_unit");
    assert_not_taken_error(err, "write_unit");

    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        3,
        "only holder A and its clone's writes should be persisted"
    );
    assert!(stores_b
        .get_entity(entity_a.id)
        .await
        .expect("read entity A")
        .is_some());
    assert!(stores_b
        .get_entity(entity_clone.id)
        .await
        .expect("read clone entity")
        .is_some());
    assert!(stores_b
        .get_entity(entity_clone_unit.id)
        .await
        .expect("read clone unit entity")
        .is_some());
    assert!(stores_b
        .get_entity(entity_b.id)
        .await
        .expect("read blocked entity")
        .is_none());

    // When a holder supplies no label, refusal messages fall back to its UUID so the message
    // remains informative.
    let stores_unlabeled = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open unlabeled handle"),
    );
    stores_unlabeled
        .take_writer_claim("proj-unlabeled", "", lease)
        .await
        .expect("empty label is accepted");
    let holder_unlabeled = held_holder(&stores_unlabeled, "proj-unlabeled", lease);
    let err = stores_b
        .take_writer_claim("proj-unlabeled", "", lease)
        .await
        .expect_err("second handle must be refused on unlabeled claim");
    match err {
        StorageError::Conflict {
            operation, message, ..
        } => {
            assert_eq!(operation, "take_writer_claim");
            assert!(message.contains("proj-unlabeled"), "{message}");
            assert!(
                message.contains(&holder_unlabeled),
                "unlabeled holder refusal should fall back to holder UUID: {message}"
            );
        }
        other => panic!("expected Conflict on unlabeled claim, got {other:?}"),
    }

    drop(stores_a_clone);
    drop(stores_a);
    drop(stores_b);
    drop(stores_unlabeled);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn second_project_claim_refuses_while_holding_and_succeeds_after_release() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_second_project");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let initial_lease = Duration::from_secs(5);
    stores_a
        .take_writer_claim("proj-first", "worker-a@host-a", initial_lease)
        .await
        .expect("A claims first project");
    let holder_a = held_holder(&stores_a, "proj-first", initial_lease);

    // Taking a second project while holding the first refuses by name without touching the DB.
    let err = stores_a
        .take_writer_claim("proj-second", "worker-a@host-a", Duration::from_secs(10))
        .await
        .expect_err("taking a second project on a holding handle must refuse");
    match err {
        StorageError::Conflict {
            operation, message, ..
        } => {
            assert_eq!(operation, "take_writer_claim");
            assert!(message.contains("proj-first"), "{message}");
            assert!(message.contains("proj-second"), "{message}");
            assert!(
                message.to_ascii_lowercase().contains("release"),
                "expected release guidance in error: {message}"
            );
        }
        other => panic!("expected Conflict on second project claim, got {other:?}"),
    }

    // The first claim is still held locally and in Postgres, and no row was created for the second.
    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Held {
            project: "proj-first".to_owned(),
            holder: holder_a.clone(),
            lease: initial_lease,
        }
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-first").await,
        Some((holder_a.clone(), true))
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-second").await,
        None,
        "refused second project must not create a claim row"
    );

    // The first claim remains renewable via both renew_writer_claim() and taking the same project.
    stores_a
        .renew_writer_claim()
        .await
        .expect("first claim remains renewable via renew_writer_claim");

    let renewed_lease = Duration::from_secs(12);
    stores_a
        .take_writer_claim("proj-first", "worker-a@host-a-v2", renewed_lease)
        .await
        .expect("taking the same project again renews the held claim");
    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Held {
            project: "proj-first".to_owned(),
            holder: holder_a.clone(),
            lease: renewed_lease,
        }
    );

    // A contender sees the renewed label and is still blocked on proj-first.
    let err = stores_b
        .take_writer_claim("proj-first", "worker-b@host-b", Duration::from_secs(10))
        .await
        .expect_err("B must still be refused on proj-first");
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("worker-a@host-a-v2"), "{message}");
            assert!(!message.contains(&holder_a), "{message}");
        }
        other => panic!("expected Conflict on proj-first, got {other:?}"),
    }

    // Writes under the first claim still work.
    let first_entity = sample_entity("under-first-project");
    stores_a
        .upsert_entity(first_entity.clone())
        .await
        .expect("write under first claim still succeeds");

    // Releasing lets A claim the second project and lets B immediately claim the first project.
    stores_a
        .release_writer_claim()
        .await
        .expect("A releases first project");
    assert_eq!(stores_a.writer_claim_status(), WriterClaimStatus::None);
    assert_eq!(claim_row_state(&mut admin, "proj-first").await, None);

    let second_lease = Duration::from_secs(10);
    stores_a
        .take_writer_claim("proj-second", "worker-a@host-a", second_lease)
        .await
        .expect("A claims second project after releasing the first");
    assert_eq!(
        stores_a.writer_claim_status(),
        WriterClaimStatus::Held {
            project: "proj-second".to_owned(),
            holder: holder_a.clone(),
            lease: second_lease,
        }
    );
    assert_eq!(
        claim_row_state(&mut admin, "proj-second").await,
        Some((holder_a, true))
    );

    let second_entity = sample_entity("under-second-project");
    stores_a
        .upsert_entity(second_entity.clone())
        .await
        .expect("write succeeds under second project");

    stores_b
        .take_writer_claim("proj-first", "worker-b@host-b", Duration::from_secs(10))
        .await
        .expect("B claims released first project immediately");

    assert!(stores_b
        .get_entity(first_entity.id)
        .await
        .expect("read first entity")
        .is_some());
    assert!(stores_b
        .get_entity(second_entity.id)
        .await
        .expect("read second entity")
        .is_some());

    drop(stores_a);
    drop(stores_b);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn waiting_take_claims_once_a_stopped_holders_lease_runs_out() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_wait_stopped");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    // A holder that takes a 2 s claim and stops without renewing or releasing it.
    let stopped = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open the stopped holder"),
    );
    stopped
        .take_writer_claim("proj-wait", "stopped@host-a", Duration::from_secs(2))
        .await
        .expect("the stopped holder takes the claim");
    drop(stopped);

    let waiting = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open the waiting holder"),
    );
    let mut waited_on = Vec::new();
    let lease = Duration::from_secs(10);
    waiting
        .take_writer_claim_waiting(
            "proj-wait",
            "waiting@host-b",
            lease,
            Duration::from_secs(20),
            |refusal| waited_on.push(refusal.to_string()),
        )
        .await
        .expect("the waiting take claims once the stopped lease runs out");
    assert_eq!(waited_on.len(), 1, "{waited_on:?}");
    assert!(
        waited_on[0].contains("'stopped@host-a'"),
        "the wait names the holder it waits on: {}",
        waited_on[0]
    );
    held_holder(&waiting, "proj-wait", lease);

    drop(waiting);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn waiting_take_refuses_naming_a_holder_that_keeps_renewing() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wc_wait_renewing");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let renewing = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open the renewing holder"),
    );
    renewing
        .take_writer_claim("proj-renewing", "renewing@host-a", Duration::from_secs(2))
        .await
        .expect("the renewing holder takes the claim");
    let renewal = renewing.spawn_writer_claim_renewal();

    let waiting = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open the waiting holder"),
    );
    let mut waited_on = Vec::new();
    let wait = Duration::from_secs(4);
    let started = tokio::time::Instant::now();
    let refused = waiting
        .take_writer_claim_waiting(
            "proj-renewing",
            "waiting@host-b",
            Duration::from_secs(10),
            wait,
            |refusal| waited_on.push(refusal.to_string()),
        )
        .await
        .expect_err("a claim that keeps renewing outlasts the wait");
    let elapsed = started.elapsed();
    match refused {
        StorageError::Conflict {
            operation, message, ..
        } => {
            assert_eq!(operation, "take_writer_claim");
            assert!(
                message.contains("'renewing@host-a'"),
                "the refusal names the holder: {message}"
            );
        }
        other => panic!("expected Conflict naming the holder, got {other:?}"),
    }
    assert!(
        elapsed >= wait,
        "the take waited {elapsed:?}, less than {wait:?}"
    );
    assert_eq!(waited_on.len(), 1, "{waited_on:?}");
    assert_eq!(waiting.writer_claim_status(), WriterClaimStatus::None);
    assert!(renewing.writer_claim_status().is_held());

    drop(waiting);
    drop(renewing);
    let _ = renewal.await;
    drop_schema(&mut admin).await;
}
