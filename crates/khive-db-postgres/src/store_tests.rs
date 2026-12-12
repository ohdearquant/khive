use super::*;

fn held_by_this_build() -> Vec<(i64, String)> {
    MIGRATIONS
        .iter()
        .map(|migration| (migration.version, migration.checksum()))
        .collect()
}

fn refusal_message(error: StorageError) -> String {
    match error {
        StorageError::Conflict {
            capability: StorageCapability::Sql,
            operation,
            message,
        } => {
            assert_eq!(operation, SCHEMA_VERSION_CHECK);
            message
        }
        other => panic!("expected a schema version refusal, got {other:?}"),
    }
}

#[test]
fn a_schema_holding_every_migration_of_this_build_passes() {
    check_versions(&held_by_this_build()).expect("the same migrations");
}

#[test]
fn a_schema_missing_a_migration_is_refused() {
    let mut held = held_by_this_build();
    let removed = held.pop().expect("latest migration");
    assert_eq!(removed.0, 7);
    let held_versions: Vec<i64> = held.iter().map(|(version, _)| *version).collect();
    assert_eq!(held_versions, vec![1, 2, 4, 5, 6]);
    let message = refusal_message(check_versions(&held).expect_err("missing"));
    assert!(message.contains("migration 7 (attachments)"), "{message}");
    assert!(message.contains("is not applied"), "{message}");
}

#[test]
fn a_migration_applied_from_other_text_is_refused() {
    let mut held = held_by_this_build();
    held[0].1 = "0".repeat(64);
    let message = refusal_message(check_versions(&held).expect_err("other text"));
    assert!(message.contains("other text"), "{message}");
}

#[test]
fn a_schema_newer_than_this_build_is_refused() {
    let mut held = held_by_this_build();
    held.push((crate::schema::SCHEMA_VERSION + 1, "f".repeat(64)));
    let message = refusal_message(check_versions(&held).expect_err("newer"));
    assert!(message.contains("does not know"), "{message}");
}

#[test]
fn a_read_only_store_refuses_a_write_by_name() {
    check_writable(OpenMode::ReadWrite, "entity_upsert").expect("writable");
    match check_writable(OpenMode::ReadOnly, "entity_upsert") {
        Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation,
            message,
        }) => {
            assert_eq!(operation, "entity_upsert");
            assert_eq!(message, "the store is open read-only");
        }
        other => panic!("expected a read-only refusal, got {other:?}"),
    }
}

#[test]
fn each_maintenance_operation_is_refused_by_its_name() {
    let names = [
        (Maintenance::CopyDatabase, "copy_database"),
        (Maintenance::WalPin, "wal_pin"),
        (Maintenance::Checkpoint, "checkpoint"),
        (Maintenance::VacuumCapacity, "vacuum_capacity"),
    ];
    for (maintenance, name) in names {
        match maintenance.refusal() {
            StorageError::Unsupported {
                capability: StorageCapability::Sql,
                operation,
                ..
            } => assert_eq!(operation, name),
            other => panic!("expected an unsupported refusal, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_bad_schema_name_is_refused_before_any_connection() {
    // Port 1 on the loopback address: nothing is reached, because the name is checked first.
    let url =
        PostgresUrl::parse("postgres://reader:pw@127.0.0.1:1/d?sslmode=disable").expect("url");
    for name in ["", "Upper", "pg_catalog", "a-b"] {
        match PostgresStore::open(&url, name, OpenMode::ReadOnly).await {
            Err(StorageError::InvalidInput { operation, .. }) => {
                assert_eq!(operation, "postgres_open")
            }
            other => panic!("expected a refused schema name for {name:?}, got {other:?}"),
        }
    }
}

#[test]
fn drop_confirmation_requires_an_exact_schema_name_match() {
    check_drop_confirmation("tenant_a", "tenant_a").expect("exact match");
    for wrong in ["", "tenant_b", "TENANT_A", "tenant_a ", " tenant_a"] {
        match check_drop_confirmation("tenant_a", wrong) {
            Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation,
                ..
            }) => assert_eq!(operation, DROP_SCHEMA),
            other => panic!("expected InvalidInput for confirmation {wrong:?}, got {other:?}"),
        }
    }
}

#[test]
fn lock_tables_sql_quotes_identifiers_and_preserves_name_order() {
    assert_eq!(lock_tables_sql("tenant_a", &[]), None);
    let tables = vec![
        "entities".to_owned(),
        "graph_edges".to_owned(),
        "odd \"name\"".to_owned(),
    ];
    assert_eq!(
        lock_tables_sql("tenant_a", &tables).as_deref(),
        Some(
            "LOCK TABLE \"tenant_a\".\"entities\", \"tenant_a\".\"graph_edges\", \
             \"tenant_a\".\"odd \"\"name\"\"\" IN ACCESS EXCLUSIVE MODE"
        )
    );
}

#[test]
fn drop_qualified_sql_quotes_identifiers_and_uses_restrict() {
    assert_eq!(drop_qualified_sql("TABLE", "tenant_a", &[]), None);
    let names = vec!["entities".to_owned(), "odd \"name\"".to_owned()];
    assert_eq!(
        drop_qualified_sql("TABLE", "tenant_a", &names).as_deref(),
        Some("DROP TABLE \"tenant_a\".\"entities\", \"tenant_a\".\"odd \"\"name\"\"\" RESTRICT")
    );
    assert_eq!(
        drop_qualified_sql("MATERIALIZED VIEW", "tenant_a", &["mv".to_owned()]).as_deref(),
        Some("DROP MATERIALIZED VIEW \"tenant_a\".\"mv\" RESTRICT")
    );
    assert_eq!(
        drop_qualified_sql("SEQUENCE", "tenant_a", &["seq_a".to_owned()]).as_deref(),
        Some("DROP SEQUENCE \"tenant_a\".\"seq_a\" RESTRICT")
    );
}

#[test]
fn drop_routines_sql_quotes_names_and_preserves_identity_arguments() {
    assert_eq!(drop_routines_sql("tenant_a", &[]), None);
    let routines = vec![
        ("noop_trigger".to_owned(), String::new()),
        ("odd \"fn\"".to_owned(), "x integer, OUT y text".to_owned()),
    ];
    assert_eq!(
        drop_routines_sql("tenant_a", &routines).as_deref(),
        Some(
            "DROP ROUTINE \"tenant_a\".\"noop_trigger\"(), \
             \"tenant_a\".\"odd \"\"fn\"\"\"(x integer, OUT y text) RESTRICT"
        )
    );
}

#[tokio::test]
async fn a_missing_or_unparseable_root_cert_is_refused_at_open_before_connecting() {
    let url =
        PostgresUrl::parse("postgres://reader:pw@127.0.0.1:1/d?sslmode=verify-full").expect("url");
    let missing = std::env::temp_dir().join(format!(
        "khive-pg-open-missing-{}.pem",
        uuid::Uuid::new_v4().simple()
    ));
    let missing_opts = OpenOptions {
        root_cert_path: Some(missing),
    };
    match PostgresStore::open_with_options(&url, "khive", OpenMode::ReadOnly, &missing_opts).await {
        Err(StorageError::InvalidInput { operation, .. }) => {
            assert_eq!(operation, "postgres_root_cert");
        }
        other => panic!("expected refused missing root cert at open, got {other:?}"),
    }

    let garbage_path = std::env::temp_dir().join(format!(
        "khive-pg-open-garbage-{}.pem",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&garbage_path, b"not a pem cert").expect("write garbage pem");
    let garbage_opts = OpenOptions {
        root_cert_path: Some(garbage_path.clone()),
    };
    let result =
        PostgresStore::open_with_options(&url, "khive", OpenMode::ReadOnly, &garbage_opts).await;
    let _ = std::fs::remove_file(&garbage_path);
    match result {
        Err(StorageError::InvalidInput { operation, .. }) => {
            assert_eq!(operation, "postgres_root_cert");
        }
        other => panic!("expected refused garbage root cert at open, got {other:?}"),
    }
}
