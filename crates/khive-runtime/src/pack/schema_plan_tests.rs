use khive_storage::{PackPostgresMigration, PackPostgresMigrationError};

use crate::SchemaPlan;

#[test]
fn empty_plan_and_valid_contiguous_migrations_pass() {
    assert!(SchemaPlan::empty().is_empty());
    SchemaPlan::empty()
        .validate_postgres()
        .expect("empty plan is valid");

    const MIGRATIONS: &[PackPostgresMigration] = &[
        PackPostgresMigration {
            version: 1,
            name: "initial",
            text: "CREATE TABLE IF NOT EXISTS {schema}.items (id TEXT PRIMARY KEY);",
        },
        PackPostgresMigration {
            version: 2,
            name: "add_payload",
            text: "ALTER TABLE {schema}.items ADD COLUMN payload JSONB;",
        },
        PackPostgresMigration {
            version: 3,
            name: "add_index",
            text: "CREATE INDEX IF NOT EXISTS idx_items_id ON {schema}.items (id);",
        },
    ];
    let plan = SchemaPlan {
        pack: "example",
        statements: &[],
        postgres: MIGRATIONS,
    };
    assert!(!plan.is_empty());
    plan.validate_postgres().expect("contiguous 1..=3 is valid");
}

#[test]
fn non_contiguous_versions_are_refused() {
    const STARTS_AT_ZERO: &[PackPostgresMigration] = &[PackPostgresMigration {
        version: 0,
        name: "zero",
        text: "CREATE TABLE {schema}.a (id BIGINT);",
    }];
    assert_eq!(
        SchemaPlan {
            pack: "p",
            statements: &[],
            postgres: STARTS_AT_ZERO,
        }
        .validate_postgres(),
        Err(PackPostgresMigrationError::NonContiguousVersion {
            index: 0,
            expected: 1,
            found: 0,
        })
    );

    const STARTS_AT_TWO: &[PackPostgresMigration] = &[PackPostgresMigration {
        version: 2,
        name: "two",
        text: "CREATE TABLE {schema}.a (id BIGINT);",
    }];
    assert_eq!(
        SchemaPlan {
            pack: "p",
            statements: &[],
            postgres: STARTS_AT_TWO,
        }
        .validate_postgres(),
        Err(PackPostgresMigrationError::NonContiguousVersion {
            index: 0,
            expected: 1,
            found: 2,
        })
    );

    const HAS_GAP: &[PackPostgresMigration] = &[
        PackPostgresMigration {
            version: 1,
            name: "one",
            text: "CREATE TABLE {schema}.a (id BIGINT);",
        },
        PackPostgresMigration {
            version: 3,
            name: "three",
            text: "CREATE TABLE {schema}.b (id BIGINT);",
        },
    ];
    assert_eq!(
        SchemaPlan {
            pack: "p",
            statements: &[],
            postgres: HAS_GAP,
        }
        .validate_postgres(),
        Err(PackPostgresMigrationError::NonContiguousVersion {
            index: 1,
            expected: 2,
            found: 3,
        })
    );

    const DUPLICATE_VERSION: &[PackPostgresMigration] = &[
        PackPostgresMigration {
            version: 1,
            name: "one",
            text: "CREATE TABLE {schema}.a (id BIGINT);",
        },
        PackPostgresMigration {
            version: 1,
            name: "one_again",
            text: "CREATE TABLE {schema}.b (id BIGINT);",
        },
    ];
    assert_eq!(
        SchemaPlan {
            pack: "p",
            statements: &[],
            postgres: DUPLICATE_VERSION,
        }
        .validate_postgres(),
        Err(PackPostgresMigrationError::NonContiguousVersion {
            index: 1,
            expected: 2,
            found: 1,
        })
    );
}

#[test]
fn duplicate_or_empty_names_are_refused() {
    const DUPLICATE_NAME: &[PackPostgresMigration] = &[
        PackPostgresMigration {
            version: 1,
            name: "init",
            text: "CREATE TABLE {schema}.a (id BIGINT);",
        },
        PackPostgresMigration {
            version: 2,
            name: "init",
            text: "CREATE TABLE {schema}.b (id BIGINT);",
        },
    ];
    assert_eq!(
        SchemaPlan {
            pack: "p",
            statements: &[],
            postgres: DUPLICATE_NAME,
        }
        .validate_postgres(),
        Err(PackPostgresMigrationError::DuplicateName {
            version: 2,
            name: "init".to_owned(),
        })
    );

    const EMPTY_NAME: &[PackPostgresMigration] = &[PackPostgresMigration {
        version: 1,
        name: "   ",
        text: "CREATE TABLE {schema}.a (id BIGINT);",
    }];
    assert_eq!(
        SchemaPlan {
            pack: "p",
            statements: &[],
            postgres: EMPTY_NAME,
        }
        .validate_postgres(),
        Err(PackPostgresMigrationError::EmptyName { version: 1 })
    );
}

#[test]
fn empty_or_whitespace_text_is_refused() {
    for blank in ["", "   \n\t  "] {
        let migrations = [PackPostgresMigration {
            version: 1,
            name: "blank",
            text: blank,
        }];
        let result = khive_storage::validate_pack_postgres_migrations(&migrations);
        assert_eq!(
            result,
            Err(PackPostgresMigrationError::EmptyText {
                version: 1,
                name: "blank".to_owned(),
            })
        );
    }
}

#[test]
fn a_schema_token_not_followed_by_a_dot_is_refused_with_its_offset() {
    for (sql, offset) in [
        ("GRANT USAGE ON SCHEMA {schema} TO app;", 22),
        (
            "CREATE TABLE {schema}.a (id BIGINT); SELECT '{schema}';",
            45,
        ),
        (
            "CREATE TABLE {schema}.a (id BIGINT); COMMENT ON TABLE {schema}.a IS '{schema}';",
            69,
        ),
        ("CREATE TABLE {schema}", 13),
    ] {
        let migrations = [PackPostgresMigration {
            version: 1,
            name: "bare",
            text: sql,
        }];
        assert_eq!(
            khive_storage::validate_pack_postgres_migrations(&migrations),
            Err(PackPostgresMigrationError::BareSchemaToken {
                version: 1,
                name: "bare".to_owned(),
                offset,
            }),
            "{sql}"
        );
    }
    let qualified = [PackPostgresMigration {
        version: 1,
        name: "qualified",
        text:
            "CREATE TABLE {schema}.a (id BIGINT); COMMENT ON TABLE {schema}.a IS 'in {schema}.a';",
    }];
    assert_eq!(
        khive_storage::validate_pack_postgres_migrations(&qualified),
        Ok(())
    );
}

#[test]
fn search_path_in_migration_text_is_refused_case_insensitively() {
    for sql in [
        "SET search_path TO public; CREATE TABLE {schema}.a (id BIGINT);",
        "SET LOCAL SEARCH_PATH = {schema};",
        "ALTER ROLE app SET Search_Path TO public;",
    ] {
        let migrations = [PackPostgresMigration {
            version: 1,
            name: "bad_path",
            text: sql,
        }];
        let result = khive_storage::validate_pack_postgres_migrations(&migrations);
        assert_eq!(
            result,
            Err(PackPostgresMigrationError::ContainsSearchPath {
                version: 1,
                name: "bad_path".to_owned(),
            })
        );
    }
}

#[test]
fn is_empty_checks_both_sqlite_and_postgres_slots() {
    let sqlite_only = SchemaPlan {
        pack: "s",
        statements: &["CREATE TABLE IF NOT EXISTS t (id INTEGER);"],
        postgres: &[],
    };
    assert!(!sqlite_only.is_empty());

    const PG: &[PackPostgresMigration] = &[PackPostgresMigration {
        version: 1,
        name: "init",
        text: "CREATE TABLE {schema}.t (id BIGINT);",
    }];
    let postgres_only = SchemaPlan {
        pack: "p",
        statements: &[],
        postgres: PG,
    };
    assert!(!postgres_only.is_empty());
}
