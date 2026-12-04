use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use khive_db::StatementStartObservation;
use rusqlite::Connection;

use super::*;
use crate::secret_gate_finalizer::{
    entity_admission::fixture as manifest_fixture,
    faults,
    manifest::{fixture::TestOnlyManifestFixture, RuntimeFieldScope},
};
use crate::{DomainDisposition, RuntimeConfig};

const KEY: &str = "contested";
const OTHER_KEY: &str = "other";
const ATTEMPTS: usize = 3;
const WAIT: Duration = Duration::from_secs(5);

struct Fixture {
    rt: KhiveRuntime,
    token: NamespaceToken,
    peer: Connection,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = crate::test_process::private_tempdir_builder()
            .tempdir()
            .unwrap();
        let path = dir.path().join("contention.db");
        let rt = KhiveRuntime::new_for_test(RuntimeConfig {
            db_path: Some(path.clone()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let peer = Connection::open(path).unwrap();
        peer.busy_timeout(WAIT).unwrap();
        let journal: String = peer
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "wal", "uncommitted peer claim stays invisible");
        Self {
            rt,
            token: tok(&format!("entity-key-contention-{}", Uuid::new_v4())),
            peer,
            _dir: dir,
        }
    }

    fn namespace(&self) -> &str {
        self.token.namespace().as_str()
    }

    async fn create(&self, name: &str) -> RuntimeResult<KeyedEntityCreate> {
        self.rt
            .create_keyed_entity_with_post_commit_report(
                &self.token,
                "concept",
                KEY,
                None,
                name,
                None,
                None,
                vec![],
                &EntityAliasChange::replace(&["Contention fixture alias".into()]).unwrap(),
            )
            .await
    }

    async fn create_deleted(&self, name: &str, second_key: bool) -> Entity {
        let entity = created(self.create(name).await.unwrap());
        if second_key {
            assert!(matches!(
                self.rt
                    .add_entity_key(&self.token, entity.id, OTHER_KEY)
                    .await
                    .unwrap(),
                crate::EntityKeyAdd::Added { .. }
            ));
        }
        assert!(self
            .rt
            .delete_entity(&self.token, entity.id, false)
            .await
            .unwrap());
        self.tombstone(entity.id).await
    }

    async fn tombstone(&self, id: Uuid) -> Entity {
        let entity = self
            .rt
            .get_entity_including_deleted(&self.token, id)
            .await
            .unwrap()
            .expect("tombstone remains");
        assert!(entity.deleted_at.is_some());
        entity
    }

    async fn holder(&self, key: &str) -> Option<Uuid> {
        holder_id(&self.rt, &self.token, "concept", key).await
    }

    fn observation(&self) -> StatementStartObservation {
        self.rt
            .backend()
            .pool()
            .observe_test_statement_starts(512)
            .unwrap()
    }

    // Exercise the real restore/delete triggers for the competing entity in
    // the test-owned database. The peer does not use the subject runtime pool.
    fn set_peer_deleted_at(&self, peer: Uuid, deleted_at: Option<i64>) {
        assert_eq!(
            self.peer
                .execute(
                    "UPDATE entities SET deleted_at = ?1, version = version + 1
                     WHERE id = ?2 AND namespace = ?3",
                    rusqlite::params![deleted_at, peer.to_string(), self.namespace()],
                )
                .unwrap(),
            1
        );
    }

    fn held_key_count(&self, peer: Uuid) -> i64 {
        self.peer
            .query_row(
                "SELECT COUNT(*) FROM entity_keys
                 WHERE entity_id = ?1 AND released_at IS NULL",
                [peer.to_string()],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn effects(&self) -> [i64; 6] {
        [
            "SELECT COUNT(*) FROM entities WHERE namespace = ?1",
            "SELECT COUNT(*) FROM entity_keys WHERE namespace = ?1",
            "SELECT COUNT(*) FROM entity_aliases WHERE namespace = ?1",
            "SELECT COUNT(*) FROM fts_entities WHERE namespace = ?1",
            "SELECT COUNT(*) FROM pending_entity_indexes WHERE namespace = ?1",
            "SELECT COUNT(*) FROM events WHERE namespace = ?1 AND verb = 'create'",
        ]
        .map(|sql| {
            self.peer
                .query_row(sql, [self.namespace()], |row| row.get(0))
                .unwrap()
        })
    }

    fn assert_record_write_audit(&self) {
        let (target, payload): (String, String) = self
            .peer
            .query_row(
                "SELECT target_id, payload FROM events
                 WHERE namespace = ?1 AND verb = 'create' AND outcome = 'error'",
                [self.namespace()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("failed finalization retains its existing audit");
        let event: serde_json::Value = serde_json::from_str(&payload).unwrap();
        let diagnostic = event["diagnostic_id"].as_str().unwrap();
        assert!(Uuid::parse_str(&target).is_ok());
        assert!(Uuid::parse_str(diagnostic).is_ok());
        assert_eq!(
            payload,
            json!({
                "mechanism": "content-sha256-manifest-v1",
                "outcome": "record-write-failed",
                "diagnostic_id": diagnostic,
                "record_id": target,
                "entry_point": "entity.create",
                "failure_class": "RecordWrite",
            })
            .to_string()
        );
        assert_eq!(self.effects()[5] - self.create_success_events(), 1);
    }

    fn create_success_events(&self) -> i64 {
        self.peer
            .query_row(
                "SELECT COUNT(*) FROM events
                 WHERE namespace = ?1 AND verb = 'create' AND outcome = 'success'",
                [self.namespace()],
                |row| row.get(0),
            )
            .unwrap()
    }

    async fn lose_claim<T>(
        &self,
        observation: &StatementStartObservation,
        mut request: Pin<&mut impl Future<Output = T>>,
        peer: Uuid,
        attempt: usize,
        release: bool,
    ) {
        self.peer.execute_batch("BEGIN IMMEDIATE").unwrap();
        self.set_peer_deleted_at(peer, None);
        assert_eq!(self.held_key_count(peer), 1);
        assert_eq!(self.holder(KEY).await, None);

        // Let the request see vacancy and get as far as starting its write.
        // SQLite will wait for the peer's transaction before letting it in.
        tokio::time::timeout(WAIT, async {
            while count_sql(observation, "BEGIN IMMEDIATE") < attempt {
                assert!(matches!(
                    poll_fn(|cx| Poll::Ready(request.as_mut().poll(cx))).await,
                    Poll::Pending
                ));
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("request reached its writer transaction");
        self.peer.execute_batch("COMMIT").unwrap();

        // Do not poll the request again before its writer refused and rolled
        // back. Otherwise its next lookup could legitimately see the holder.
        tokio::time::timeout(WAIT, async {
            while count_sql(observation, "ROLLBACK") < attempt {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("writer rolled back the lost claim");
        if release {
            self.set_peer_deleted_at(peer, Some(1));
            assert_eq!(self.held_key_count(peer), 0);
        }
    }
}

fn count_sql(observation: &StatementStartObservation, sql: &str) -> usize {
    observation
        .started_statements()
        .unwrap()
        .iter()
        .filter(|statement| statement.sql == sql)
        .count()
}

async fn three_create_losses(
    fixture: &Fixture,
    wanted: &str,
    peer: Uuid,
    release_last: bool,
) -> RuntimeResult<KeyedEntityCreate> {
    let observation = fixture.observation();
    let mut request = Box::pin(fixture.create(wanted));
    for attempt in 1..=ATTEMPTS {
        fixture
            .lose_claim(
                &observation,
                request.as_mut(),
                peer,
                attempt,
                attempt != ATTEMPTS || release_last,
            )
            .await;
    }
    let outcome = tokio::time::timeout(WAIT, request).await.unwrap();
    assert_eq!(count_sql(&observation, "BEGIN IMMEDIATE"), ATTEMPTS);
    assert_eq!(count_sql(&observation, "ROLLBACK"), ATTEMPTS);
    assert_eq!(
        observation
            .started_statements()
            .unwrap()
            .iter()
            .filter(|statement| statement.sql.starts_with("INSERT INTO entity_keys"))
            .count(),
        ATTEMPTS,
        "each attempt reached the actual key claim"
    );
    outcome
}

#[tokio::test]
async fn create_replays_matching_holder_after_three_lost_claims() {
    let fixture = Fixture::new();
    let peer = fixture.create_deleted("Matching name", false).await;
    let before = fixture.effects();
    let outcome = three_create_losses(&fixture, "Matching name", peer.id, false)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        KeyedEntityCreate::Replayed { entity } if entity.id == peer.id
    ));
    assert_eq!(fixture.effects(), before);
}

#[tokio::test]
async fn create_reports_conflict_with_differing_holder_after_three_lost_claims() {
    let fixture = Fixture::new();
    let peer = fixture.create_deleted("Peer name", false).await;
    let before = fixture.effects();
    let outcome = three_create_losses(&fixture, "Requested name", peer.id, false)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        KeyedEntityCreate::Conflict { existing_id } if existing_id == peer.id
    ));
    assert_eq!(fixture.effects(), before);
}

#[tokio::test]
async fn create_reports_retryable_no_commit_when_third_holder_released() {
    let fixture = Fixture::new();
    let peer = fixture.create_deleted("Peer name", false).await;
    let before = fixture.effects();
    let error = three_create_losses(&fixture, "Requested name", peer.id, true)
        .await
        .expect_err("third lost claim exhausts the request");
    assert_eq!(fixture.holder(KEY).await, None);
    assert_eq!(fixture.effects(), before, "loser leaves no domain effects");
    let wire = crate::error_projection::runtime_error_value(error, DomainDisposition::Unknown);
    assert_eq!(wire["kind"], "unavailable", "{wire}");
    assert_eq!(wire["details"]["reason"], "entity_key_contention", "{wire}");
    assert_eq!(wire["retryable"], true, "{wire}");
    assert_eq!(wire["domain_disposition"], "not_committed", "{wire}");
    assert!(wire["code"].is_null(), "{wire}");

    // A new request can claim normally after the peer releases.
    let created = created(fixture.create("Requested name").await.unwrap());
    assert_eq!(fixture.holder(KEY).await, Some(created.id));
}

#[tokio::test]
async fn restore_retries_after_writer_witnesses_a_released_competing_key() {
    let fixture = Fixture::new();
    let tombstone = fixture.create_deleted("Restored name", true).await;
    let peer = fixture.create_deleted("Peer name", false).await;
    let observation = fixture.observation();
    let mut request = Box::pin(fixture.rt.restore_entity(&fixture.token, tombstone.id));
    fixture
        .lose_claim(&observation, request.as_mut(), peer.id, 1, true)
        .await;

    let (restored, did_restore) = tokio::time::timeout(WAIT, request)
        .await
        .unwrap()
        .unwrap()
        .expect("original tombstone still exists");
    assert!(did_restore);
    assert_eq!(restored.version, tombstone.version + 1);
    assert!(restored.deleted_at.is_none());
    assert_eq!(count_sql(&observation, "ROLLBACK"), 1);
    assert_eq!(fixture.holder(KEY).await, Some(tombstone.id));
    assert_eq!(fixture.holder(OTHER_KEY).await, Some(tombstone.id));
}

#[tokio::test]
async fn restore_exhaustion_names_the_writer_witness_after_the_third_release() {
    let fixture = Fixture::new();
    let tombstone = fixture.create_deleted("Restored name", true).await;
    let peer = fixture.create_deleted("Peer name", false).await;
    let before = fixture.effects();
    let observation = fixture.observation();
    let mut request = Box::pin(fixture.rt.restore_entity_with_key_disclosure(
        &fixture.token,
        tombstone.id,
        &|kind| kind == "concept",
    ));
    for attempt in 1..=ATTEMPTS {
        fixture
            .lose_claim(&observation, request.as_mut(), peer.id, attempt, true)
            .await;
    }
    let error = tokio::time::timeout(WAIT, request)
        .await
        .unwrap()
        .expect_err("three actual losses leave the tombstone");
    assert_eq!(count_sql(&observation, "BEGIN IMMEDIATE"), ATTEMPTS);
    assert_eq!(count_sql(&observation, "ROLLBACK"), ATTEMPTS);
    assert_eq!(reason(&error), Some("restore_key_conflict"), "{error:?}");
    assert_eq!(
        taken_keys(&error),
        json!([{"kind": "concept", "key": KEY, "existing_id": peer.id.to_string()}])
    );
    assert_eq!(fixture.holder(KEY).await, None);
    assert_eq!(fixture.holder(OTHER_KEY).await, None);
    assert_eq!(
        fixture.tombstone(tombstone.id).await.version,
        tombstone.version
    );
    assert_eq!(fixture.effects(), before);

    // A terminal writer witness without any keys cannot name a conflict.
    let fallback = exhausted_entity_restore(tombstone.id, &[], &|_| false);
    let wire = crate::error_projection::runtime_error_value(fallback, DomainDisposition::Unknown);
    assert_eq!(wire["kind"], "unavailable", "{wire}");
    assert_eq!(wire["details"]["reason"], "entity_key_contention", "{wire}");
    assert_eq!(wire["retryable"], true, "{wire}");
    assert_eq!(wire["domain_disposition"], "not_committed", "{wire}");
    assert!(wire["details"].get("taken_keys").is_none(), "{wire}");
}

#[tokio::test]
async fn exempt_create_retries_the_proven_key_loss_and_preserves_failure_audit() {
    let fixture = Fixture::new();
    let peer = fixture.create_deleted("Peer name", false).await;
    let manifest = TestOnlyManifestFixture::for_scope(RuntimeFieldScope::NameDescription);
    let _manifest = manifest_fixture::install(fixture.namespace(), manifest.snapshot());
    let observation = fixture.observation();
    let mut request = Box::pin(fixture.create(manifest.exact_value()));
    fixture
        .lose_claim(&observation, request.as_mut(), peer.id, 1, true)
        .await;

    let entity = created(tokio::time::timeout(WAIT, request).await.unwrap().unwrap());
    assert_eq!(fixture.holder(KEY).await, Some(entity.id));
    assert_eq!(count_sql(&observation, "ROLLBACK"), 1);
    fixture.assert_record_write_audit();
}

#[tokio::test]
async fn exempt_create_never_retries_unrelated_finalization_failure() {
    let fixture = Fixture::new();
    let peer = fixture.create_deleted("Peer name", false).await;
    let before = fixture.effects();
    let manifest = TestOnlyManifestFixture::for_scope(RuntimeFieldScope::NameDescription);
    let _manifest = manifest_fixture::install(fixture.namespace(), manifest.snapshot());
    let _fault = faults::arm_record_write_fail(fixture.namespace());
    let observation = fixture.observation();
    let mut request = Box::pin(fixture.create(manifest.exact_value()));
    fixture
        .lose_claim(&observation, request.as_mut(), peer.id, 1, false)
        .await;

    let error = tokio::time::timeout(WAIT, request)
        .await
        .unwrap()
        .expect_err("a non-key write failure stays a finalization failure");
    assert!(
        matches!(error, RuntimeError::Internal(ref message)
        if message.contains("entity finalization rolled back: entity-manifest-finalization failed in storage")
            && !message.contains("entity manifest finalization failed at RecordWrite")),
        "{error:?}"
    );
    assert_eq!(fixture.holder(KEY).await, Some(peer.id));
    assert_eq!(count_sql(&observation, "ROLLBACK"), 1);
    assert_eq!(
        fixture.effects()[..5],
        before[..5],
        "no domain row committed"
    );
    fixture.assert_record_write_audit();
}
