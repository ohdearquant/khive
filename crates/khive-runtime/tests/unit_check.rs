//! A unit check runs inside an entity update's own transaction (ADR-091
//! Amendment 26): its read and its one update commit with the replacement, the
//! companions and the events, or none of them do.

use khive_runtime::atomic_plan::{AffectedRowGuard, PlanStatement};
use khive_runtime::{
    EntityPatch, KhiveRuntime, Namespace, NamespaceToken, RuntimeConfig, RuntimeError, UnitCheck,
    UnitCheckDecision,
};
use khive_storage::{Entity, Event, SqlStatement, SqlValue};
use khive_types::{EventKind, SubstrateKind};
use serde_json::json;

const SPEND: &str = "UPDATE unit_check_counter SET n = n - 1 WHERE id = 'c' AND n = ?1";
const MISS: &str = "UPDATE unit_check_counter SET n = n - 1 WHERE id = 'c' AND n = ?1 + 5";

struct Fixture {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    entity: Entity,
}

impl Fixture {
    async fn new() -> Self {
        let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
            db_path: None,
            events_split: None,
            actor_id: Some("test:unit-check".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        runtime.events(&token).unwrap();
        let mut entity = Entity::new("local", "project", "unit check probe");
        entity.properties = Some(json!({"probe": "before"}));
        let id = entity.id;
        runtime
            .entities(&token)
            .unwrap()
            .upsert_entity(entity)
            .await
            .unwrap();
        let entity = runtime.get_entity(&token, id).await.unwrap();
        let f = Self {
            runtime,
            token,
            entity,
        };
        for sql in [
            "CREATE TABLE unit_check_counter (id TEXT PRIMARY KEY, n INTEGER NOT NULL)",
            "INSERT INTO unit_check_counter (id, n) VALUES ('c', 1)",
            "CREATE TABLE unit_check_companion (id TEXT PRIMARY KEY, n INTEGER NOT NULL)",
            "INSERT INTO unit_check_companion (id, n) VALUES ('c', 0)",
        ] {
            f.runtime
                .sql()
                .writer()
                .await
                .unwrap()
                .execute(SqlStatement {
                    sql: sql.into(),
                    params: Vec::new(),
                    label: None,
                })
                .await
                .unwrap();
        }
        f
    }

    async fn int(&self, sql: &str, params: Vec<SqlValue>) -> i64 {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        match reader
            .query_scalar(SqlStatement {
                sql: sql.into(),
                params,
                label: None,
            })
            .await
            .unwrap()
        {
            Some(SqlValue::Integer(n)) => n,
            other => panic!("{sql}: {other:?}"),
        }
    }

    async fn counter(&self) -> i64 {
        self.int(
            "SELECT n FROM unit_check_counter WHERE id = 'c'",
            Vec::new(),
        )
        .await
    }

    async fn companion(&self) -> i64 {
        self.int(
            "SELECT n FROM unit_check_companion WHERE id = 'c'",
            Vec::new(),
        )
        .await
    }

    async fn events(&self) -> i64 {
        self.int(
            "SELECT COUNT(*) FROM events WHERE target_id = ?1",
            vec![SqlValue::Text(self.entity.id.to_string())],
        )
        .await
    }

    async fn stored(&self) -> Entity {
        self.runtime
            .get_entity(&self.token, self.entity.id)
            .await
            .unwrap()
    }

    async fn untouched(&self) {
        let stored = self.stored().await;
        assert_eq!(stored.properties, Some(json!({"probe": "before"})));
        assert_eq!(stored.version, self.entity.version);
        assert_eq!(self.counter().await, 1, "the check's update rolled back");
        assert_eq!(self.companion().await, 0, "the companion rolled back");
        assert_eq!(self.events().await, 0, "no event was appended");
    }

    fn patch(probe: &str) -> EntityPatch {
        EntityPatch {
            properties: Some(json!({ "probe": probe })),
            ..Default::default()
        }
    }

    fn companions() -> Vec<PlanStatement> {
        vec![PlanStatement {
            statement: SqlStatement {
                sql: "UPDATE unit_check_companion SET n = n + 1 WHERE id = 'c'".into(),
                params: Vec::new(),
                label: Some("unit-check-companion".into()),
            },
            guard: Some(AffectedRowGuard::exactly(1)),
        }]
    }

    fn event(&self) -> Event {
        Event::new(
            "local",
            "update",
            EventKind::EntityUpdated,
            SubstrateKind::Entity,
            "",
        )
        .with_target(self.entity.id)
    }

    async fn update<T: Send + 'static>(
        &self,
        patch: EntityPatch,
        check: UnitCheck<T>,
    ) -> Result<T, RuntimeError> {
        self.runtime
            .update_entity_if_unchanged_with_unit_check(
                &self.token,
                &self.entity,
                patch,
                &[],
                vec![self.event()],
                Self::companions(),
                check,
            )
            .await
            .map(|(_, _, value)| value)
    }
}

/// Reads the counter row and, with `update`, decrements it guarded on the
/// count it read. The value is the count the update leaves.
fn counter_check(update: Option<&'static str>) -> UnitCheck<i64> {
    UnitCheck {
        label: "unit-check-counter",
        read: Box::new(|_| SqlStatement {
            sql: "SELECT n FROM unit_check_counter WHERE id = 'c'".into(),
            params: Vec::new(),
            label: None,
        }),
        decide: Box::new(move |row| {
            let n = row.expect("the counter row").i64("n").unwrap();
            Ok(UnitCheckDecision {
                update: update.map(|sql| SqlStatement {
                    sql: sql.into(),
                    params: vec![SqlValue::Integer(n)],
                    label: None,
                }),
                value: n - 1,
            })
        }),
    }
}

#[tokio::test]
async fn a_check_and_its_update_commit_with_the_entity() {
    let f = Fixture::new().await;
    let left = f
        .update(Fixture::patch("after"), counter_check(Some(SPEND)))
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert_eq!(f.counter().await, 0);
    assert_eq!(f.companion().await, 1);
    assert_eq!(f.stored().await.properties, Some(json!({"probe": "after"})));
    assert!(f.events().await >= 1);
}

#[tokio::test]
async fn a_check_error_rolls_the_whole_unit_back() {
    let f = Fixture::new().await;
    let check = UnitCheck::<i64> {
        label: "unit-check-refusal",
        read: Box::new(|_| SqlStatement {
            sql: "SELECT n FROM unit_check_counter WHERE id = 'c'".into(),
            params: Vec::new(),
            label: None,
        }),
        decide: Box::new(|row| {
            assert!(row.is_some(), "the read ran on the unit's writer");
            Err(RuntimeError::InvalidInput("the check refused".into()))
        }),
    };
    let error = f
        .update(Fixture::patch("after"), check)
        .await
        .expect_err("the check refuses the unit");
    assert!(
        matches!(&error, RuntimeError::InvalidInput(message) if message == "the check refused"),
        "{error:?}"
    );
    f.untouched().await;
    // Nothing of the refused unit is left behind: the same snapshot commits.
    f.update(Fixture::patch("after"), counter_check(Some(SPEND)))
        .await
        .unwrap();
    assert_eq!(f.counter().await, 0);
}

#[tokio::test]
async fn a_check_update_that_misses_its_row_rolls_the_whole_unit_back() {
    let f = Fixture::new().await;
    let error = f
        .update(Fixture::patch("after"), counter_check(Some(MISS)))
        .await
        .expect_err("an update that affects no row refuses the unit");
    let message = error.to_string();
    assert!(message.contains("unit-check-counter"), "{message}");
    assert!(message.contains("updated 0 rows"), "{message}");
    f.untouched().await;
}

#[tokio::test]
async fn now_is_sampled_inside_the_unit_and_passed_to_the_read() {
    let f = Fixture::new().await;
    let check = UnitCheck::<i64> {
        label: "unit-check-clock",
        read: Box::new(|now| SqlStatement {
            sql: "SELECT ?1 AS now".into(),
            params: vec![SqlValue::Integer(now)],
            label: None,
        }),
        decide: Box::new(|row| {
            Ok(UnitCheckDecision {
                update: None,
                value: row.expect("one row").i64("now").unwrap(),
            })
        }),
    };
    let before = chrono::Utc::now().timestamp_micros();
    let now = f.update(Fixture::patch("after"), check).await.unwrap();
    let after = chrono::Utc::now().timestamp_micros();
    assert!(
        (before..=after).contains(&now),
        "{before} <= {now} <= {after}"
    );
}

#[tokio::test]
async fn a_patch_that_changes_nothing_runs_no_check() {
    let f = Fixture::new().await;
    let check = UnitCheck::<i64> {
        label: "unit-check-unreached",
        read: Box::new(|_| panic!("the read must not run")),
        decide: Box::new(|_| panic!("the decision must not run")),
    };
    // No companions, so the refusal is the check's own.
    let error = f
        .runtime
        .update_entity_if_unchanged_with_unit_check(
            &f.token,
            &f.entity,
            EntityPatch::default(),
            &[],
            Vec::new(),
            Vec::new(),
            check,
        )
        .await
        .map(|(_, _, value)| value)
        .expect_err("a check needs a change");
    assert!(
        error.to_string().contains("a unit check requires a change"),
        "{error}"
    );
    f.untouched().await;
}

#[tokio::test]
async fn a_stale_snapshot_refuses_before_the_check_spends() {
    let f = Fixture::new().await;
    f.runtime
        .update_entity_if_unchanged_with_unit_writes(
            &f.token,
            &f.entity,
            Fixture::patch("winner"),
            &[],
            Vec::new(),
            Vec::new(),
        )
        .await
        .unwrap();
    let error = f
        .update(Fixture::patch("after"), counter_check(Some(SPEND)))
        .await
        .expect_err("the snapshot is stale");
    assert!(
        error.to_string().contains("changed concurrently"),
        "{error}"
    );
    assert_eq!(f.counter().await, 1);
    assert_eq!(f.companion().await, 0);
    assert_eq!(
        f.stored().await.properties,
        Some(json!({"probe": "winner"}))
    );
}
