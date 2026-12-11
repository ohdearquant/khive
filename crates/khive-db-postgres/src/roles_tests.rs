use super::*;

#[test]
fn role_names_follow_the_schema_identifier_rule() {
    for good in ["khive_rw", "khive_ro", "_reader", "app_2", "a"] {
        validate_role_name(good, "role", GRANT_ROLES_OP).expect(good);
    }
    let too_long = "a".repeat(MAX_POSTGRES_IDENTIFIER_BYTES + 1);
    for bad in [
        "",
        "Upper",
        "2role",
        "role-name",
        "role.name",
        "role name",
        "pg_monitor",
        "pg_read_all_data",
        too_long.as_str(),
    ] {
        match validate_role_name(bad, "read_only_role", GRANT_ROLES_OP) {
            Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation,
                message,
            }) => {
                assert_eq!(operation, GRANT_ROLES_OP);
                assert!(message.starts_with("read_only_role "), "{bad:?}: {message}");
            }
            other => panic!("expected InvalidInput for {bad:?}, got {other:?}"),
        }
    }
}

#[test]
fn rendered_grant_sql_covers_schema_tables_sequences_and_default_privileges() {
    let sql = render_grant_sql("kg_main", "khive_owner", "khive_rw", "khive_ro");
    let lower = sql.to_ascii_lowercase();

    // Never creates roles, alters passwords, or changes session state.
    for forbidden in [
        "create role",
        "alter role",
        "password",
        "search_path",
        "set session",
        "prepare ",
    ] {
        assert!(
            !lower.contains(forbidden),
            "unexpected {forbidden} in:\n{sql}"
        );
    }

    assert!(sql.contains("GRANT USAGE ON SCHEMA \"kg_main\" TO \"khive_rw\";"));
    assert!(sql.contains("GRANT USAGE ON SCHEMA \"kg_main\" TO \"khive_ro\";"));
    assert!(sql.contains(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA \"kg_main\" TO \"khive_rw\";"
    ));
    assert!(
        sql.contains("GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA \"kg_main\" TO \"khive_rw\";")
    );
    assert!(sql.contains("GRANT SELECT ON ALL TABLES IN SCHEMA \"kg_main\" TO \"khive_ro\";"));
    assert!(sql.contains(
        "ALTER DEFAULT PRIVILEGES FOR ROLE \"khive_owner\" IN SCHEMA \"kg_main\" \
         GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO \"khive_rw\";"
    ));
    assert!(sql.contains(
        "ALTER DEFAULT PRIVILEGES FOR ROLE \"khive_owner\" IN SCHEMA \"kg_main\" \
         GRANT USAGE, SELECT ON SEQUENCES TO \"khive_rw\";"
    ));
    assert!(sql.contains(
        "ALTER DEFAULT PRIVILEGES FOR ROLE \"khive_owner\" IN SCHEMA \"kg_main\" \
         GRANT SELECT ON TABLES TO \"khive_ro\";"
    ));
}

#[test]
fn report_predicates_distinguish_read_write_and_read_only_grants() {
    let set = |items: &[&str]| {
        items
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<BTreeSet<_>>()
    };
    let rw = RoleGrantReport {
        schema: "kg".to_owned(),
        role: "khive_rw".to_owned(),
        schema_owner: "postgres".to_owned(),
        schema_privileges: set(&["USAGE"]),
        table_privileges: BTreeMap::from([(
            "entities".to_owned(),
            set(&["SELECT", "INSERT", "UPDATE", "DELETE"]),
        )]),
        sequence_privileges: BTreeMap::from([(
            "entities_seq_seq_seq".to_owned(),
            set(&["USAGE", "SELECT"]),
        )]),
        default_table_privileges: set(&["SELECT", "INSERT", "UPDATE", "DELETE"]),
        default_sequence_privileges: set(&["USAGE", "SELECT"]),
    };
    assert!(rw.has_expected_read_write_grants());
    assert!(!rw.has_expected_read_only_grants());

    let ro = RoleGrantReport {
        schema: "kg".to_owned(),
        role: "khive_ro".to_owned(),
        schema_owner: "postgres".to_owned(),
        schema_privileges: set(&["USAGE"]),
        table_privileges: BTreeMap::from([("entities".to_owned(), set(&["SELECT"]))]),
        sequence_privileges: BTreeMap::from([("entities_seq_seq_seq".to_owned(), set(&[]))]),
        default_table_privileges: set(&["SELECT"]),
        default_sequence_privileges: set(&[]),
    };
    assert!(ro.has_expected_read_only_grants());
    assert!(!ro.has_expected_read_write_grants());

    // Any extra write grant on a table breaks the read-only invariant.
    let mut leaked = ro.clone();
    leaked
        .table_privileges
        .get_mut("entities")
        .unwrap()
        .insert("INSERT".to_owned());
    assert!(!leaked.has_expected_read_only_grants());
}
