//! Live tests for `PgWriteUnit` and registered owner statements against both Postgres and a
//! transaction-mode pooler.

#![cfg(feature = "postgres")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use common::{count, drop_schema, fresh_schema, live_url, take_test_claim};
use khive_db_postgres::{OpenMode, PoolStatus, PostgresStore, PostgresStores};
use khive_storage::note::NoteKeyAssignOutcome;
use khive_storage::{
    DeleteMode, Edge, EdgeRelation, Entity, EntityFilter, EntityStore, Event, EventOutcome,
    EventStore, GraphStore, LinkId, Note, NoteStore, PackPostgresMigration, PageRequest,
    PostgresUrl, SqlValue, StorageCapability, StorageError, SubstrateKind,
};
use khive_types::EventKind;
use serde_json::json;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Notify};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

const ALPHA_MIGRATIONS: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "alpha_init",
    text: "\
        CREATE TABLE {schema}.alpha_items (
            id TEXT PRIMARY KEY,
            label TEXT NOT NULL,
            flag BOOLEAN,
            count_val BIGINT,
            score DOUBLE PRECISION,
            raw_bytes BYTEA,
            meta JSONB,
            ref_id UUID,
            ts TIMESTAMPTZ
        );
        CREATE VIEW {schema}.alpha_item_labels AS
            SELECT id, label FROM {schema}.alpha_items;",
}];

const BETA_MIGRATIONS: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "beta_init",
    text: "CREATE TABLE {schema}.beta_records (id TEXT PRIMARY KEY, body TEXT NOT NULL);",
}];

fn sample_entity(name: &str) -> Entity {
    Entity {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "concept".to_owned(),
        entity_type: Some("term".to_owned()),
        name: name.to_owned(),
        description: Some("sample".to_owned()),
        properties: Some(json!({"source": "write_unit"})),
        tags: vec!["unit".to_owned()],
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

fn sample_note(external_id: Option<&str>) -> Note {
    Note {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "observation".to_owned(),
        status: "active".to_owned(),
        name: Some("note".to_owned()),
        content: "body".to_owned(),
        salience: Some(0.5),
        decay_factor: Some(0.95),
        expires_at: None,
        properties: external_id.map(|ext| {
            json!({
                "external_id": ext,
                "channel_kind": "test",
                "channel_slug": "main"
            })
        }),
        created_at: 2_000,
        updated_at: 2_000,
        deleted_at: None,
        key: None,
        version: 1,
    }
}

fn sample_edge(source: Uuid, target: Uuid) -> Edge {
    let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
    Edge {
        id: LinkId::from(Uuid::new_v4()),
        namespace: "default".to_owned(),
        source_id: source,
        target_id: target,
        relation: EdgeRelation::Supports,
        weight: 1.0,
        created_at: now,
        updated_at: now,
        deleted_at: None,
        metadata: Some(json!({"via": "unit"})),
        target_backend: None,
    }
}

fn sample_event(target: Uuid) -> Event {
    Event {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        verb: "create".to_owned(),
        substrate: SubstrateKind::Entity,
        actor: "tester".to_owned(),
        kind: EventKind::EntityCreated,
        outcome: EventOutcome::Success,
        payload: json!({"target_id": target.to_string()}),
        payload_schema_version: 1,
        profile_state_version: None,
        duration_us: 10,
        target_id: Some(target),
        session_id: None,
        aggregate_kind: None,
        aggregate_id: None,
        created_at: 3_000,
        op_index: None,
        ref_resolution: None,
    }
}

fn pg_error(error: &StorageError) -> Option<&tokio_postgres::Error> {
    match error {
        StorageError::Driver { source, .. } => source.downcast_ref::<tokio_postgres::Error>(),
        _ => None,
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

#[tokio::test]
async fn entity_reads_parse_merge_ids_while_export_preserves_their_spelling() {
    use khive_storage::transfer::parse_ndjson;

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_entity");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .unwrap(),
    );
    take_test_claim(&stores, "wu-entity", "holder").await;
    let live = Uuid::new_v4();
    let gone = Uuid::new_v4();
    let event = Uuid::new_v4();
    let raw_event = event.simple().to_string().to_ascii_uppercase();
    let seed = admin.write_transaction("seed").await.unwrap();
    seed.batch_execute(&format!(
        r#"INSERT INTO "{schema}".entities
               (id, namespace, kind, name, properties, tags, created_at, updated_at,
                deleted_at, merged_into, merge_event_id, content_ref)
           VALUES ('{live}', 'ns', 'concept', 'Live', '{{"x":1}}', '["one"]', 10, 20,
                   NULL, NULL, NULL, 'sha256:abc'),
                  ('{gone}', 'ns', 'concept', 'Old', NULL, '[]', 1, 2,
                   3, '{live}', '{raw_event}', NULL);
           INSERT INTO "{schema}".entity_aliases (namespace, entity_id, alias, origin, created_at)
           VALUES ('ns', '{live}', 'Old', 'merge', 4);"#
    ))
    .await
    .unwrap();
    seed.commit().await.unwrap();

    let unit = stores.write_unit().await.unwrap();
    let current = unit.get_entity(live).await.unwrap().unwrap();
    let merged = unit
        .get_entity_including_deleted(gone)
        .await
        .unwrap()
        .unwrap();
    unit.commit().await.unwrap();
    assert_eq!(current.aliases[0].alias, "Old");
    assert_eq!(current.properties, Some(json!({"x":1})));
    assert_eq!(current.tags, ["one"]);
    assert_eq!(current.content_ref.as_deref(), Some("sha256:abc"));
    assert_eq!((merged.version, merged.deleted_at), (1, Some(3)));
    assert_eq!(merged.merged_into, Some(live));
    assert_eq!(merged.merge_event_id, Some(event));
    assert!(merged.properties.is_none() && merged.aliases.is_empty());

    let export = parse_ndjson(&stores.export_ndjson().await.unwrap()).unwrap();
    assert_eq!(export.aliases.len(), 1);
    assert_eq!(export.aliases[0].alias, "Old");
    assert_eq!(export.entities.len(), 2);
    let by_id = |id: Uuid| {
        let id = id.to_string();
        export.entities.iter().find(|e| e.id == id).unwrap()
    };
    let row = by_id(live);
    assert_eq!(row.properties, current.properties);
    assert_eq!(row.tags, current.tags);
    assert_eq!(row.content_ref, current.content_ref);
    let row = by_id(gone);
    assert_eq!(row.deleted_at, merged.deleted_at);
    assert_eq!(row.merged_into, Some(live.to_string()));
    assert_eq!(row.merge_event_id.as_deref(), Some(raw_event.as_str()));

    let tx = admin.write_transaction("corrupt_tags").await.unwrap();
    tx.batch_execute(&format!(
        r#"UPDATE "{schema}".entities SET tags = '[1]', version = 2 WHERE id = '{live}'"#
    ))
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let read = stores.get_entity(live).await.unwrap_err();
    let export = stores.export_ndjson().await.unwrap_err();
    assert_eq!(read.capability(), Some(StorageCapability::Entities));
    assert_eq!(export.capability(), Some(StorageCapability::Sql));
    assert!(read.to_string().contains("get_entity: entities.tags:"));
    assert!(export.to_string().contains("export_ndjson: entities.tags:"));
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn entity_and_owned_row_roll_back_on_drop_and_persist_on_commit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_atomic");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open store");
    let stores = PostgresStores::new(store);
    take_test_claim(&stores, "wu-atomic", "holder").await;
    let alpha = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                (
                    "insert_item",
                    "INSERT INTO {schema}.alpha_items (id, label) VALUES (?1, ?2)",
                ),
                (
                    "select_item",
                    "SELECT id, label FROM {schema}.alpha_item_labels WHERE id = ?1",
                ),
            ],
        )
        .await
        .expect("register alpha");
    let insert_item = alpha.get("insert_item").expect("insert_item handle");
    let select_item = alpha.get("select_item").expect("select_item handle");

    // 1. Write an entity and an owned row in one unit, then drop without committing.
    let rolled_back_entity = sample_entity("rolled-back");
    let rolled_back_id = rolled_back_entity.id;
    {
        let unit = stores.write_unit().await.expect("open unit");
        unit.upsert_entity(rolled_back_entity)
            .await
            .expect("upsert entity in unit");
        let affected = unit
            .execute_owned(
                insert_item,
                &[
                    SqlValue::Text("rb-1".to_owned()),
                    SqlValue::Text("dropped".to_owned()),
                ],
            )
            .await
            .expect("insert owned row in unit");
        assert_eq!(affected, 1);
        // Drop without commit.
    }

    assert!(
        stores
            .get_entity(rolled_back_id)
            .await
            .expect("get entity after drop")
            .is_none(),
        "entity must be absent after unit drop"
    );
    let rows = stores
        .query_owned(select_item, &[SqlValue::Text("rb-1".to_owned())])
        .await
        .expect("query owned after drop");
    assert!(
        rows.is_empty(),
        "owned row must be absent after unit drop, got {rows:?}"
    );

    // 2. Write an entity and an owned row in a second unit and commit.
    let committed_entity = sample_entity("committed");
    let committed_id = committed_entity.id;
    {
        let unit = stores.write_unit().await.expect("open second unit");
        unit.upsert_entity(committed_entity)
            .await
            .expect("upsert entity in committed unit");
        let affected = unit
            .execute_owned(
                insert_item,
                &[
                    SqlValue::Text("ok-1".to_owned()),
                    SqlValue::Text("persisted".to_owned()),
                ],
            )
            .await
            .expect("insert owned row in committed unit");
        assert_eq!(affected, 1);
        unit.commit().await.expect("commit unit");
    }

    let fetched = stores
        .get_entity(committed_id)
        .await
        .expect("get entity after commit")
        .expect("entity must be present after commit");
    assert_eq!(fetched.name, "committed");

    let rows = stores
        .query_owned(select_item, &[SqlValue::Text("ok-1".to_owned())])
        .await
        .expect("query owned after commit");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text("id").expect("id"), "ok-1");
    assert_eq!(rows[0].text("label").expect("label"), "persisted");

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn calls_inside_one_unit_see_uncommitted_writes_while_second_connection_does_not() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_vis");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let stores1 = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open store 1"),
    );
    take_test_claim(&stores1, "wu-vis", "holder").await;
    let stores2 = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open store 2"),
    );

    let alpha = stores1
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                (
                    "insert_item",
                    "INSERT INTO {schema}.alpha_items (id, label) VALUES (?1, ?2)",
                ),
                (
                    "select_item",
                    "SELECT id, label FROM {schema}.alpha_items WHERE id = ?1",
                ),
            ],
        )
        .await
        .expect("register alpha");
    let insert_item = alpha.get("insert_item").expect("insert_item");
    let select_item = alpha.get("select_item").expect("select_item");

    let entity = sample_entity("in-flight");
    let entity_id = entity.id;

    let unit = stores1.write_unit().await.expect("begin unit");
    unit.upsert_entity(entity).await.expect("upsert in unit");
    unit.execute_owned(
        insert_item,
        &[
            SqlValue::Text("vis-1".to_owned()),
            SqlValue::Text("pending".to_owned()),
        ],
    )
    .await
    .expect("execute_owned in unit");

    // Second call inside the same unit sees the entity and the owned row before commit.
    let in_unit_entity = unit
        .get_entity(entity_id)
        .await
        .expect("read entity in unit")
        .expect("unit must see its own uncommitted entity");
    assert_eq!(in_unit_entity.name, "in-flight");

    let in_unit_rows = unit
        .query_owned(select_item, &[SqlValue::Text("vis-1".to_owned())])
        .await
        .expect("query_owned in unit");
    assert_eq!(in_unit_rows.len(), 1);
    assert_eq!(in_unit_rows[0].text("label").expect("label"), "pending");

    // A second independent connection sees neither write before commit.
    assert!(
        stores2
            .get_entity(entity_id)
            .await
            .expect("second connection entity read")
            .is_none(),
        "second connection must not see uncommitted entity"
    );
    let outside_rows = stores2
        .query_owned(select_item, &[SqlValue::Text("vis-1".to_owned())])
        .await
        .expect("second connection query_owned");
    assert!(
        outside_rows.is_empty(),
        "second connection must not see uncommitted owned row"
    );

    unit.commit().await.expect("commit");

    // After commit, the second connection sees both.
    let committed = stores2
        .get_entity(entity_id)
        .await
        .expect("second connection entity read after commit")
        .expect("second connection must see committed entity");
    assert_eq!(committed.name, "in-flight");

    let committed_rows = stores2
        .query_owned(select_item, &[SqlValue::Text("vis-1".to_owned())])
        .await
        .expect("second connection query_owned after commit");
    assert_eq!(committed_rows.len(), 1);
    assert_eq!(committed_rows[0].text("label").expect("label"), "pending");

    drop(stores1);
    drop(stores2);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn registration_refuses_other_owners_table_and_other_schema_and_unapplied_migrations() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_reg");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");
    admin
        .apply_pack_migrations("beta", BETA_MIGRATIONS)
        .await
        .expect("apply beta");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );

    // 1. Statement naming beta's table in the same schema refuses whole registration, naming both.
    let err = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                ("good", "SELECT id FROM {schema}.alpha_items"),
                ("reads_beta", "SELECT id FROM {schema}.beta_records"),
            ],
        )
        .await
        .expect_err("must refuse other owner's table");
    match &err {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            message,
            ..
        } => {
            assert!(message.contains("reads_beta"), "{message}");
            assert!(message.contains("beta_records"), "{message}");
        }
        other => panic!("expected InvalidInput refusal, got {other:?}"),
    }

    // 2. Statement naming a core table not created by alpha's migrations refuses.
    let err = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[("reads_core", "SELECT id FROM {schema}.entities")],
        )
        .await
        .expect_err("must refuse core table");
    let msg = err.to_string();
    assert!(msg.contains("reads_core"), "{msg}");
    assert!(msg.contains("entities"), "{msg}");

    // 3. Statement naming another schema refuses, naming statement and offending name.
    let err = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[(
                "cross_schema",
                "SELECT id FROM other_schema.secret_rows WHERE id = ?1",
            )],
        )
        .await
        .expect_err("must refuse another schema");
    let msg = err.to_string();
    assert!(msg.contains("cross_schema"), "{msg}");
    assert!(msg.contains("other_schema.secret_rows"), "{msg}");

    // 4. Unapplied / mismatched migration refuses at ledger verification.
    let err = stores
        .register_owner_statements(
            "gamma",
            BETA_MIGRATIONS,
            &[("read_beta", "SELECT id FROM {schema}.beta_records")],
        )
        .await
        .expect_err("must refuse unapplied owner migrations");
    assert!(
        matches!(err, StorageError::Conflict { .. }),
        "expected ledger conflict refusal, got {err:?}"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn handle_registered_on_one_schema_refuses_on_another_schema() {
    let Some(url) = live_url() else { return };
    let schema_a = fresh_schema("wu_bind_a");
    let schema_b = fresh_schema("wu_bind_b");

    let mut admin_a = PostgresStore::open(&url, &schema_a, OpenMode::ReadWrite)
        .await
        .expect("open admin_a");
    admin_a
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha on a");
    let mut admin_b = PostgresStore::open(&url, &schema_b, OpenMode::ReadWrite)
        .await
        .expect("open admin_b");
    admin_b
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha on b");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema_a, OpenMode::ReadWrite)
            .await
            .expect("open stores_a"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema_b, OpenMode::ReadWrite)
            .await
            .expect("open stores_b"),
    );
    take_test_claim(&stores_b, "wu-bind-b", "holder").await;

    let stmts_a = stores_a
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                (
                    "insert_item",
                    "INSERT INTO {schema}.alpha_items (id, label) VALUES (?1, ?2)",
                ),
                ("select_all", "SELECT id, label FROM {schema}.alpha_items"),
            ],
        )
        .await
        .expect("register on a");
    let insert_a = stmts_a.get("insert_item").expect("insert_a");
    let select_a = stmts_a.get("select_all").expect("select_a");

    // Refuses on PostgresStores::query_owned for schema_b.
    let err = stores_b
        .query_owned(select_a, &[])
        .await
        .expect_err("must refuse handle on another schema");
    assert!(
        matches!(err, StorageError::InvalidInput { .. }),
        "expected InvalidInput, got {err:?}"
    );

    // Refuses on PgWriteUnit::execute_owned and query_owned for schema_b.
    let unit_b = stores_b.write_unit().await.expect("open unit_b");
    let err = unit_b
        .execute_owned(
            insert_a,
            &[
                SqlValue::Text("x".to_owned()),
                SqlValue::Text("y".to_owned()),
            ],
        )
        .await
        .expect_err("must refuse execute_owned handle on another schema");
    assert!(
        matches!(err, StorageError::InvalidInput { .. }),
        "expected InvalidInput, got {err:?}"
    );
    let err = unit_b
        .query_owned(select_a, &[])
        .await
        .expect_err("must refuse query_owned handle on another schema");
    assert!(
        matches!(err, StorageError::InvalidInput { .. }),
        "expected InvalidInput, got {err:?}"
    );
    drop(unit_b);

    drop(stores_a);
    drop(stores_b);
    drop_schema(&mut admin_a).await;
    drop_schema(&mut admin_b).await;
}

#[tokio::test]
async fn write_unit_on_read_only_store_refuses_without_touching_client_or_server() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_ro");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    // Route a read-only store through a local TCP forwarder so we can close the underlying TCP
    // connection after open and prove `write_unit()` refuses before touching the client/server.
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
    let ro_stores = PostgresStores::new(
        PostgresStore::open(&proxy_url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only store via proxy"),
    );

    // Confirm reads work while the proxy connection is open.
    assert!(ro_stores
        .get_entity(Uuid::new_v4())
        .await
        .expect("read while connected")
        .is_none());

    // Deliberately sever the TCP connection to Postgres.
    let _ = shutdown_tx.send(());
    let _ = proxy_task.await;

    // Confirm a real database read now fails with a driver/connection error.
    let read_err = ro_stores
        .get_entity(Uuid::new_v4())
        .await
        .expect_err("read must fail once connection is closed");
    assert!(
        matches!(read_err, StorageError::Driver { .. }),
        "expected Driver error on closed connection, got {read_err:?}"
    );

    // Calling write_unit() on the read-only store still returns the read-only Unsupported refusal
    // (same refusal kind as upsert_entity) without touching the closed client or sending BEGIN.
    let unit_err = ro_stores
        .write_unit()
        .await
        .expect_err("write_unit on read-only store must refuse");
    let upsert_err = ro_stores
        .upsert_entity(sample_entity("blocked"))
        .await
        .expect_err("upsert_entity on read-only store must refuse");

    match (&unit_err, &upsert_err) {
        (
            StorageError::Unsupported {
                capability: StorageCapability::Sql,
                operation: unit_op,
                message: unit_msg,
            },
            StorageError::Unsupported {
                capability: StorageCapability::Sql,
                message: upsert_msg,
                ..
            },
        ) => {
            assert_eq!(unit_op, "write_unit");
            assert_eq!(unit_msg, upsert_msg);
        }
        other => panic!("expected matching read-only Unsupported refusals, got {other:?}"),
    }

    drop(ro_stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn unqualified_table_name_fails_to_resolve_under_search_path_pg_catalog() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_spath");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "wu-spath", "holder").await;
    let alpha = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                ("unqualified", "SELECT count(*) FROM alpha_items"),
                ("qualified", "SELECT count(*) FROM {schema}.alpha_items"),
                ("check_path", "SELECT current_setting('search_path') AS sp"),
            ],
        )
        .await
        .expect("register statements");
    let unqualified = alpha.get("unqualified").expect("unqualified");
    let qualified = alpha.get("qualified").expect("qualified");
    let check_path = alpha.get("check_path").expect("check_path");

    // Inside PgWriteUnit: search_path is pg_catalog and unqualified alpha_items fails as 42P01.
    {
        let unit = stores.write_unit().await.expect("open unit");
        let rows = unit.query_owned(check_path, &[]).await.expect("check path");
        assert_eq!(rows[0].text("sp").expect("sp"), "pg_catalog");

        let err = unit
            .query_owned(unqualified, &[])
            .await
            .expect_err("unqualified table must fail to resolve in write unit");
        assert_eq!(
            pg_error(&err).and_then(|pg| pg.code()),
            Some(&SqlState::UNDEFINED_TABLE),
            "expected SQLSTATE 42P01 undefined_table, got {err:?}"
        );
        // Drop aborted unit; rollback must restore the connection cleanly.
    }

    // Outside a unit, PostgresStores::query_owned uses the same search_path rule.
    let rows = stores
        .query_owned(check_path, &[])
        .await
        .expect("check path outside unit");
    assert_eq!(rows[0].text("sp").expect("sp"), "pg_catalog");

    let err = stores
        .query_owned(unqualified, &[])
        .await
        .expect_err("unqualified table must fail to resolve in PostgresStores::query_owned");
    assert_eq!(
        pg_error(&err).and_then(|pg| pg.code()),
        Some(&SqlState::UNDEFINED_TABLE),
        "expected SQLSTATE 42P01 undefined_table, got {err:?}"
    );

    // Qualified statement succeeds cleanly after both failures.
    let rows = stores
        .query_owned(qualified, &[])
        .await
        .expect("qualified query succeeds");
    assert_eq!(rows[0].i64("count").expect("count"), 0);

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn all_store_traits_and_sql_value_types_and_savepoints_work_inside_write_unit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_all");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "wu-all", "holder").await;
    let alpha = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                (
                    "insert_full",
                    "INSERT INTO {schema}.alpha_items \
                     (id, label, flag, count_val, score, raw_bytes, meta, ref_id, ts) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                ),
                (
                    "select_full",
                    "SELECT id, label, flag, count_val, score, raw_bytes, meta, ref_id, ts \
                     FROM {schema}.alpha_items WHERE id = ?1",
                ),
            ],
        )
        .await
        .expect("register alpha");
    let insert_full = alpha.get("insert_full").expect("insert_full");
    let select_full = alpha.get("select_full").expect("select_full");

    // Parameter count mismatch is refused before sending.
    let param_err = stores
        .query_owned(select_full, &[])
        .await
        .expect_err("wrong param count must refuse");
    assert!(matches!(param_err, StorageError::InvalidInput { .. }));

    // Attempting a write through PostgresStores::query_owned fails in READ ONLY transaction.
    let ro_tx_err = stores
        .query_owned(
            insert_full,
            &[
                SqlValue::Text("ro-write".to_owned()),
                SqlValue::Text("nope".to_owned()),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
            ],
        )
        .await
        .expect_err("write via query_owned must fail in read-only tx");
    assert_eq!(
        pg_error(&ro_tx_err).and_then(|pg| pg.code()),
        Some(&SqlState::READ_ONLY_SQL_TRANSACTION),
        "expected 25006 read_only_sql_transaction, got {ro_tx_err:?}"
    );

    let e1 = sample_entity("node-a");
    let e2 = sample_entity("node-b");
    let edge = sample_edge(e1.id, e2.id);
    let note1 = sample_note(Some("ext-dup-1"));
    let note1_dup = sample_note(Some("ext-dup-1"));
    let event = sample_event(e1.id);
    let ref_uuid = Uuid::new_v4();
    let ts = Utc
        .timestamp_opt(1_700_000_123, 456_000_000)
        .single()
        .unwrap();

    {
        let unit = stores.write_unit().await.expect("open unit");
        assert!(unit.insert_entity_if_absent(e1.clone()).await.expect("e1"));
        assert!(unit.insert_entity_if_absent(e2.clone()).await.expect("e2"));
        unit.upsert_edge(edge.clone()).await.expect("edge");
        assert!(unit.try_insert_note(note1.clone()).await.expect("note1"));
        // Duplicate external_id rolls back only its savepoint and leaves the unit healthy.
        assert!(!unit
            .try_insert_note(note1_dup)
            .await
            .expect("dup note returns false"));
        unit.append_event(event.clone()).await.expect("event");

        // Exercise every SqlValue variant including Null.
        unit.execute_owned(
            insert_full,
            &[
                SqlValue::Text("row-1".to_owned()),
                SqlValue::Text("all-types".to_owned()),
                SqlValue::Bool(true),
                SqlValue::Integer(42),
                SqlValue::Float(3.5),
                SqlValue::Blob(vec![0xde, 0xad, 0xbe, 0xef]),
                SqlValue::Json(json!({"k": [1, 2]})),
                SqlValue::Uuid(ref_uuid),
                SqlValue::Timestamp(ts),
            ],
        )
        .await
        .expect("insert full row");
        unit.execute_owned(
            insert_full,
            &[
                SqlValue::Text("row-null".to_owned()),
                SqlValue::Text("nulls".to_owned()),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
            ],
        )
        .await
        .expect("insert null row");

        // Soft-delete e2 inside the same unit and verify via get_entity vs including_deleted.
        assert!(unit
            .delete_entity(e2.id, DeleteMode::Soft)
            .await
            .expect("soft delete e2"));
        assert!(unit.get_entity(e2.id).await.expect("get e2").is_none());
        assert!(unit
            .get_entity_including_deleted(e2.id)
            .await
            .expect("get e2 incl deleted")
            .is_some());

        unit.commit().await.expect("commit unit");
    }

    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".notes")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".graph_edges")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".events")
        )
        .await,
        1
    );

    let rows = stores
        .query_owned(select_full, &[SqlValue::Text("row-1".to_owned())])
        .await
        .expect("select full");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.text("label").expect("label"), "all-types");
    assert!(matches!(row.get("flag"), Some(SqlValue::Bool(true))));
    assert_eq!(row.i64("count_val").expect("count_val"), 42);
    assert!((row.f64("score").expect("score") - 3.5).abs() < f64::EPSILON);
    assert!(matches!(
        row.get("raw_bytes"),
        Some(SqlValue::Blob(bytes)) if bytes == &[0xde, 0xad, 0xbe, 0xef]
    ));
    assert!(matches!(
        row.get("meta"),
        Some(SqlValue::Json(v)) if v == &json!({"k": [1, 2]})
    ));
    assert_eq!(row.uuid("ref_id").expect("ref_id"), ref_uuid);
    assert!(matches!(row.get("ts"), Some(SqlValue::Timestamp(v)) if *v == ts));

    let null_rows = stores
        .query_owned(select_full, &[SqlValue::Text("row-null".to_owned())])
        .await
        .expect("select nulls");
    assert_eq!(null_rows.len(), 1);
    assert!(matches!(null_rows[0].get("flag"), Some(SqlValue::Null)));
    assert!(matches!(
        null_rows[0].get("count_val"),
        Some(SqlValue::Null)
    ));
    assert!(matches!(null_rows[0].get("meta"), Some(SqlValue::Null)));

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn second_write_unit_on_same_stores_waits_for_first_to_commit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_wait");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "wu-wait", "holder").await;

    let first = stores.write_unit().await.expect("first unit");
    let started_waiting = Arc::new(Notify::new());
    let acquired_second = Arc::new(Notify::new());

    let stores_clone = stores.clone();
    let started_clone = Arc::clone(&started_waiting);
    let acquired_clone = Arc::clone(&acquired_second);
    let waiter = tokio::spawn(async move {
        started_clone.notify_one();
        let second = stores_clone.write_unit().await.expect("second unit");
        acquired_clone.notify_one();
        second.commit().await.expect("commit second");
    });

    started_waiting.notified().await;
    // Confirm the second write_unit() does not acquire while the first holds the lock.
    let early = tokio::time::timeout(Duration::from_millis(50), acquired_second.notified()).await;
    assert!(
        early.is_err(),
        "second write_unit() must wait for the first"
    );

    first.commit().await.expect("commit first");
    tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("second write_unit() must proceed after first commits")
        .expect("waiter task succeeded");

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn every_served_trait_method_runs_inside_write_unit_under_pg_catalog_search_path() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_traits");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "wu-traits", "holder").await;

    let alpha = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[("count_items", "SELECT count(*) FROM {schema}.alpha_items")],
        )
        .await
        .expect("register");
    assert_eq!(alpha.owner(), "alpha");
    assert_eq!(alpha.len(), 1);
    assert!(!alpha.is_empty());
    assert_eq!(alpha.names().collect::<Vec<_>>(), vec!["count_items"]);
    let count_stmt = alpha.get("count_items").expect("count_items");
    assert_eq!(count_stmt.owner(), "alpha");
    assert_eq!(count_stmt.name(), "count_items");
    assert_eq!(count_stmt.param_count(), 0);

    let e1 = sample_entity("batch-1");
    let e2 = sample_entity("batch-2");
    let mut e1_updated = e1.clone();
    e1_updated.name = "batch-1-v2".to_owned();
    e1_updated.updated_at = 2_000;

    let n1 = sample_note(None);
    let n2 = sample_note(None);
    let mut n1_updated = n1.clone();
    n1_updated.content = "updated-body".to_owned();
    n1_updated.updated_at = 3_000;

    let edge1 = sample_edge(e1.id, e2.id);
    let mut edge1_updated = edge1.clone();
    edge1_updated.weight = 2.5;
    edge1_updated.updated_at = Utc.timestamp_opt(1_700_000_050, 0).single().unwrap();
    let edge2 = sample_edge(e2.id, e1.id);

    let ev1 = sample_event(e1.id);
    let ev2 = sample_event(e2.id);

    {
        let unit = stores.write_unit().await.expect("open unit");

        // EntityStore
        let batch = unit
            .upsert_entities(vec![e1.clone(), e2.clone()])
            .await
            .expect("upsert_entities");
        assert_eq!(batch.affected, 2);
        assert!(unit
            .replace_entity_if_unchanged(e1_updated.clone(), e1.updated_at, None)
            .await
            .expect("replace_entity_if_unchanged"));
        let e1_read = unit
            .get_entity(e1.id)
            .await
            .expect("get_entity")
            .expect("present");
        assert_eq!(e1_read.name, "batch-1-v2");
        assert_eq!(e1_read.version, 2);
        assert!(unit
            .delete_entity(e2.id, DeleteMode::Hard)
            .await
            .expect("hard delete entity"));
        assert!(unit
            .get_entity_including_deleted(e2.id)
            .await
            .expect("get hard deleted")
            .is_none());

        // NoteStore
        assert!(unit
            .insert_note_if_absent(n1.clone())
            .await
            .expect("insert_note_if_absent"));
        assert!(!unit
            .insert_note_if_absent(n1.clone())
            .await
            .expect("duplicate insert_note_if_absent"));
        assert_eq!(
            unit.assign_note_key_if_unset(n1.id, "k1", "default")
                .await
                .expect("assign_note_key_if_unset"),
            NoteKeyAssignOutcome::Assigned
        );
        assert!(unit
            .replace_note_if_unchanged(n1_updated.clone(), n1.updated_at, None)
            .await
            .expect("replace_note_if_unchanged"));
        assert!(unit
            .update_note_properties(n1.id, Some(json!({"step": 1})), 4_000)
            .await
            .expect("update_note_properties"));
        assert!(unit
            .set_note_property(n1.id, "flag", json!(true), 5_000)
            .await
            .expect("set_note_property"));
        unit.upsert_note(n2.clone()).await.expect("upsert_note");
        let notes_batch = unit
            .upsert_notes(vec![n2.clone()])
            .await
            .expect("upsert_notes");
        assert_eq!(notes_batch.affected, 1);
        assert!(unit
            .delete_note(n2.id, DeleteMode::Hard)
            .await
            .expect("delete_note"));

        // GraphStore
        assert!(unit
            .insert_edge_if_absent(edge1.clone())
            .await
            .expect("insert_edge_if_absent"));
        assert!(unit
            .replace_edge_if_unchanged(edge1_updated.clone(), edge1.updated_at, None)
            .await
            .expect("replace_edge_if_unchanged"));
        let edges_batch = unit
            .upsert_edges(vec![edge2.clone()])
            .await
            .expect("upsert_edges");
        assert_eq!(edges_batch.affected, 1);
        assert!(unit
            .delete_edge(edge2.id, DeleteMode::Soft)
            .await
            .expect("delete_edge"));
        let purged = unit
            .purge_incident_edges(e1.id)
            .await
            .expect("purge_incident_edges");
        assert_eq!(purged, 2);

        // EventStore
        let ev_batch = unit
            .append_events(vec![ev1, ev2])
            .await
            .expect("append_events");
        assert_eq!(ev_batch.affected, 2);

        // Unserved trait methods continue to refuse with Unsupported.
        let unserved = unit
            .query_entities("default", EntityFilter::default(), PageRequest::default())
            .await
            .expect_err("query_entities remains unserved");
        assert!(matches!(unserved, StorageError::Unsupported { .. }));

        unit.commit().await.expect("commit");
    }

    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".notes")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".graph_edges")
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".events")
        )
        .await,
        2
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unit_dropped_on_a_thread_without_a_runtime_is_rolled_back_before_the_next_caller() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_nort");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "wu-nort", "holder").await;
    let alpha = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                (
                    "insert_item",
                    "INSERT INTO {schema}.alpha_items (id, label) VALUES (?1, ?2)",
                ),
                (
                    "count_items",
                    "SELECT count(*) AS n FROM {schema}.alpha_items",
                ),
            ],
        )
        .await
        .expect("register alpha");
    let insert_item = alpha.get("insert_item").expect("insert_item handle");
    let count_items = alpha.get("count_items").expect("count_items handle");

    let unit = stores.write_unit().await.expect("open unit");
    unit.execute_owned(
        insert_item,
        &[
            SqlValue::Text("abandoned".to_owned()),
            SqlValue::Text("never committed".to_owned()),
        ],
    )
    .await
    .expect("insert in the unit");
    // A plain OS thread has no runtime, so the drop cannot spawn its rollback.
    std::thread::scope(|scope| {
        scope.spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            drop(unit);
        });
    });

    // The next unit commits one row of its own. The abandoned row must not ride along.
    let next = stores.write_unit().await.expect("open the next unit");
    next.execute_owned(
        insert_item,
        &[
            SqlValue::Text("kept".to_owned()),
            SqlValue::Text("committed".to_owned()),
        ],
    )
    .await
    .expect("insert in the next unit");
    next.commit().await.expect("commit the next unit");

    let rows = stores
        .query_owned(count_items, &[])
        .await
        .expect("count rows");
    assert_eq!(rows[0].i64("n").expect("n"), 1);

    drop(stores);
    drop_schema(&mut admin).await;
}

async fn poll_once_and_drop<F: std::future::Future>(fut: F) {
    let mut completed = false;
    {
        let mut fut = std::pin::pin!(fut);
        tokio::select! {
            biased;
            _ = &mut fut => {
                completed = true;
            }
            () = std::future::ready(()) => {}
        }
    }
    assert!(
        !completed,
        "future completed synchronously on first poll instead of suspending at the await"
    );
}

#[tokio::test]
async fn write_unit_commit_dropped_after_one_poll_heals_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_commit_drop");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    take_test_claim(&stores, "wu-commit-drop", "holder").await;
    let alpha = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[
                (
                    "insert_item",
                    "INSERT INTO {schema}.alpha_items (id, label) VALUES (?1, ?2)",
                ),
                (
                    "select_item",
                    "SELECT id FROM {schema}.alpha_items WHERE id = ?1",
                ),
                (
                    "check_xid",
                    "SELECT pg_current_xact_id_if_assigned()::text AS xid",
                ),
            ],
        )
        .await
        .expect("register alpha");
    let insert_item = alpha.get("insert_item").expect("insert_item");
    let select_item = alpha.get("select_item").expect("select_item");
    let check_xid = alpha.get("check_xid").expect("check_xid");

    // 1. Write two rows in one unit, poll commit() once and drop it.
    let dropped_entity = sample_entity("dropped-commit-row");
    let dropped_entity_id = dropped_entity.id;
    let unit = stores.write_unit().await.expect("open write unit");
    unit.upsert_entity(dropped_entity)
        .await
        .expect("upsert entity in unit");
    unit.execute_owned(
        insert_item,
        &[
            SqlValue::Text("drop-1".to_owned()),
            SqlValue::Text("pending".to_owned()),
        ],
    )
    .await
    .expect("insert owned row in unit");
    poll_once_and_drop(unit.commit()).await;

    // Next checkout heals the single pooled connection, sees no leftover transaction id, and a
    // fresh write succeeds and commits cleanly.
    let xid_rows = stores
        .query_owned(check_xid, &[])
        .await
        .expect("check xid after dropped commit");
    assert!(
        matches!(xid_rows[0].columns[0].value, SqlValue::Null),
        "expected NULL pg_current_xact_id_if_assigned, got {:?}",
        xid_rows[0].columns[0].value
    );

    let fresh = sample_entity("fresh-after-dropped-commit");
    let fresh_id = fresh.id;
    stores
        .upsert_entity(fresh)
        .await
        .expect("fresh write succeeds on same cap-1 handle");
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{fresh_id}'")
        )
        .await,
        1
    );
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1,
        }
    );

    // The dropped unit's rows must be either both committed or both absent, matching across
    // independent connections.
    let entity_on_admin = count(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{dropped_entity_id}'"),
    )
    .await
        == 1;
    let entity_on_stores = stores
        .get_entity(dropped_entity_id)
        .await
        .expect("read dropped entity on stores")
        .is_some();
    let item_on_admin = count(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".alpha_items WHERE id = 'drop-1'"),
    )
    .await
        == 1;
    let item_on_stores = !stores
        .query_owned(select_item, &[SqlValue::Text("drop-1".to_owned())])
        .await
        .expect("read dropped item on stores")
        .is_empty();
    assert_eq!(entity_on_admin, entity_on_stores);
    assert_eq!(item_on_admin, item_on_stores);
    assert_eq!(entity_on_admin, item_on_admin);

    // 2. Verify via the pool's HealingSlot that a dropped commit actually marked the connection
    // abandoned: cancelling the very next checkout after one poll discards the healing slot
    // (`open == 0`), whereas an unmarked connection would return to idle (`open == 1`).
    let unit2 = stores.write_unit().await.expect("open second write unit");
    unit2
        .upsert_entity(sample_entity("dropped-commit-mark-check"))
        .await
        .expect("upsert in second unit");
    poll_once_and_drop(unit2.commit()).await;
    poll_once_and_drop(stores.get_entity(Uuid::new_v4())).await;
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 0,
            idle: 0,
            cap: 1,
        },
        "dropped PgWriteUnit::commit must mark the connection so the next checkout enters HealingSlot"
    );

    // A replacement connection opens lazily and succeeds.
    let after_discard = sample_entity("after-healing-discard");
    let after_discard_id = after_discard.id;
    stores
        .upsert_entity(after_discard)
        .await
        .expect("fresh write opens replacement connection");
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{after_discard_id}'")
        )
        .await,
        1
    );
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1,
        }
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn pooled_operations_dropped_after_one_poll_enter_healing_and_recover() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("wu_ops_drop");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("alpha", ALPHA_MIGRATIONS)
        .await
        .expect("apply alpha");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    take_test_claim(&stores, "wu-ops-drop", "holder").await;
    let alpha = stores
        .register_owner_statements(
            "alpha",
            ALPHA_MIGRATIONS,
            &[(
                "check_xid",
                "SELECT pg_current_xact_id_if_assigned()::text AS xid",
            )],
        )
        .await
        .expect("register alpha");
    let check_xid = alpha.get("check_xid").expect("check_xid");

    // Helper: after any pooled operation is polled once and dropped on the cap-1 handle, polling a
    // follow-up checkout once and dropping it must discard via HealingSlot (`open == 0`), and a
    // subsequent xid check + write must succeed cleanly.
    let assert_marked_and_recover = |label: &'static str| {
        let stores = stores.clone();
        let check_xid = check_xid.clone();
        async move {
            poll_once_and_drop(stores.get_entity(Uuid::new_v4())).await;
            assert_eq!(
                stores.pool_status(),
                PoolStatus {
                    open: 0,
                    idle: 0,
                    cap: 1,
                },
                "{label}: dropped operation must mark connection so next checkout enters HealingSlot"
            );
            let xid_rows = stores
                .query_owned(&check_xid, &[])
                .await
                .expect("xid check after healing discard");
            assert!(
                matches!(xid_rows[0].columns[0].value, SqlValue::Null),
                "{label}: expected NULL pg_current_xact_id_if_assigned, got {:?}",
                xid_rows[0].columns[0].value
            );
        }
    };

    // Per-call write (`begin_write_transaction`).
    poll_once_and_drop(stores.upsert_entity(sample_entity("cancel-upsert"))).await;
    assert_marked_and_recover("upsert_entity").await;

    // Per-call reader (`begin_read_transaction`).
    poll_once_and_drop(stores.get_entity(Uuid::new_v4())).await;
    assert_marked_and_recover("get_entity").await;

    // Owned reader (`query_owned`).
    poll_once_and_drop(stores.query_owned(check_xid, &[])).await;
    assert_marked_and_recover("query_owned").await;

    // Pack verification (`register_owner_statements` -> `verify_pack_migrations`).
    poll_once_and_drop(stores.register_owner_statements(
        "alpha",
        ALPHA_MIGRATIONS,
        &[("sel", "SELECT id FROM {schema}.alpha_items")],
    ))
    .await;
    assert_marked_and_recover("register_owner_statements").await;

    // Transfer export (`export_ndjson`).
    poll_once_and_drop(stores.export_ndjson()).await;
    assert_marked_and_recover("export_ndjson").await;

    // Transfer import (`import_ndjson`).
    poll_once_and_drop(stores.import_ndjson("")).await;
    assert_marked_and_recover("import_ndjson").await;

    // Writer claim renewal (`renew_writer_claim`).
    poll_once_and_drop(stores.renew_writer_claim()).await;
    assert_marked_and_recover("renew_writer_claim").await;

    // Writer claim release (`release_writer_claim`).
    poll_once_and_drop(stores.release_writer_claim()).await;
    assert_marked_and_recover("release_writer_claim").await;
    stores
        .release_writer_claim()
        .await
        .expect("complete release");

    // Writer claim take (`take_writer_claim`).
    poll_once_and_drop(stores.take_writer_claim("wu-ops-drop", "holder", Duration::from_secs(60)))
        .await;
    assert_marked_and_recover("take_writer_claim").await;
    take_test_claim(&stores, "wu-ops-drop", "holder").await;

    // Fresh write succeeds after all cancellations.
    let final_entity = sample_entity("final-after-all-ops-drop");
    let final_id = final_entity.id;
    stores
        .upsert_entity(final_entity)
        .await
        .expect("final write succeeds");
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{final_id}'")
        )
        .await,
        1
    );

    drop(stores);
    drop_schema(&mut admin).await;
}
