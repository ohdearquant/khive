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
        effective_schema_usage: true,
        effective_schema_create: false,
        effective_readable_tables: set(&["entities"]),
        effective_writable_tables: set(&["entities"]),
        effective_writable_column_tables: set(&["entities"]),
        effective_writable_sequences: set(&["entities_seq_seq_seq"]),
        effective_executable_definer_routines: set(&[]),
        platform_definer_routines: set(&[]),
        effective_write_roles: BTreeMap::from([(
            "khive_rw".to_owned(),
            RoleWritePrivileges {
                schema_create: false,
                writable_tables: set(&["entities"]),
                writable_column_tables: set(&["entities"]),
                writable_sequences: set(&["entities_seq_seq_seq"]),
                default_table_writes: set(&["INSERT", "UPDATE", "DELETE"]),
                default_sequence_writes: set(&["USAGE"]),
                executable_definer_routines: set(&[]),
            },
        )]),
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
        effective_schema_usage: true,
        effective_schema_create: false,
        effective_readable_tables: set(&["entities"]),
        effective_writable_tables: set(&[]),
        effective_writable_column_tables: set(&[]),
        effective_writable_sequences: set(&[]),
        effective_executable_definer_routines: set(&[]),
        platform_definer_routines: set(&[]),
        effective_write_roles: BTreeMap::new(),
    };
    assert!(ro.has_expected_read_only_grants());
    assert!(!ro.has_expected_read_write_grants());

    // Effective write access on any table breaks the read-only verdict even when direct ACL is SELECT-only.
    let mut leaked_table = ro.clone();
    leaked_table
        .effective_writable_tables
        .insert("entities".to_owned());
    assert!(!leaked_table.has_expected_read_only_grants());

    // Effective USAGE or UPDATE on any sequence breaks the read-only verdict.
    let mut leaked_seq = ro.clone();
    leaked_seq
        .effective_writable_sequences
        .insert("entities_seq_seq_seq".to_owned());
    assert!(!leaked_seq.has_expected_read_only_grants());

    // Effective CREATE on the schema breaks the read-only verdict.
    let mut leaked_create = ro.clone();
    leaked_create.effective_schema_create = true;
    assert!(!leaked_create.has_expected_read_only_grants());

    // Missing effective USAGE on the schema breaks the read-only verdict.
    let mut missing_usage = ro.clone();
    missing_usage.effective_schema_usage = false;
    assert!(!missing_usage.has_expected_read_only_grants());

    // Missing effective SELECT on a table breaks the read-only verdict.
    let mut missing_select = ro.clone();
    missing_select.effective_readable_tables.clear();
    assert!(!missing_select.has_expected_read_only_grants());

    // Default write privilege on future tables breaks the read-only verdict.
    let mut leaked_default_table = ro.clone();
    leaked_default_table
        .default_table_privileges
        .insert("INSERT".to_owned());
    assert!(!leaked_default_table.has_expected_read_only_grants());

    // Default USAGE or UPDATE on future sequences breaks the read-only verdict; SELECT alone does not.
    let mut leaked_default_seq_usage = ro.clone();
    leaked_default_seq_usage
        .default_sequence_privileges
        .insert("USAGE".to_owned());
    assert!(!leaked_default_seq_usage.has_expected_read_only_grants());

    let mut leaked_default_seq_update = ro.clone();
    leaked_default_seq_update
        .default_sequence_privileges
        .insert("UPDATE".to_owned());
    assert!(!leaked_default_seq_update.has_expected_read_only_grants());

    let mut select_only_default_seq = ro.clone();
    select_only_default_seq
        .default_sequence_privileges
        .insert("SELECT".to_owned());
    assert!(select_only_default_seq.has_expected_read_only_grants());

    // Effective column-level write privilege on any table breaks the read-only verdict.
    let mut leaked_col = ro.clone();
    leaked_col
        .effective_writable_column_tables
        .insert("entities".to_owned());
    assert!(!leaked_col.has_expected_read_only_grants());

    // A reachable member role carrying any write privilege breaks the read-only verdict.
    let mut leaked_member = ro.clone();
    leaked_member.effective_write_roles.insert(
        "khive_writer_parent".to_owned(),
        RoleWritePrivileges {
            writable_tables: set(&["entities"]),
            ..RoleWritePrivileges::default()
        },
    );
    assert!(!leaked_member.has_expected_read_only_grants());

    // An executable SECURITY DEFINER routine in the schema breaks the read-only verdict, whether
    // it is reported for the role as a whole or for one reachable member role.
    let mut leaked_definer = ro.clone();
    leaked_definer
        .effective_executable_definer_routines
        .insert("purge_entities()".to_owned());
    assert!(!leaked_definer.has_expected_read_only_grants());

    let definer_member = RoleWritePrivileges {
        executable_definer_routines: set(&["purge_entities()"]),
        ..RoleWritePrivileges::default()
    };
    assert!(!definer_member.is_empty());
    let mut leaked_definer_member = ro.clone();
    leaked_definer_member
        .effective_write_roles
        .insert("khive_ro".to_owned(), definer_member);
    assert!(!leaked_definer_member.has_expected_read_only_grants());

    // An empty RoleWritePrivileges entry does not break the read-only verdict.
    assert!(RoleWritePrivileges::default().is_empty());
    let mut empty_member = ro.clone();
    empty_member
        .effective_write_roles
        .insert("khive_ro_parent".to_owned(), RoleWritePrivileges::default());
    assert!(empty_member.has_expected_read_only_grants());
}
