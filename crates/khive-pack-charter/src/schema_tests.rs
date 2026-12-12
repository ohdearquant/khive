use super::{CHARTER_POSTGRES_MIGRATIONS, CHARTER_SCHEMA_STATEMENTS};

#[test]
fn every_schema_entry_opens_with_its_one_table() {
    let mut tables = Vec::new();
    for entry in CHARTER_SCHEMA_STATEMENTS {
        let first = entry.lines().next().unwrap_or_default();
        assert!(
            first.starts_with("CREATE TABLE IF NOT EXISTS charter_"),
            "schema entry does not open with its table: {first}"
        );
        assert_eq!(
            entry.matches("CREATE TABLE").count(),
            1,
            "schema entry declares more than one table: {first}"
        );
        tables.push(first.split_whitespace().nth(5).unwrap_or_default());
    }
    tables.sort_unstable();
    tables.dedup();
    assert_eq!(tables.len(), 9, "{tables:?}");
}

#[test]
fn postgres_migrations_pass_validation() {
    khive_storage::validate_pack_postgres_migrations(CHARTER_POSTGRES_MIGRATIONS)
        .expect("charter Postgres migrations must be valid");
}

/// A database that applied a shipped migration holds its checksum (the hex SHA-256 of the text
/// as written) and refuses to open when the text changes, so a shipped migration is never
/// edited: a change goes into a new version.
#[test]
fn shipped_postgres_migrations_keep_their_checksums() {
    use sha2::{Digest, Sha256};

    const SHIPPED: &[(u32, &str)] = &[
        (
            1,
            "ed828fbc00e27755cd8ca4cd49cf3bd953415b8b8fbff00c725b97e7b4e24cb0",
        ),
        (
            2,
            "db9ad5ee0854d5f5af02ddbd0ed2e814c0bb7313c90e400e59db1922b121dd12",
        ),
        (
            3,
            "3004819fdfee8d527de4665a6e56c5384a3a63dffc8acbbe0a399807f4360f13",
        ),
    ];
    for &(version, expected) in SHIPPED {
        let migration = CHARTER_POSTGRES_MIGRATIONS
            .iter()
            .find(|migration| migration.version == version)
            .unwrap_or_else(|| panic!("shipped migration {version} is missing"));
        let actual = format!("{:x}", Sha256::digest(migration.text.as_bytes()));
        assert_eq!(
            actual, expected,
            "shipped migration {version} changed; put the change in a new migration"
        );
    }
}
