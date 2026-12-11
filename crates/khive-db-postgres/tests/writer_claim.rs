//! Live integration tests for the Postgres single-writer project claim (ADR-228).
//!
//! Each test creates an isolated schema via `fresh_schema` and drops it at the end, and runs
//! cleanly against both direct Postgres and a transaction-mode connection pooler.

#![cfg(feature = "postgres")]

mod common;

use std::time::Duration;

use common::{count, drop_schema, fresh_schema, live_url};
use khive_db_postgres::{
    OpenMode, PostgresStore, PostgresStores, WriterClaimStatus, WRITER_CLAIM_TABLE,
};
use khive_storage::{Entity, EntityStore, StorageError};
use serde_json::json;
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
        .take_writer_claim("proj-alpha", "holder-a", "host-alpha.local", lease)
        .await
        .expect("holder A takes claim");

    let expected_held = WriterClaimStatus::Held {
        project: "proj-alpha".to_owned(),
        holder: "holder-a".to_owned(),
        lease,
    };
    assert_eq!(stores_a.writer_claim_status(), expected_held);
    assert_eq!(stores_a_clone.writer_claim_status(), expected_held);

    let err = stores_b
        .take_writer_claim("proj-alpha", "holder-b", "host-beta.local", lease)
        .await
        .expect_err("second holder must be refused");
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("proj-alpha"), "{message}");
            assert!(message.contains("holder-a"), "{message}");
            assert!(message.contains("host-alpha.local"), "{message}");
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
        .take_writer_claim("proj-one", "holder-a", "host-a", lease)
        .await
        .expect("first claim");
    stores_a
        .take_writer_claim("proj-one", "holder-a", "host-a-updated", lease)
        .await
        .expect("same holder claiming again succeeds");

    stores_b
        .take_writer_claim("proj-two", "holder-b", "host-b", lease)
        .await
        .expect("different project in same schema is independent");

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
        .take_writer_claim("proj-expire", "holder-a", "host-a", lease)
        .await
        .expect("A takes claim");
    stores_a_unit_first
        .take_writer_claim("proj-expire-unit", "holder-a2", "host-a2", lease)
        .await
        .expect("A2 takes claim");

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
        .take_writer_claim("proj-expire", "holder-b", "host-b", Duration::from_secs(10))
        .await
        .expect("B supersedes expired proj-expire");
    let stores_b2 = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B2"),
    );
    stores_b2
        .take_writer_claim(
            "proj-expire-unit",
            "holder-b2",
            "host-b2",
            Duration::from_secs(10),
        )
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
        holder: "holder-a".to_owned(),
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
            holder: "holder-a2".to_owned(),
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
        .take_writer_claim("proj-renew", "holder-a", "host-a", lease)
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
        .take_writer_claim("proj-renew", "holder-b", "host-b", lease)
        .await
        .expect_err("second holder must still be refused while renewal is running");
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("holder-a"), "{message}");
            assert!(message.contains("host-a"), "{message}");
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
        .take_writer_claim("proj-lock", "holder-a", "host-a", lease)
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
            .take_writer_claim("proj-lock", "holder-b", "host-b", Duration::from_secs(10))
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
        .take_writer_claim("proj-release", "holder-a", "host-a", long_lease)
        .await
        .expect("A takes claim");

    stores_a
        .release_writer_claim()
        .await
        .expect("A releases claim");
    assert_eq!(stores_a.writer_claim_status(), WriterClaimStatus::None);

    // Another holder claims immediately without waiting for the 60s lease.
    stores_b
        .take_writer_claim("proj-release", "holder-b", "host-b", long_lease)
        .await
        .expect("B claims immediately after A's release");

    // After release, A holds no claim and behaves as an unclaimed handle (writes without a check).
    let unclaimed_write = sample_entity("after-release-unclaimed");
    stores_a
        .upsert_entity(unclaimed_write.clone())
        .await
        .expect("released handle with no claim writes without check");
    assert!(stores_b
        .get_entity(unclaimed_write.id)
        .await
        .expect("read unclaimed write")
        .is_some());

    // Once A takes a new claim on an independent project, checks resume for that new claim.
    stores_a
        .take_writer_claim(
            "proj-second",
            "holder-a-new",
            "host-a",
            Duration::from_secs(2),
        )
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
        .take_writer_claim("proj-ro", "holder-ro", "host-ro", Duration::from_secs(5))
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
    stores_a
        .take_writer_claim(
            "proj-vanish",
            "holder-a",
            "host-a",
            Duration::from_millis(600),
        )
        .await
        .expect("A takes claim");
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
            holder: "holder-a".to_owned(),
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
