//! Role setup, read-only enforcement, schema isolation, and default privileges against a live
//! Postgres server and transaction-mode pooler (ADR-228 R8, R12).
//!
//! These tests read `KHIVE_TEST_POSTGRES_URL` (and fail if `KHIVE_TEST_POSTGRES_REQUIRED=1` is
//! set without a URL). Every test creates fresh schemas and throwaway roles with random names,
//! and drops all schemas and roles before returning even when an assertion fails.

#![cfg(feature = "postgres")]

mod common;

use std::collections::BTreeSet;

use common::{count, drop_schema, fresh_schema, live_url, take_test_claim};
use khive_db_postgres::{
    grant_schema_roles, report_role_grants, report_schema_role_grants, OpenMode, PostgresStore,
    PostgresStores, RoleGrantReport, LEDGER_TABLE,
};
use khive_storage::{
    DeleteMode, Edge, EdgeRelation, Entity, EntityStore, Event, EventStore, GraphStore, LinkId,
    Note, NoteStore, PostgresUrl, StorageCapability, StorageError, SubstrateKind,
};
use khive_types::EventKind;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use uuid::Uuid;

fn random_role_name(prefix: &str) -> String {
    let suffix = Uuid::new_v4().simple().to_string();
    format!("khive_test_{prefix}_{}", &suffix[..16])
}

fn url_for_role(base: &PostgresUrl, role: &str, password: &str) -> PostgresUrl {
    let login_user = match base.user().and_then(|user| user.split_once('.')) {
        Some((_, tenant)) => format!("{role}.{tenant}"),
        None => role.to_owned(),
    };
    let host = if base.host().contains(':') {
        format!("[{}]", base.host())
    } else {
        base.host().to_owned()
    };
    let mut text = format!("postgres://{login_user}:{password}@{host}:{}", base.port());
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
    PostgresUrl::parse(&text).expect("valid role Postgres URL")
}

fn pg_error(error: &StorageError) -> Option<&tokio_postgres::Error> {
    match error {
        StorageError::Driver { source, .. } => source.downcast_ref::<tokio_postgres::Error>(),
        _ => None,
    }
}

fn is_insufficient_privilege(error: &StorageError) -> bool {
    pg_error(error).is_some_and(|pg| pg.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE))
}

fn assert_read_only_refusal(
    result: Result<impl std::fmt::Debug, StorageError>,
    expected_op: &str,
) -> Result<(), String> {
    match result {
        Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation,
            message,
        }) if operation == expected_op && message == "the store is open read-only" => Ok(()),
        other => Err(format!(
            "expected read-only Unsupported refusal for {expected_op}, got {other:?}"
        )),
    }
}

async fn drop_schema_by_name(admin: &mut PostgresStore, schema: &str) {
    let tx = admin
        .write_transaction("test_cleanup_schema")
        .await
        .expect("cleanup schema tx");
    tx.batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await
        .expect("drop schema");
    tx.commit().await.expect("commit drop schema");
}

async fn drop_roles(admin: &mut PostgresStore, roles: &[&str]) {
    let mut sql = String::new();
    for role in roles {
        sql.push_str(&format!("DROP ROLE IF EXISTS \"{role}\";\n"));
    }
    let tx = admin
        .write_transaction("test_cleanup_roles")
        .await
        .expect("cleanup roles tx");
    tx.batch_execute(&sql).await.expect("drop roles");
    tx.commit().await.expect("commit drop roles");
}

async fn revoke_public_if_present(admin: &mut PostgresStore, sql: &str) {
    if let Ok(tx) = admin.write_transaction("test_cleanup_revoke_public").await {
        if tx.batch_execute(sql).await.is_ok() {
            let _ = tx.commit().await;
        }
    }
}

/// `report` without the definer routines it lists from outside its own schema.
///
/// The tests share one database and run at once. A routine another test leaves executable by
/// PUBLIC in its own schema counts in this test's report while this test grants a write privilege
/// to PUBLIC, because the routine's owner then holds that privilege too; the report is right to
/// list it. Two reads of one test compare on this view, so the comparison depends only on the
/// objects the test made. A routine outside the schema is written `schema.name(argument types)`.
fn without_outside_definer_routines(mut report: RoleGrantReport) -> RoleGrantReport {
    let outside = |routine: &String| {
        routine
            .split_once('(')
            .is_some_and(|(name, _)| name.contains('.'))
    };
    report
        .effective_executable_definer_routines
        .retain(|routine| !outside(routine));
    for privileges in report.effective_write_roles.values_mut() {
        privileges
            .executable_definer_routines
            .retain(|routine| !outside(routine));
    }
    report
        .effective_write_roles
        .retain(|_, privileges| !privileges.is_empty());
    report
}

#[test]
fn outside_definer_routines_leave_the_comparison_view_and_in_schema_ones_stay() {
    let set = |items: &[&str]| {
        items
            .iter()
            .map(|item| (*item).to_owned())
            .collect::<BTreeSet<_>>()
    };
    let in_schema = "purge_entities(integer)";
    let outside = "\"roles_def_ext_1\".public_purge(integer)";
    let report = RoleGrantReport {
        schema: "roles_pub_1".to_owned(),
        role: "ro".to_owned(),
        schema_owner: "owner".to_owned(),
        schema_privileges: set(&["USAGE"]),
        table_privileges: Default::default(),
        sequence_privileges: Default::default(),
        default_table_privileges: BTreeSet::new(),
        default_sequence_privileges: BTreeSet::new(),
        effective_schema_usage: true,
        effective_schema_create: false,
        effective_readable_tables: BTreeSet::new(),
        effective_writable_tables: set(&["entities"]),
        effective_writable_column_tables: BTreeSet::new(),
        effective_writable_sequences: BTreeSet::new(),
        effective_executable_definer_routines: set(&[in_schema, outside]),
        trusted_definer_routines: BTreeSet::new(),
        effective_write_roles: [
            (
                "ro".to_owned(),
                khive_db_postgres::RoleWritePrivileges {
                    executable_definer_routines: set(&[in_schema, outside]),
                    ..Default::default()
                },
            ),
            (
                "PUBLIC".to_owned(),
                khive_db_postgres::RoleWritePrivileges {
                    executable_definer_routines: set(&[outside]),
                    ..Default::default()
                },
            ),
        ]
        .into_iter()
        .collect(),
    };

    let view = without_outside_definer_routines(report.clone());

    assert_eq!(
        view.effective_executable_definer_routines,
        set(&[in_schema])
    );
    assert_eq!(view.effective_write_roles.len(), 1, "{view:?}");
    assert_eq!(
        view.effective_write_roles["ro"].executable_definer_routines,
        set(&[in_schema])
    );
    assert_eq!(
        view.effective_writable_tables,
        report.effective_writable_tables
    );
}

#[tokio::test]
async fn role_grants_enforce_read_only_isolation_and_default_privileges() {
    let Some(url) = live_url() else { return };

    // Anchor schema used for admin cleanup after the test schemas are dropped.
    let anchor_schema = fresh_schema("roles_anchor");
    let primary_schema = fresh_schema("roles_primary");
    let other_schema = fresh_schema("roles_other");
    let unmigrated_schema = fresh_schema("roles_unmigrated");
    let absent_schema = fresh_schema("roles_absent");

    let rw_role = random_role_name("rw");
    let ro_role = random_role_name("ro");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");

    // Create the two throwaway login roles before any schema grants run.
    {
        let tx = admin
            .write_transaction("test_create_roles")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';"
        ))
        .await
        .expect("create throwaway roles");
        tx.commit().await.expect("commit create roles");
    }

    let rw_url = url_for_role(&url, &rw_role, &role_password);
    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        // 1. Owner migrates the primary schema and seeds representative rows across every table.
        let mut owner_store = PostgresStore::open(&url, &primary_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open primary schema as owner: {e}"))?;

        // Before grants, the catalog report shows neither role has any privileges.
        let before = report_schema_role_grants(&mut owner_store, &rw_role, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report before grants: {e:?}"))?;
        if before.read_write.has_expected_read_write_grants()
            || before.read_only.has_expected_read_only_grants()
        {
            return Err(format!(
                "expected no grants before grant_schema_roles, got {before:?}"
            ));
        }

        // Apply grants once and re-apply to prove idempotency.
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("first grant_schema_roles: {e}"))?;
        let after_first = report_schema_role_grants(&mut owner_store, &rw_role, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after first grant: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("second grant_schema_roles (idempotency): {e}"))?;
        let after_second = report_schema_role_grants(&mut owner_store, &rw_role, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after second grant: {e}"))?;

        if after_first != after_second {
            return Err(format!(
                "grant_schema_roles was not idempotent:\nfirst={after_first:?}\nsecond={after_second:?}"
            ));
        }
        if !after_first.read_write.has_expected_read_write_grants() {
            return Err(format!(
                "read-write role missing expected grants: {:?}",
                after_first.read_write
            ));
        }
        if !after_first.read_only.has_expected_read_only_grants() {
            return Err(format!(
                "read-only role missing expected grants: {:?}",
                after_first.read_only
            ));
        }
        if !after_first.read_only.table_privileges.contains_key(LEDGER_TABLE) {
            return Err(format!("ledger table {LEDGER_TABLE} missing from report"));
        }
        if after_first.read_write.sequence_privileges.is_empty() {
            return Err("expected identity sequences to be reported in sequence_privileges".into());
        }

        // Seed rows as the owner via PostgresStores.
        let owner_stores = PostgresStores::new(owner_store);
        take_test_claim(&owner_stores, "roles-owner", "owner-holder").await;
        let live_id = Uuid::new_v4();
        let deleted_id = Uuid::new_v4();
        let absent_id = Uuid::new_v4();

        let live_entity = Entity::minimal(live_id, "ns", "concept", "Seed Live", 100, 100);
        let deleted_entity =
            Entity::minimal(deleted_id, "ns", "concept", "Seed Deleted", 101, 101);
        owner_stores
            .upsert_entity(live_entity.clone())
            .await
            .map_err(|e| format!("seed live entity: {e}"))?;
        owner_stores
            .upsert_entity(deleted_entity)
            .await
            .map_err(|e| format!("seed deleted entity: {e}"))?;
        owner_stores
            .delete_entity(deleted_id, DeleteMode::Soft)
            .await
            .map_err(|e| format!("soft-delete entity: {e}"))?;

        let mut note = Note::new("ns", "observation", "seeded observation");
        note.name = Some("seed-note".to_owned());
        owner_stores
            .upsert_note(note)
            .await
            .map_err(|e| format!("seed note: {e}"))?;

        let edge = Edge {
            id: LinkId::from(Uuid::new_v4()),
            namespace: "ns".to_owned(),
            source_id: live_id,
            target_id: deleted_id,
            relation: EdgeRelation::Supports,
            weight: 0.5,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            deleted_at: None,
            metadata: Some(serde_json::json!({"origin": "owner"})),
            target_backend: None,
        };
        owner_stores
            .upsert_edge(edge)
            .await
            .map_err(|e| format!("seed edge: {e}"))?;

        let mut event = Event::new(
            "ns",
            "create",
            EventKind::EntityCreated,
            SubstrateKind::Entity,
            "owner",
        );
        event.target_id = Some(live_id);
        owner_stores
            .append_event(event)
            .await
            .map_err(|e| format!("seed event: {e}"))?;

        // 2. Open READ-ONLY as the read-only role and verify every served read matches the owner.
        let mut ro_store_direct = PostgresStore::open(&ro_url, &primary_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open primary schema read-only as ro_role: {e}"))?;
        let mut owner_check_store =
            PostgresStore::open(&url, &primary_schema, OpenMode::ReadOnly)
                .await
                .map_err(|e| format!("open primary schema read-only as owner: {e}"))?;

        let ro_migrations = ro_store_direct
            .applied_migrations()
            .await
            .map_err(|e| format!("ro applied_migrations: {e}"))?;
        let owner_migrations = owner_check_store
            .applied_migrations()
            .await
            .map_err(|e| format!("owner applied_migrations: {e}"))?;
        if ro_migrations != owner_migrations {
            return Err(format!(
                "applied_migrations mismatch: ro={ro_migrations:?} owner={owner_migrations:?}"
            ));
        }

        // Verify catalog inspection works even from a read-only connection as the read-only role.
        let ro_self_report = report_role_grants(&mut ro_store_direct, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro report_role_grants: {e}"))?;
        if ro_self_report != after_first.read_only {
            return Err(format!(
                "catalog report differs on ro connection: {ro_self_report:?} vs {:?}",
                after_first.read_only
            ));
        }

        // Attempted write_transaction on the read-only store refuses before reaching the database.
        assert_read_only_refusal(
            ro_store_direct.write_transaction("entity_upsert").await.map(|_| ()),
            "entity_upsert",
        )?;
        // grant_schema_roles on a read-only store also refuses before reaching the database.
        assert_read_only_refusal(
            grant_schema_roles(&mut ro_store_direct, &rw_role, &ro_role).await,
            "postgres_grant_roles",
        )?;

        let ro_stores = PostgresStores::new(ro_store_direct);

        let owner_live = owner_stores
            .get_entity(live_id)
            .await
            .map_err(|e| format!("owner get_entity(live): {e}"))?;
        let ro_live = ro_stores
            .get_entity(live_id)
            .await
            .map_err(|e| format!("ro get_entity(live): {e}"))?;
        if ro_live.is_none()
            || serde_json::to_value(&ro_live).ok() != serde_json::to_value(&owner_live).ok()
        {
            return Err(format!("get_entity(live) mismatch: ro={ro_live:?} owner={owner_live:?}"));
        }

        let owner_deleted_hidden = owner_stores
            .get_entity(deleted_id)
            .await
            .map_err(|e| format!("owner get_entity(deleted): {e}"))?;
        let ro_deleted_hidden = ro_stores
            .get_entity(deleted_id)
            .await
            .map_err(|e| format!("ro get_entity(deleted): {e}"))?;
        if owner_deleted_hidden.is_some() || ro_deleted_hidden.is_some() {
            return Err(format!(
                "get_entity(deleted) mismatch: ro={ro_deleted_hidden:?} owner={owner_deleted_hidden:?}"
            ));
        }

        let ro_absent = ro_stores
            .get_entity(absent_id)
            .await
            .map_err(|e| format!("ro get_entity(absent): {e}"))?;
        if ro_absent.is_some() {
            return Err(format!("expected None for absent entity, got {ro_absent:?}"));
        }

        let owner_deleted_inc = owner_stores
            .get_entity_including_deleted(deleted_id)
            .await
            .map_err(|e| format!("owner get_entity_including_deleted: {e}"))?;
        let ro_deleted_inc = ro_stores
            .get_entity_including_deleted(deleted_id)
            .await
            .map_err(|e| format!("ro get_entity_including_deleted: {e}"))?;
        if ro_deleted_inc.is_none()
            || serde_json::to_value(&ro_deleted_inc).ok()
                != serde_json::to_value(&owner_deleted_inc).ok()
        {
            return Err(format!(
                "get_entity_including_deleted mismatch: ro={ro_deleted_inc:?} owner={owner_deleted_inc:?}"
            ));
        }

        let owner_ndjson = owner_stores
            .export_ndjson()
            .await
            .map_err(|e| format!("owner export_ndjson: {e}"))?;
        let ro_ndjson = ro_stores
            .export_ndjson()
            .await
            .map_err(|e| format!("ro export_ndjson: {e}"))?;
        if ro_ndjson != owner_ndjson {
            return Err("export_ndjson mismatch between owner and read-only role".into());
        }

        // Every write through PostgresStores opened read-only refuses by name before the database.
        assert_read_only_refusal(
            ro_stores
                .upsert_entity(Entity::minimal(
                    Uuid::new_v4(),
                    "ns",
                    "concept",
                    "Blocked",
                    200,
                    200,
                ))
                .await,
            "upsert_entity",
        )?;
        assert_read_only_refusal(
            ro_stores.delete_entity(live_id, DeleteMode::Soft).await,
            "delete_entity",
        )?;
        assert_read_only_refusal(
            ro_stores
                .upsert_note(Note::new("ns", "observation", "blocked"))
                .await,
            "upsert_note",
        )?;
        assert_read_only_refusal(
            ro_stores
                .upsert_edge(Edge {
                    id: LinkId::from(Uuid::new_v4()),
                    namespace: "ns".to_owned(),
                    source_id: live_id,
                    target_id: deleted_id,
                    relation: EdgeRelation::Supports,
                    weight: 1.0,
                    created_at: chrono::Utc::now(),
                    updated_at: chrono::Utc::now(),
                    deleted_at: None,
                    metadata: None,
                    target_backend: None,
                })
                .await,
            "upsert_edge",
        )?;
        assert_read_only_refusal(
            ro_stores
                .append_event(Event::new(
                    "ns",
                    "create",
                    EventKind::EntityCreated,
                    SubstrateKind::Entity,
                    "ro",
                ))
                .await,
            "append_event",
        )?;

        // 3. A raw INSERT sent on the read-only role's connection (in a read-write transaction)
        // is refused by Postgres itself with SQLSTATE 42501 (insufficient_privilege).
        {
            let mut ro_raw = PostgresStore::open(&ro_url, &primary_schema, OpenMode::ReadWrite)
                .await
                .map_err(|e| format!("open raw connection as ro_role: {e}"))?;
            let tx = ro_raw
                .write_transaction("raw_ro_insert_probe")
                .await
                .map_err(|e| format!("ro raw write tx: {e}"))?;
            let probe_id = Uuid::new_v4().to_string();
            match tx
                .query_typed(
                    &format!(
                        "INSERT INTO \"{primary_schema}\".entities \
                           (id, namespace, kind, name, created_at, updated_at) \
                         VALUES ($1, 'ns', 'concept', 'Denied', 1, 1)"
                    ),
                    &[(&probe_id, Type::TEXT)],
                )
                .await
            {
                Err(error) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {}
                other => {
                    return Err(format!(
                        "expected SQLSTATE 42501 on raw INSERT as read-only role, got {other:?}"
                    ));
                }
            }
            drop(tx);
        }

        // 4. Open READ-WRITE as the read-write role; write succeeds and the EXISTING read-only
        // connection sees it without reconnecting.
        let rw_stores = PostgresStores::new(
            PostgresStore::open(&rw_url, &primary_schema, OpenMode::ReadWrite)
                .await
                .map_err(|e| format!("open primary schema read-write as rw_role: {e}"))?,
        );
        take_test_claim(&rw_stores, "roles-rw", "rw-holder").await;
        let rw_entity_id = Uuid::new_v4();
        let rw_entity = Entity::minimal(rw_entity_id, "ns", "concept", "Written By RW", 300, 300);
        rw_stores
            .upsert_entity(rw_entity.clone())
            .await
            .map_err(|e| format!("rw upsert_entity: {e}"))?;
        let mut rw_note = Note::new("ns", "observation", "written by rw role");
        rw_note.name = Some("rw-note".to_owned());
        rw_stores
            .upsert_note(rw_note)
            .await
            .map_err(|e| format!("rw upsert_note: {e}"))?;
        let rw_edge = Edge {
            id: LinkId::from(Uuid::new_v4()),
            namespace: "ns".to_owned(),
            source_id: rw_entity_id,
            target_id: live_id,
            relation: EdgeRelation::Supports,
            weight: 0.75,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            deleted_at: None,
            metadata: None,
            target_backend: None,
        };
        rw_stores
            .upsert_edge(rw_edge)
            .await
            .map_err(|e| format!("rw upsert_edge: {e}"))?;
        rw_stores
            .append_event(Event::new(
                "ns",
                "create",
                EventKind::EntityCreated,
                SubstrateKind::Entity,
                "rw-role",
            ))
            .await
            .map_err(|e| format!("rw append_event: {e}"))?;

        let seen_by_ro = ro_stores
            .get_entity(rw_entity_id)
            .await
            .map_err(|e| format!("ro get_entity after rw write: {e}"))?;
        if seen_by_ro.as_ref().map(|e| e.name.as_str()) != Some("Written By RW") {
            return Err(format!(
                "existing read-only connection did not observe rw write: {seen_by_ro:?}"
            ));
        }
        let ro_ndjson_after_rw = ro_stores
            .export_ndjson()
            .await
            .map_err(|e| format!("ro export_ndjson after rw write: {e}"))?;
        if !ro_ndjson_after_rw.contains("written by rw role")
            || !ro_ndjson_after_rw.contains("rw-role")
        {
            return Err(
                "existing read-only connection did not observe rw note and event writes".into(),
            );
        }

        // 5. Second schema not granted to the read-only role: SQLSTATE 42501 on USAGE.
        let other_owner = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open other schema as owner: {e}"))?;
        let other_stores = PostgresStores::new(other_owner);
        take_test_claim(&other_stores, "roles-other", "owner-holder").await;
        other_stores
            .upsert_entity(Entity::minimal(
                Uuid::new_v4(),
                "ns",
                "concept",
                "Private",
                400,
                400,
            ))
            .await
            .map_err(|e| format!("seed other schema: {e}"))?;

        match PostgresStore::open(&ro_url, &other_schema, OpenMode::ReadOnly).await {
            Err(error) if is_insufficient_privilege(&error) => {}
            other => {
                return Err(format!(
                    "expected SQLSTATE 42501 opening ungranted schema as ro_role, got {:?}",
                    other.map(|_| ())
                ));
            }
        }
        {
            let mut ro_probe = PostgresStore::open(&ro_url, &primary_schema, OpenMode::ReadOnly)
                .await
                .map_err(|e| format!("open ro_probe for cross-schema read: {e}"))?;
            let tx = ro_probe
                .read_transaction()
                .await
                .map_err(|e| format!("ro_probe read tx: {e}"))?;
            match tx
                .query_typed(&format!("SELECT count(*) FROM \"{other_schema}\".entities"), &[])
                .await
            {
                Err(error) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {}
                other => {
                    return Err(format!(
                        "expected SQLSTATE 42501 reading ungranted schema as ro_role, got {other:?}"
                    ));
                }
            }
            drop(tx);
        }

        // 6. Table and sequence added AFTER grants by the owner inherit default privileges.
        {
            let mut owner_ddl = PostgresStore::open(&url, &primary_schema, OpenMode::ReadWrite)
                .await
                .map_err(|e| format!("open owner_ddl: {e}"))?;
            let tx = owner_ddl
                .write_transaction("test_add_later_table")
                .await
                .map_err(|e| format!("owner_ddl tx: {e}"))?;
            tx.batch_execute(&format!(
                "CREATE TABLE \"{primary_schema}\".later_migration_probe (\
                     id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                     label TEXT NOT NULL\
                 );\n\
                 CREATE SEQUENCE \"{primary_schema}\".later_migration_seq;"
            ))
            .await
            .map_err(|e| format!("create later table and sequence: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit later DDL: {e}"))?;

            // Catalog report confirms the new objects carry the expected grants automatically.
            let updated_report =
                report_schema_role_grants(&mut owner_ddl, &rw_role, &ro_role, &BTreeSet::new())
                    .await
                    .map_err(|e| format!("report after later DDL: {e}"))?;
            let expected_rw_table: BTreeSet<String> = ["SELECT", "INSERT", "UPDATE", "DELETE"]
                .into_iter()
                .map(str::to_owned)
                .collect();
            let expected_ro_table: BTreeSet<String> =
                ["SELECT"].into_iter().map(str::to_owned).collect();
            let expected_rw_seq: BTreeSet<String> =
                ["USAGE", "SELECT"].into_iter().map(str::to_owned).collect();

            if updated_report
                .read_write
                .table_privileges
                .get("later_migration_probe")
                != Some(&expected_rw_table)
            {
                return Err(format!(
                    "later table did not inherit rw default privileges: {:?}",
                    updated_report.read_write.table_privileges
                ));
            }
            if updated_report
                .read_only
                .table_privileges
                .get("later_migration_probe")
                != Some(&expected_ro_table)
            {
                return Err(format!(
                    "later table did not inherit ro default privileges: {:?}",
                    updated_report.read_only.table_privileges
                ));
            }
            if updated_report
                .read_write
                .sequence_privileges
                .get("later_migration_seq")
                != Some(&expected_rw_seq)
            {
                return Err(format!(
                    "later sequence did not inherit rw default privileges: {:?}",
                    updated_report.read_write.sequence_privileges
                ));
            }
        }

        // Read-write role writes to the newly added table and advances the new sequence.
        {
            let mut rw_raw = PostgresStore::open(&rw_url, &primary_schema, OpenMode::ReadWrite)
                .await
                .map_err(|e| format!("open rw_raw for later table: {e}"))?;
            let tx = rw_raw
                .write_transaction("rw_later_table_write")
                .await
                .map_err(|e| format!("rw later write tx: {e}"))?;
            let seq_rows = tx
                .query_typed(
                    &format!("SELECT nextval('\"{primary_schema}\".later_migration_seq')"),
                    &[],
                )
                .await
                .map_err(|e| format!("rw nextval on later sequence: {e}"))?;
            let next_val: i64 = seq_rows[0].get(0);
            if next_val != 1 {
                return Err(format!("expected nextval 1, got {next_val}"));
            }
            tx.query_typed(
                &format!(
                    "INSERT INTO \"{primary_schema}\".later_migration_probe (label) VALUES ($1)"
                ),
                &[(&"from-rw", Type::TEXT)],
            )
            .await
            .map_err(|e| format!("rw insert into later table: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit rw later write: {e}"))?;
        }

        // Read-only role reads the newly added table and is refused with 42501 on INSERT.
        {
            let mut ro_later = PostgresStore::open(&ro_url, &primary_schema, OpenMode::ReadOnly)
                .await
                .map_err(|e| format!("open ro_later: {e}"))?;
            let tx = ro_later
                .read_transaction()
                .await
                .map_err(|e| format!("ro_later read tx: {e}"))?;
            let rows = tx
                .query_typed(
                    &format!("SELECT label FROM \"{primary_schema}\".later_migration_probe"),
                    &[],
                )
                .await
                .map_err(|e| format!("ro select from later table: {e}"))?;
            let label: String = rows
                .first()
                .ok_or_else(|| "expected one row in later_migration_probe".to_owned())?
                .get(0);
            if label != "from-rw" {
                return Err(format!("unexpected label in later table: {label:?}"));
            }
            tx.commit().await.map_err(|e| format!("commit ro_later read: {e}"))?;

            let mut ro_later_write =
                PostgresStore::open(&ro_url, &primary_schema, OpenMode::ReadWrite)
                    .await
                    .map_err(|e| format!("open ro_later_write: {e}"))?;
            let tx = ro_later_write
                .write_transaction("ro_later_insert_probe")
                .await
                .map_err(|e| format!("ro_later_write tx: {e}"))?;
            match tx
                .query_typed(
                    &format!(
                        "INSERT INTO \"{primary_schema}\".later_migration_probe (label) VALUES ($1)"
                    ),
                    &[(&"denied", Type::TEXT)],
                )
                .await
            {
                Err(error) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {}
                other => {
                    return Err(format!(
                        "expected SQLSTATE 42501 inserting into later table as ro_role, got {other:?}"
                    ));
                }
            }
            drop(tx);
        }

        // 7. Read-only open against a schema that has never been migrated refuses by name and
        // creates nothing.
        {
            let tx = admin
                .write_transaction("test_create_unmigrated_schema")
                .await
                .map_err(|e| format!("create unmigrated schema tx: {e}"))?;
            tx.batch_execute(&format!(
                "CREATE SCHEMA \"{unmigrated_schema}\";\n\
                 GRANT USAGE ON SCHEMA \"{unmigrated_schema}\" TO \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("create unmigrated schema: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit unmigrated schema: {e}"))?;
        }
        match PostgresStore::open(&ro_url, &unmigrated_schema, OpenMode::ReadOnly).await {
            Err(StorageError::Conflict {
                capability: StorageCapability::Sql,
                operation,
                ..
            }) if operation == "postgres_schema_version" => {}
            other => {
                return Err(format!(
                    "expected postgres_schema_version refusal for unmigrated schema, got {:?}",
                    other.map(|_| ())
                ));
            }
        }
        let unmigrated_tables = count(
            &mut admin,
            &format!(
                "SELECT count(*) FROM information_schema.tables \
                 WHERE table_schema = '{unmigrated_schema}'"
            ),
        )
        .await;
        if unmigrated_tables != 0 {
            return Err(format!(
                "read-only open created {unmigrated_tables} tables in unmigrated schema"
            ));
        }

        // Also check an absent schema name refuses by name and creates no schema.
        match PostgresStore::open(&ro_url, &absent_schema, OpenMode::ReadOnly).await {
            Err(StorageError::Conflict {
                capability: StorageCapability::Sql,
                operation,
                ..
            }) if operation == "postgres_schema_version" => {}
            other => {
                return Err(format!(
                    "expected postgres_schema_version refusal for absent schema, got {:?}",
                    other.map(|_| ())
                ));
            }
        }
        let absent_exists = count(
            &mut admin,
            &format!(
                "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{absent_schema}'"
            ),
        )
        .await;
        if absent_exists != 0 {
            return Err("read-only open created absent schema".into());
        }

        drop(ro_stores);
        drop(rw_stores);
        drop(owner_stores);
        drop(other_stores);
        drop(owner_check_store);
        Ok(())
    }
    .await;

    // Always clean up schemas (removing ACL & default-privilege dependencies) before dropping roles.
    drop_schema_by_name(&mut admin, &primary_schema).await;
    drop_schema_by_name(&mut admin, &other_schema).await;
    drop_schema_by_name(&mut admin, &unmigrated_schema).await;
    drop_schema_by_name(&mut admin, &absent_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("role grants and isolation checks passed");
}

#[tokio::test]
async fn grant_schema_roles_refuses_invalid_or_duplicate_role_names_before_touching_database() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("roles_invalid");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");

    let outcome: Result<(), String> = async {
        match grant_schema_roles(&mut store, "Upper", "khive_ro").await {
            Err(StorageError::InvalidInput { operation, .. })
                if operation == "postgres_grant_roles" => {}
            other => return Err(format!("expected InvalidInput for Upper, got {other:?}")),
        }
        match grant_schema_roles(&mut store, "khive_rw", "pg_monitor").await {
            Err(StorageError::InvalidInput { operation, .. })
                if operation == "postgres_grant_roles" => {}
            other => {
                return Err(format!(
                    "expected InvalidInput for pg_monitor, got {other:?}"
                ))
            }
        }
        match grant_schema_roles(&mut store, "same_role", "same_role").await {
            Err(StorageError::InvalidInput { operation, .. })
                if operation == "postgres_grant_roles" => {}
            other => {
                return Err(format!(
                    "expected InvalidInput for duplicate role, got {other:?}"
                ))
            }
        }
        match report_role_grants(&mut store, "khive_missing_role_probe", &BTreeSet::new()).await {
            Err(StorageError::NotFound {
                resource: "postgres_role",
                ..
            }) => {}
            other => {
                return Err(format!(
                    "expected NotFound for missing role in report, got {other:?}"
                ));
            }
        }
        Ok(())
    }
    .await;

    drop_schema(&mut store).await;
    outcome.expect("invalid role checks passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_public_table_insert_grant() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_pub_anchor");
    let test_schema = fresh_schema("roles_pub");
    let rw_role = random_role_name("pub_rw");
    let ro_role = random_role_name("pub_ro");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_pub")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';"
        ))
        .await
        .expect("create roles");
        tx.commit().await.expect("commit create roles");
    }

    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        if !baseline.has_expected_read_only_grants()
            || !baseline.effective_writable_tables.is_empty()
        {
            return Err(format!(
                "expected clean read-only baseline, got {baseline:?}"
            ));
        }

        // Grant INSERT on one table in the test schema to PUBLIC.
        let tx = owner_store
            .write_transaction("test_grant_public_insert")
            .await
            .map_err(|e| format!("grant public tx: {e}"))?;
        tx.batch_execute(&format!(
            "GRANT INSERT ON \"{test_schema}\".entities TO PUBLIC;"
        ))
        .await
        .map_err(|e| format!("grant insert to public: {e}"))?;
        tx.commit()
            .await
            .map_err(|e| format!("commit public grant: {e}"))?;

        let report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after public grant: {e}"))?;
        if report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false after PUBLIC INSERT grant, got {report:?}"
            ));
        }
        if !report.effective_writable_tables.contains("entities")
            || report.effective_writable_tables.len() != 1
        {
            return Err(format!(
                "expected effective_writable_tables to name only entities, got {:?}",
                report.effective_writable_tables
            ));
        }

        // The read-only role itself sees the same report from a read-only connection.
        let mut ro_store = PostgresStore::open(&ro_url, &test_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open ro_store: {e}"))?;
        let ro_report = report_role_grants(&mut ro_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro_store report_role_grants: {e}"))?;
        let ro_view = without_outside_definer_routines(ro_report);
        let owner_view = without_outside_definer_routines(report);
        if ro_view != owner_view {
            return Err(format!(
                "report mismatch on ro connection: {ro_view:?} vs {owner_view:?}"
            ));
        }
        drop(ro_store);
        drop(owner_store);
        Ok(())
    }
    .await;

    // Revoke PUBLIC grant before dropping schema and roles, even on failure.
    revoke_public_if_present(
        &mut admin,
        &format!("REVOKE INSERT ON \"{test_schema}\".entities FROM PUBLIC;"),
    )
    .await;
    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("PUBLIC table insert grant check passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_inherited_parent_role_table_insert_grant() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_parent_anchor");
    let test_schema = fresh_schema("roles_parent");
    let rw_role = random_role_name("par_rw");
    let ro_role = random_role_name("par_ro");
    let parent_role = random_role_name("par_grp");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_parent")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{parent_role}\" NOLOGIN;\n\
             GRANT \"{parent_role}\" TO \"{ro_role}\";"
        ))
        .await
        .expect("create roles and membership");
        tx.commit().await.expect("commit create roles");
    }

    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        if !baseline.has_expected_read_only_grants()
            || !baseline.effective_writable_tables.is_empty()
        {
            return Err(format!(
                "expected clean read-only baseline, got {baseline:?}"
            ));
        }

        // Grant INSERT on one table to the parent role that ro_role inherits from.
        let tx = owner_store
            .write_transaction("test_grant_parent_insert")
            .await
            .map_err(|e| format!("grant parent tx: {e}"))?;
        tx.batch_execute(&format!(
            "GRANT INSERT ON \"{test_schema}\".entities TO \"{parent_role}\";"
        ))
        .await
        .map_err(|e| format!("grant insert to parent role: {e}"))?;
        tx.commit()
            .await
            .map_err(|e| format!("commit parent grant: {e}"))?;

        let report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after parent grant: {e}"))?;
        if report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false after parent role INSERT grant, got {report:?}"
            ));
        }
        if !report.effective_writable_tables.contains("entities")
            || report.effective_writable_tables.len() != 1
        {
            return Err(format!(
                "expected effective_writable_tables to name only entities, got {:?}",
                report.effective_writable_tables
            ));
        }

        let mut ro_store = PostgresStore::open(&ro_url, &test_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open ro_store: {e}"))?;
        let ro_report = report_role_grants(&mut ro_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro_store report_role_grants: {e}"))?;
        if ro_report != report {
            return Err(format!(
                "report mismatch on ro connection: {ro_report:?} vs {report:?}"
            ));
        }
        drop(ro_store);
        drop(owner_store);
        Ok(())
    }
    .await;

    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role, &parent_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("inherited parent role table insert grant check passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_direct_sequence_usage_and_update_grants() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_seq_anchor");
    let test_schema = fresh_schema("roles_seq");
    let rw_role = random_role_name("seq_rw");
    let ro_role = random_role_name("seq_ro");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_seq")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';"
        ))
        .await
        .expect("create roles");
        tx.commit().await.expect("commit create roles");
    }

    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        // Create a dedicated sequence in the schema so the check has an explicit target name.
        {
            let tx = owner_store
                .write_transaction("test_create_probe_sequence")
                .await
                .map_err(|e| format!("create sequence tx: {e}"))?;
            tx.batch_execute(&format!("CREATE SEQUENCE \"{test_schema}\".ro_probe_seq;"))
                .await
                .map_err(|e| format!("create probe sequence: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit create sequence: {e}"))?;
        }

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        if !baseline.has_expected_read_only_grants()
            || !baseline.effective_writable_sequences.is_empty()
        {
            return Err(format!("expected clean read-only baseline, got {baseline:?}"));
        }

        // Grant USAGE on the sequence directly to the read-only role.
        {
            let tx = owner_store
                .write_transaction("test_grant_seq_usage")
                .await
                .map_err(|e| format!("grant seq usage tx: {e}"))?;
            tx.batch_execute(&format!(
                "GRANT USAGE ON SEQUENCE \"{test_schema}\".ro_probe_seq TO \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("grant sequence usage: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit sequence usage: {e}"))?;
        }

        let usage_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after sequence usage: {e}"))?;
        if usage_report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false after sequence USAGE grant, got {usage_report:?}"
            ));
        }
        if !usage_report
            .effective_writable_sequences
            .contains("ro_probe_seq")
            || usage_report.effective_writable_sequences.len() != 1
        {
            return Err(format!(
                "expected effective_writable_sequences to name only ro_probe_seq, got {:?}",
                usage_report.effective_writable_sequences
            ));
        }

        let mut ro_store = PostgresStore::open(&ro_url, &test_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open ro_store: {e}"))?;
        let ro_report = report_role_grants(&mut ro_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro_store report_role_grants: {e}"))?;
        if ro_report != usage_report {
            return Err(format!(
                "report mismatch on ro connection: {ro_report:?} vs {usage_report:?}"
            ));
        }
        drop(ro_store);

        // Swap USAGE for UPDATE and verify UPDATE on a sequence is also rejected.
        {
            let tx = owner_store
                .write_transaction("test_grant_seq_update")
                .await
                .map_err(|e| format!("grant seq update tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE USAGE ON SEQUENCE \"{test_schema}\".ro_probe_seq FROM \"{ro_role}\";\n\
                 GRANT UPDATE ON SEQUENCE \"{test_schema}\".ro_probe_seq TO \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("swap sequence usage for update: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit sequence update: {e}"))?;
        }

        let update_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after sequence update: {e}"))?;
        if update_report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false after sequence UPDATE grant, got {update_report:?}"
            ));
        }
        if !update_report
            .effective_writable_sequences
            .contains("ro_probe_seq")
        {
            return Err(format!(
                "expected effective_writable_sequences to name ro_probe_seq, got {:?}",
                update_report.effective_writable_sequences
            ));
        }

        drop(owner_store);
        Ok(())
    }
    .await;

    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("direct sequence usage and update grant check passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_public_and_inherited_default_privileges_and_schema_create() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_def_anchor");
    let test_schema = fresh_schema("roles_def");
    let rw_role = random_role_name("def_rw");
    let ro_role = random_role_name("def_ro");
    let parent_role = random_role_name("def_par");
    let grandparent_role = random_role_name("def_gp");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_def")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{parent_role}\" NOLOGIN;\n\
             CREATE ROLE \"{grandparent_role}\" NOLOGIN;\n\
             GRANT \"{grandparent_role}\" TO \"{parent_role}\";\n\
             GRANT \"{parent_role}\" TO \"{ro_role}\";"
        ))
        .await
        .expect("create roles and hierarchy");
        tx.commit().await.expect("commit create roles");
    }

    let mut schema_owner_for_cleanup: Option<String> = None;

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        schema_owner_for_cleanup = Some(baseline.schema_owner.clone());
        let owner = baseline.schema_owner.clone();
        if !baseline.has_expected_read_only_grants() {
            return Err(format!("expected clean read-only baseline, got {baseline:?}"));
        }

        // 1. Default sequence USAGE granted to PUBLIC breaks the read-only verdict.
        {
            let tx = owner_store
                .write_transaction("test_default_seq_public")
                .await
                .map_err(|e| format!("default seq public tx: {e}"))?;
            tx.batch_execute(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{owner}\" IN SCHEMA \"{test_schema}\" \
                 GRANT USAGE ON SEQUENCES TO PUBLIC;"
            ))
            .await
            .map_err(|e| format!("alter default seq public: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }
        let seq_def_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after default seq public: {e}"))?;
        if seq_def_report.has_expected_read_only_grants()
            || !seq_def_report.default_sequence_privileges.contains("USAGE")
        {
            return Err(format!(
                "expected PUBLIC default sequence USAGE to fail read-only verdict, got {seq_def_report:?}"
            ));
        }
        {
            let tx = owner_store
                .write_transaction("test_revoke_default_seq_public")
                .await
                .map_err(|e| format!("revoke default seq public tx: {e}"))?;
            tx.batch_execute(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{owner}\" IN SCHEMA \"{test_schema}\" \
                 REVOKE USAGE ON SEQUENCES FROM PUBLIC;"
            ))
            .await
            .map_err(|e| format!("revoke default seq public: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        // 2. Default table INSERT granted to a transitive ancestor role breaks the verdict.
        {
            let tx = owner_store
                .write_transaction("test_default_table_grandparent")
                .await
                .map_err(|e| format!("default table grandparent tx: {e}"))?;
            tx.batch_execute(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{owner}\" IN SCHEMA \"{test_schema}\" \
                 GRANT INSERT ON TABLES TO \"{grandparent_role}\";"
            ))
            .await
            .map_err(|e| format!("alter default table grandparent: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }
        let table_def_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after default table grandparent: {e}"))?;
        if table_def_report.has_expected_read_only_grants()
            || !table_def_report.default_table_privileges.contains("INSERT")
        {
            return Err(format!(
                "expected inherited default table INSERT to fail read-only verdict, got {table_def_report:?}"
            ));
        }
        {
            let tx = owner_store
                .write_transaction("test_revoke_default_table_grandparent")
                .await
                .map_err(|e| format!("revoke default table grandparent tx: {e}"))?;
            tx.batch_execute(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{owner}\" IN SCHEMA \"{test_schema}\" \
                 REVOKE INSERT ON TABLES FROM \"{grandparent_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke default table grandparent: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        // 3. Schema CREATE granted to PUBLIC breaks the read-only verdict.
        {
            let tx = owner_store
                .write_transaction("test_schema_create_public")
                .await
                .map_err(|e| format!("schema create public tx: {e}"))?;
            tx.batch_execute(&format!("GRANT CREATE ON SCHEMA \"{test_schema}\" TO PUBLIC;"))
                .await
                .map_err(|e| format!("grant schema create public: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }
        let create_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after schema create public: {e}"))?;
        if create_report.has_expected_read_only_grants() || !create_report.effective_schema_create {
            return Err(format!(
                "expected PUBLIC schema CREATE to fail read-only verdict, got {create_report:?}"
            ));
        }
        {
            let tx = owner_store
                .write_transaction("test_revoke_schema_create_public")
                .await
                .map_err(|e| format!("revoke schema create public tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE CREATE ON SCHEMA \"{test_schema}\" FROM PUBLIC;"
            ))
            .await
            .map_err(|e| format!("revoke schema create public: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        let restored = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("restored report: {e}"))?;
        if !restored.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict restored after revokes, got {restored:?}"
            ));
        }

        drop(owner_store);
        Ok(())
    }
    .await;

    // Best-effort revoke any PUBLIC grants before dropping schema and roles.
    if let Some(owner) = schema_owner_for_cleanup {
        revoke_public_if_present(
            &mut admin,
            &format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{owner}\" IN SCHEMA \"{test_schema}\" \
                 REVOKE USAGE ON SEQUENCES FROM PUBLIC;"
            ),
        )
        .await;
    }
    revoke_public_if_present(
        &mut admin,
        &format!("REVOKE CREATE ON SCHEMA \"{test_schema}\" FROM PUBLIC;"),
    )
    .await;
    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(
        &mut admin,
        &[&rw_role, &ro_role, &parent_role, &grandparent_role],
    )
    .await;
    drop_schema(&mut admin).await;

    outcome.expect("default privilege and schema CREATE checks passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_column_update_grant() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_col_anchor");
    let test_schema = fresh_schema("roles_col");
    let rw_role = random_role_name("col_rw");
    let ro_role = random_role_name("col_ro");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_col")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';"
        ))
        .await
        .expect("create roles");
        tx.commit().await.expect("commit create roles");
    }

    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        if !baseline.has_expected_read_only_grants()
            || !baseline.effective_writable_tables.is_empty()
            || !baseline.effective_writable_column_tables.is_empty()
            || !baseline.effective_write_roles.is_empty()
        {
            return Err(format!(
                "expected clean read-only baseline, got {baseline:?}"
            ));
        }

        // Grant UPDATE on one column of one table directly to the read-only role.
        {
            let tx = owner_store
                .write_transaction("test_grant_column_update")
                .await
                .map_err(|e| format!("grant column update tx: {e}"))?;
            tx.batch_execute(&format!(
                "GRANT UPDATE (name) ON \"{test_schema}\".entities TO \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("grant column update: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit column update: {e}"))?;
        }

        let report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after column update: {e}"))?;
        if report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false after column UPDATE grant, got {report:?}"
            ));
        }
        if !report.effective_writable_tables.contains("entities")
            || report.effective_writable_tables.len() != 1
        {
            return Err(format!(
                "expected effective_writable_tables to name only entities, got {:?}",
                report.effective_writable_tables
            ));
        }
        if !report.effective_writable_column_tables.contains("entities")
            || report.effective_writable_column_tables.len() != 1
        {
            return Err(format!(
                "expected effective_writable_column_tables to name only entities, got {:?}",
                report.effective_writable_column_tables
            ));
        }
        let ro_writes = report.effective_write_roles.get(&ro_role).ok_or_else(|| {
            format!(
                "expected effective_write_roles to name {ro_role}, got {:?}",
                report.effective_write_roles
            )
        })?;
        if !ro_writes.writable_column_tables.contains("entities") {
            return Err(format!(
                "expected {ro_role} writable_column_tables to name entities, got {ro_writes:?}"
            ));
        }

        let mut ro_store = PostgresStore::open(&ro_url, &test_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open ro_store: {e}"))?;
        let ro_report = report_role_grants(&mut ro_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro_store report_role_grants: {e}"))?;
        if ro_report != report {
            return Err(format!(
                "report mismatch on ro connection: {ro_report:?} vs {report:?}"
            ));
        }
        drop(ro_store);

        // Revoking the column UPDATE grant restores the read-only verdict.
        {
            let tx = owner_store
                .write_transaction("test_revoke_column_update")
                .await
                .map_err(|e| format!("revoke column update tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE UPDATE (name) ON \"{test_schema}\".entities FROM \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke column update: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit revoke column update: {e}"))?;
        }
        let restored = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("restored report: {e}"))?;
        if !restored.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict restored after column revoke, got {restored:?}"
            ));
        }

        drop(owner_store);
        Ok(())
    }
    .await;

    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("column UPDATE grant check passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_noinherit_member_role_writes() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_noinh_anchor");
    let test_schema = fresh_schema("roles_noinh");
    let rw_role = random_role_name("noinh_rw");
    let ro_role = random_role_name("noinh_ro");
    let parent_role = random_role_name("noinh_par");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_noinh")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN NOINHERIT PASSWORD '{role_password}';\n\
             CREATE ROLE \"{parent_role}\" NOLOGIN;\n\
             GRANT \"{parent_role}\" TO \"{ro_role}\";"
        ))
        .await
        .expect("create NOINHERIT role and parent membership");
        tx.commit().await.expect("commit create roles");
    }

    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        let owner = baseline.schema_owner.clone();
        if !baseline.has_expected_read_only_grants()
            || !baseline.effective_writable_tables.is_empty()
            || !baseline.effective_write_roles.is_empty()
        {
            return Err(format!("expected clean read-only baseline, got {baseline:?}"));
        }

        // 1. Table INSERT on the non-inherited parent role fails the verdict and names parent_role.
        {
            let tx = owner_store
                .write_transaction("test_grant_noinh_parent_insert")
                .await
                .map_err(|e| format!("grant parent insert tx: {e}"))?;
            tx.batch_execute(&format!(
                "GRANT INSERT ON \"{test_schema}\".entities TO \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("grant insert to parent role: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit parent insert: {e}"))?;
        }
        let insert_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after parent insert: {e}"))?;
        if insert_report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false for NOINHERIT member of writer, got {insert_report:?}"
            ));
        }
        if !insert_report.effective_writable_tables.contains("entities")
            || insert_report.effective_writable_tables.len() != 1
        {
            return Err(format!(
                "expected effective_writable_tables to name only entities, got {:?}",
                insert_report.effective_writable_tables
            ));
        }
        if insert_report.effective_write_roles.contains_key(&ro_role) {
            return Err(format!(
                "NOINHERIT role {ro_role} should not carry inherited writes directly: {:?}",
                insert_report.effective_write_roles
            ));
        }
        let parent_writes = insert_report
            .effective_write_roles
            .get(&parent_role)
            .ok_or_else(|| {
                format!(
                    "expected effective_write_roles to name {parent_role}, got {:?}",
                    insert_report.effective_write_roles
                )
            })?;
        if !parent_writes.writable_tables.contains("entities") {
            return Err(format!(
                "expected {parent_role} writable_tables to name entities, got {parent_writes:?}"
            ));
        }

        let mut ro_store = PostgresStore::open(&ro_url, &test_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open ro_store: {e}"))?;
        let ro_report = report_role_grants(&mut ro_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro_store report_role_grants: {e}"))?;
        if ro_report != insert_report {
            return Err(format!(
                "report mismatch on ro connection: {ro_report:?} vs {insert_report:?}"
            ));
        }
        drop(ro_store);

        {
            let tx = owner_store
                .write_transaction("test_revoke_noinh_parent_insert")
                .await
                .map_err(|e| format!("revoke parent insert tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE INSERT ON \"{test_schema}\".entities FROM \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke parent insert: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        // 2. Column UPDATE on the non-inherited parent role fails the verdict and names parent_role.
        {
            let tx = owner_store
                .write_transaction("test_grant_noinh_parent_col")
                .await
                .map_err(|e| format!("grant parent col tx: {e}"))?;
            tx.batch_execute(&format!(
                "GRANT UPDATE (name) ON \"{test_schema}\".entities TO \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("grant parent col update: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }
        let col_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after parent col update: {e}"))?;
        if col_report.has_expected_read_only_grants()
            || !col_report
                .effective_write_roles
                .get(&parent_role)
                .is_some_and(|w| w.writable_column_tables.contains("entities"))
        {
            return Err(format!(
                "expected parent column UPDATE to fail verdict and name {parent_role}, got {col_report:?}"
            ));
        }
        {
            let tx = owner_store
                .write_transaction("test_revoke_noinh_parent_col")
                .await
                .map_err(|e| format!("revoke parent col tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE UPDATE (name) ON \"{test_schema}\".entities FROM \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke parent col update: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        // 3. Schema CREATE on the non-inherited parent role fails the verdict and names parent_role.
        {
            let tx = owner_store
                .write_transaction("test_grant_noinh_parent_create")
                .await
                .map_err(|e| format!("grant parent create tx: {e}"))?;
            tx.batch_execute(&format!(
                "GRANT CREATE ON SCHEMA \"{test_schema}\" TO \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("grant parent schema create: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }
        let create_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after parent schema create: {e}"))?;
        if create_report.has_expected_read_only_grants()
            || !create_report.effective_schema_create
            || !create_report
                .effective_write_roles
                .get(&parent_role)
                .is_some_and(|w| w.schema_create)
        {
            return Err(format!(
                "expected parent schema CREATE to fail verdict and name {parent_role}, got {create_report:?}"
            ));
        }
        {
            let tx = owner_store
                .write_transaction("test_revoke_noinh_parent_create")
                .await
                .map_err(|e| format!("revoke parent create tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE CREATE ON SCHEMA \"{test_schema}\" FROM \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke parent schema create: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        // 4. Sequence USAGE on the non-inherited parent role fails the verdict and names parent_role.
        {
            let tx = owner_store
                .write_transaction("test_grant_noinh_parent_seq")
                .await
                .map_err(|e| format!("grant parent seq tx: {e}"))?;
            tx.batch_execute(&format!(
                "CREATE SEQUENCE \"{test_schema}\".noinh_probe_seq;\n\
                 GRANT USAGE ON SEQUENCE \"{test_schema}\".noinh_probe_seq TO \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("grant parent seq usage: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }
        let seq_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after parent seq usage: {e}"))?;
        if seq_report.has_expected_read_only_grants()
            || !seq_report
                .effective_write_roles
                .get(&parent_role)
                .is_some_and(|w| w.writable_sequences.contains("noinh_probe_seq"))
        {
            return Err(format!(
                "expected parent sequence USAGE to fail verdict and name {parent_role}, got {seq_report:?}"
            ));
        }
        {
            let tx = owner_store
                .write_transaction("test_revoke_noinh_parent_seq")
                .await
                .map_err(|e| format!("revoke parent seq tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE USAGE ON SEQUENCE \"{test_schema}\".noinh_probe_seq FROM \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke parent seq usage: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        // 5. Default table INSERT on the non-inherited parent role fails the verdict and names parent_role.
        {
            let tx = owner_store
                .write_transaction("test_grant_noinh_parent_def")
                .await
                .map_err(|e| format!("grant parent default tx: {e}"))?;
            tx.batch_execute(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{owner}\" IN SCHEMA \"{test_schema}\" \
                 GRANT INSERT ON TABLES TO \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("grant parent default table insert: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }
        let def_report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after parent default table insert: {e}"))?;
        if def_report.has_expected_read_only_grants()
            || !def_report
                .effective_write_roles
                .get(&parent_role)
                .is_some_and(|w| w.default_table_writes.contains("INSERT"))
        {
            return Err(format!(
                "expected parent default INSERT to fail verdict and name {parent_role}, got {def_report:?}"
            ));
        }
        {
            let tx = owner_store
                .write_transaction("test_revoke_noinh_parent_def")
                .await
                .map_err(|e| format!("revoke parent default tx: {e}"))?;
            tx.batch_execute(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{owner}\" IN SCHEMA \"{test_schema}\" \
                 REVOKE INSERT ON TABLES FROM \"{parent_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke parent default table insert: {e}"))?;
            tx.commit().await.map_err(|e| format!("commit: {e}"))?;
        }

        let restored = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("restored report: {e}"))?;
        if !restored.has_expected_read_only_grants() || !restored.effective_write_roles.is_empty() {
            return Err(format!(
                "expected clean read-only verdict restored after revokes, got {restored:?}"
            ));
        }

        drop(owner_store);
        Ok(())
    }
    .await;

    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role, &parent_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("NOINHERIT member role write checks passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_table_trigger_grant() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_trg_anchor");
    let test_schema = fresh_schema("roles_trg");
    let rw_role = random_role_name("trg_rw");
    let ro_role = random_role_name("trg_ro");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_trg")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';"
        ))
        .await
        .expect("create roles");
        tx.commit().await.expect("commit create roles");
    }

    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        if !baseline.has_expected_read_only_grants()
            || !baseline.effective_writable_tables.is_empty()
            || !baseline.effective_write_roles.is_empty()
        {
            return Err(format!(
                "expected clean read-only baseline, got {baseline:?}"
            ));
        }

        // Grant TRIGGER on one table directly to the read-only role.
        {
            let tx = owner_store
                .write_transaction("test_grant_table_trigger")
                .await
                .map_err(|e| format!("grant table trigger tx: {e}"))?;
            tx.batch_execute(&format!(
                "GRANT TRIGGER ON \"{test_schema}\".entities TO \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("grant trigger: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit trigger grant: {e}"))?;
        }

        let report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after trigger grant: {e}"))?;
        if report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false after TRIGGER grant, got {report:?}"
            ));
        }
        if !report.effective_writable_tables.contains("entities")
            || report.effective_writable_tables.len() != 1
        {
            return Err(format!(
                "expected effective_writable_tables to name only entities, got {:?}",
                report.effective_writable_tables
            ));
        }
        if !report.effective_writable_column_tables.is_empty() {
            return Err(format!(
                "TRIGGER grant should not report column write privileges, got {:?}",
                report.effective_writable_column_tables
            ));
        }
        let ro_writes = report.effective_write_roles.get(&ro_role).ok_or_else(|| {
            format!(
                "expected effective_write_roles to name {ro_role}, got {:?}",
                report.effective_write_roles
            )
        })?;
        if !ro_writes.writable_tables.contains("entities") {
            return Err(format!(
                "expected {ro_role} writable_tables to name entities, got {ro_writes:?}"
            ));
        }

        let mut ro_store = PostgresStore::open(&ro_url, &test_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open ro_store: {e}"))?;
        let ro_report = report_role_grants(&mut ro_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro_store report_role_grants: {e}"))?;
        if ro_report != report {
            return Err(format!(
                "report mismatch on ro connection: {ro_report:?} vs {report:?}"
            ));
        }
        drop(ro_store);

        // Revoking TRIGGER restores the read-only verdict.
        {
            let tx = owner_store
                .write_transaction("test_revoke_table_trigger")
                .await
                .map_err(|e| format!("revoke trigger tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE TRIGGER ON \"{test_schema}\".entities FROM \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke trigger: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit revoke trigger: {e}"))?;
        }
        let restored = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("restored report: {e}"))?;
        if !restored.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict restored after trigger revoke, got {restored:?}"
            ));
        }

        drop(owner_store);
        Ok(())
    }
    .await;

    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("table TRIGGER grant check passed");
}

#[tokio::test]
async fn read_only_verdict_fails_on_executable_security_definer_routine() {
    let Some(url) = live_url() else { return };

    let anchor_schema = fresh_schema("roles_def_anchor");
    let test_schema = fresh_schema("roles_def");
    let ext_schema = fresh_schema("roles_def_ext");
    let rw_role = random_role_name("def_rw");
    let ro_role = random_role_name("def_ro");
    let none_role = random_role_name("def_none");
    let role_password = format!("pw_{}", Uuid::new_v4().simple());

    let mut admin = PostgresStore::open(&url, &anchor_schema, OpenMode::ReadWrite)
        .await
        .expect("open anchor store");
    {
        let tx = admin
            .write_transaction("test_create_roles_def")
            .await
            .expect("create roles tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{rw_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{ro_role}\" LOGIN PASSWORD '{role_password}';\n\
             CREATE ROLE \"{none_role}\" NOLOGIN;"
        ))
        .await
        .expect("create roles");
        tx.commit().await.expect("commit create roles");
    }

    let ro_url = url_for_role(&url, &ro_role, &role_password);

    let outcome: Result<(), String> = async {
        let mut owner_store = PostgresStore::open(&url, &test_schema, OpenMode::ReadWrite)
            .await
            .map_err(|e| format!("open test schema: {e}"))?;
        grant_schema_roles(&mut owner_store, &rw_role, &ro_role)
            .await
            .map_err(|e| format!("grant_schema_roles: {e}"))?;

        let baseline = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("baseline report: {e}"))?;
        if !baseline.has_expected_read_only_grants()
            || !baseline.effective_executable_definer_routines.is_empty()
            || !baseline.effective_write_roles.is_empty()
        {
            return Err(format!(
                "expected clean read-only baseline, got {baseline:?}"
            ));
        }

        // The schema owner adds a SECURITY DEFINER routine that deletes rows and grants EXECUTE
        // on it to the read-only role, which can then call it and delete through it.
        {
            let tx = owner_store
                .write_transaction("test_create_definer_routine")
                .await
                .map_err(|e| format!("create definer routine tx: {e}"))?;
            tx.batch_execute(&format!(
                "CREATE FUNCTION \"{test_schema}\".purge_entities(keep integer) RETURNS void \
                 LANGUAGE sql SECURITY DEFINER \
                 AS $$ DELETE FROM \"{test_schema}\".entities WHERE keep < 0 $$;\n\
                 REVOKE EXECUTE ON FUNCTION \"{test_schema}\".purge_entities(integer) FROM PUBLIC;\n\
                 GRANT EXECUTE ON FUNCTION \"{test_schema}\".purge_entities(integer) \
                 TO \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("create definer routine: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit definer routine: {e}"))?;
        }

        let report = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after definer routine: {e}"))?;
        if report.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false with an executable definer routine, got {report:?}"
            ));
        }
        let expected_routine = "purge_entities(integer)".to_owned();
        if report.effective_executable_definer_routines
            != BTreeSet::from([expected_routine.clone()])
        {
            return Err(format!(
                "expected effective_executable_definer_routines to name only {expected_routine}, got {:?}",
                report.effective_executable_definer_routines
            ));
        }
        let ro_writes = report.effective_write_roles.get(&ro_role).ok_or_else(|| {
            format!(
                "expected effective_write_roles to name {ro_role}, got {:?}",
                report.effective_write_roles
            )
        })?;
        if !ro_writes.executable_definer_routines.contains(&expected_routine) {
            return Err(format!(
                "expected {ro_role} executable_definer_routines to name {expected_routine}, got {ro_writes:?}"
            ));
        }
        if !report.effective_writable_tables.is_empty() {
            return Err(format!(
                "a definer routine should not report table write privileges, got {:?}",
                report.effective_writable_tables
            ));
        }

        let mut ro_store = PostgresStore::open(&ro_url, &test_schema, OpenMode::ReadOnly)
            .await
            .map_err(|e| format!("open ro_store: {e}"))?;
        let ro_report = report_role_grants(&mut ro_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("ro_store report_role_grants: {e}"))?;
        if ro_report != report {
            return Err(format!(
                "report mismatch on ro connection: {ro_report:?} vs {report:?}"
            ));
        }
        drop(ro_store);

        // Revoking EXECUTE from the read-only role restores the verdict; the routine stays.
        {
            let tx = owner_store
                .write_transaction("test_revoke_definer_execute")
                .await
                .map_err(|e| format!("revoke definer execute tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE EXECUTE ON FUNCTION \"{test_schema}\".purge_entities(integer) \
                 FROM \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke definer execute: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit revoke definer execute: {e}"))?;
        }
        let restored = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("restored report: {e}"))?;
        if !restored.has_expected_read_only_grants()
            || !restored.effective_executable_definer_routines.is_empty()
        {
            return Err(format!(
                "expected read-only verdict restored after EXECUTE revoke, got {restored:?}"
            ));
        }

        // A SECURITY DEFINER routine in another schema counts when its owner can write the
        // inspected schema, whoever that owner is: here the read-write role owns `purge_remote`
        // (EXECUTE granted to the read-only role) and `public_purge` (EXECUTE left to PUBLIC).
        // A routine the caller names as trusted leaves the verdict and is listed as trusted. A
        // definer routine there whose owner holds nothing on the inspected schema stays out of
        // the report. The admin connection need not be a superuser: it takes membership in the
        // two owner roles so `ALTER FUNCTION ... OWNER TO` passes, and they get CREATE on the
        // outside schema, which a new owner needs.
        {
            let tx = admin
                .write_transaction("test_create_external_definer_routines")
                .await
                .map_err(|e| format!("create external definer routines tx: {e}"))?;
            tx.batch_execute(&format!(
                "CREATE SCHEMA \"{ext_schema}\";\n\
                 GRANT \"{rw_role}\" TO CURRENT_USER;\n\
                 GRANT \"{none_role}\" TO CURRENT_USER;\n\
                 GRANT CREATE ON SCHEMA \"{ext_schema}\" TO \"{rw_role}\", \"{none_role}\";\n\
                 CREATE FUNCTION \"{ext_schema}\".purge_remote(keep integer) RETURNS void \
                 LANGUAGE sql SECURITY DEFINER \
                 AS $$ DELETE FROM \"{test_schema}\".entities WHERE keep < 0 $$;\n\
                 ALTER FUNCTION \"{ext_schema}\".purge_remote(integer) OWNER TO \"{rw_role}\";\n\
                 REVOKE EXECUTE ON FUNCTION \"{ext_schema}\".purge_remote(integer) FROM PUBLIC;\n\
                 GRANT EXECUTE ON FUNCTION \"{ext_schema}\".purge_remote(integer) \
                 TO \"{ro_role}\";\n\
                 CREATE FUNCTION \"{ext_schema}\".public_purge(keep integer) RETURNS void \
                 LANGUAGE sql SECURITY DEFINER \
                 AS $$ DELETE FROM \"{test_schema}\".entities WHERE keep < 0 $$;\n\
                 ALTER FUNCTION \"{ext_schema}\".public_purge(integer) OWNER TO \"{rw_role}\";\n\
                 CREATE FUNCTION \"{ext_schema}\".harmless(keep integer) RETURNS integer \
                 LANGUAGE sql SECURITY DEFINER AS $$ SELECT keep $$;\n\
                 ALTER FUNCTION \"{ext_schema}\".harmless(integer) OWNER TO \"{none_role}\";\n\
                 REVOKE EXECUTE ON FUNCTION \"{ext_schema}\".harmless(integer) FROM PUBLIC;\n\
                 GRANT EXECUTE ON FUNCTION \"{ext_schema}\".harmless(integer) \
                 TO \"{ro_role}\";\n\
                 GRANT USAGE ON SCHEMA \"{ext_schema}\" TO \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("create external definer routines: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit external definer routines: {e}"))?;
        }
        let external = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("report after external definer routine: {e}"))?;
        let expected_external = format!("{ext_schema}.purge_remote(integer)");
        let expected_public = format!("{ext_schema}.public_purge(integer)");
        if external.has_expected_read_only_grants() {
            return Err(format!(
                "expected read-only verdict false with external definer routines, got {external:?}"
            ));
        }
        if external.effective_executable_definer_routines
            != BTreeSet::from([expected_external.clone(), expected_public.clone()])
            || !external.trusted_definer_routines.is_empty()
        {
            return Err(format!(
                "expected effective_executable_definer_routines to name {expected_external} and {expected_public} with nothing trusted, got {:?} and {:?}",
                external.effective_executable_definer_routines, external.trusted_definer_routines
            ));
        }

        // Trusting one routine moves it to the trusted list and leaves the other counted.
        let trust_public = BTreeSet::from([expected_public.clone()]);
        let trusted = report_role_grants(&mut owner_store, &ro_role, &trust_public)
            .await
            .map_err(|e| format!("report with trusted routines: {e}"))?;
        if trusted.has_expected_read_only_grants()
            || trusted.effective_executable_definer_routines
                != BTreeSet::from([expected_external.clone()])
            || trusted.trusted_definer_routines != trust_public
        {
            return Err(format!(
                "expected only {expected_public} trusted and {expected_external} still counted, got {trusted:?}"
            ));
        }
        let ro_external = external.effective_write_roles.get(&ro_role).ok_or_else(|| {
            format!(
                "expected effective_write_roles to name {ro_role}, got {:?}",
                external.effective_write_roles
            )
        })?;
        if !ro_external
            .executable_definer_routines
            .contains(&expected_external)
        {
            return Err(format!(
                "expected {ro_role} executable_definer_routines to name {expected_external}, got {ro_external:?}"
            ));
        }

        {
            let tx = admin
                .write_transaction("test_revoke_external_definer_execute")
                .await
                .map_err(|e| format!("revoke external definer execute tx: {e}"))?;
            tx.batch_execute(&format!(
                "REVOKE EXECUTE ON FUNCTION \"{ext_schema}\".purge_remote(integer) \
                 FROM \"{ro_role}\";"
            ))
            .await
            .map_err(|e| format!("revoke external definer execute: {e}"))?;
            tx.commit()
                .await
                .map_err(|e| format!("commit revoke external definer execute: {e}"))?;
        }
        let external_restored = report_role_grants(&mut owner_store, &ro_role, &BTreeSet::new())
            .await
            .map_err(|e| format!("external restored report: {e}"))?;
        if external_restored.has_expected_read_only_grants()
            || external_restored.effective_executable_definer_routines
                != BTreeSet::from([expected_public.clone()])
        {
            return Err(format!(
                "expected the untrusted PUBLIC routine to keep the verdict false, got {external_restored:?}"
            ));
        }
        let trusted_restored = report_role_grants(&mut owner_store, &ro_role, &trust_public)
            .await
            .map_err(|e| format!("trusted restored report: {e}"))?;
        if !trusted_restored.has_expected_read_only_grants()
            || !trusted_restored
                .effective_executable_definer_routines
                .is_empty()
            || trusted_restored.trusted_definer_routines != trust_public
        {
            return Err(format!(
                "expected a true verdict with {expected_public} listed as trusted, got {trusted_restored:?}"
            ));
        }

        drop(owner_store);
        Ok(())
    }
    .await;

    drop_schema_by_name(&mut admin, &ext_schema).await;
    drop_schema_by_name(&mut admin, &test_schema).await;
    drop_roles(&mut admin, &[&rw_role, &ro_role, &none_role]).await;
    drop_schema(&mut admin).await;

    outcome.expect("SECURITY DEFINER routine check passed");
}
