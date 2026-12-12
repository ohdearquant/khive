use super::*;

/// The tables the core migrations create.
const TABLES: [&str; 16] = [
    "entities",
    "entities_seq",
    "entity_keys",
    "entity_aliases",
    "graph_edges",
    "graph_edges_seq",
    "notes",
    "notes_seq",
    "events",
    "event_observations",
    "khive_writer_claim",
    "attachments",
    "text_documents",
    "_embedding_models",
    "vector_tables",
    "vector_provenance",
];

fn without_comments(sql: &str) -> String {
    sql.lines()
        .map(|line| line.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Every place `word` stands alone in `text`, by byte offset.
fn word_offsets(text: &str, word: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    text.match_indices(word)
        .map(|(at, _)| at)
        .filter(|&at| {
            let before = at.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(at + word.len()).copied();
            !before.is_some_and(is_word_byte) && !after.is_some_and(is_word_byte)
        })
        .collect()
}

#[test]
fn every_table_name_in_the_migration_is_qualified_with_the_schema() {
    let schema = "kg_one";
    for migration in MIGRATIONS {
        let rendered = without_comments(&migration.render(schema));
        let prefix = format!("{}.", quote_ident(schema));
        let mut seen = 0;
        for table in TABLES {
            for at in word_offsets(&rendered, table) {
                seen += 1;
                assert!(
                    rendered[..at].ends_with(&prefix),
                    "{table} at byte {at} of migration {} is not qualified",
                    migration.version
                );
            }
        }
        assert!(seen > 0, "the check found no table name to check");
    }
}

#[test]
fn the_qualification_check_finds_an_unqualified_name() {
    let rendered = without_comments("CREATE INDEX i ON entities (id);");
    let offsets = word_offsets(&rendered, "entities");
    assert_eq!(offsets.len(), 1);
    assert!(!rendered[..offsets[0]].ends_with("\"kg_one\"."));
}

#[test]
fn a_rendered_migration_keeps_no_placeholder() {
    for migration in MIGRATIONS {
        assert!(migration.sql.contains("{schema}."));
        assert!(!migration.render("kg_one").contains("{schema}"));
    }
}

#[test]
fn the_migration_never_changes_the_search_path_or_keeps_session_state() {
    for migration in MIGRATIONS {
        let text = without_comments(migration.sql).to_ascii_lowercase();
        for refused in [
            "search_path",
            "set session",
            "listen",
            "prepare ",
            "temporary",
            "temp table",
        ] {
            assert!(
                !text.contains(refused),
                "migration {} uses {refused}",
                migration.version
            );
        }
    }
}

#[test]
fn versions_start_at_one_and_strictly_increase() {
    assert!(!MIGRATIONS.is_empty());
    assert_eq!(MIGRATIONS[0].version, 1);
    for pair in MIGRATIONS.windows(2) {
        assert!(
            pair[1].version > pair[0].version,
            "migration versions must strictly increase: {} followed by {}",
            pair[0].version,
            pair[1].version
        );
    }
    assert_eq!(
        MIGRATIONS.iter().map(|m| m.version).collect::<Vec<_>>(),
        vec![1, 2, 4, 5, 6, 7]
    );
    assert_eq!(SCHEMA_VERSION, 7);
    assert_eq!(
        SCHEMA_VERSION,
        MIGRATIONS.last().expect("at least one migration").version
    );
}

#[test]
fn migration_007_creates_attachments_table_index_and_constraints() {
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == 7)
        .expect("migration 7 registered");
    assert_eq!(migration.name, "attachments");
    for expected in [
        "CREATE TABLE IF NOT EXISTS {schema}.attachments",
        "attachments_substrate_check",
        "attachments_role_check",
        "attachments_content_ref_check",
        "attachments_size_bytes_check",
        "attachments_pkey",
        "idx_attachments_content_ref",
    ] {
        assert!(
            migration.sql.contains(expected),
            "migration 7 missing {expected}"
        );
    }
}

#[test]
fn migration_005_names_the_note_external_id_index_constant() {
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == 5)
        .expect("migration 5 registered");
    assert!(migration.sql.contains(NOTE_EXTERNAL_ID_INDEX));
}

#[test]
fn migration_006_names_the_writer_claim_table_constant() {
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == 6)
        .expect("migration 6 registered");
    assert!(migration.sql.contains(WRITER_CLAIM_TABLE));
}

#[test]
fn migration_005_gates_import_versions_on_table_owner_membership() {
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == 5)
        .expect("migration 5 registered");
    assert!(migration.sql.contains("khive.import_versions"));
    assert!(migration.sql.contains("pg_has_role("));
    assert!(migration.sql.contains("relowner"));
    assert!(migration.sql.contains("TG_RELID"));
}

#[test]
fn a_checksum_is_the_same_in_every_schema_and_differs_between_migrations() {
    let first = MIGRATIONS[0];
    let checksum = first.checksum();
    assert_eq!(checksum.len(), 64);
    assert!(checksum.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(first.render("kg_one"), first.render("kg_two"));
    assert_eq!(checksum, first.checksum());
    let other = Migration {
        sql: "CREATE TABLE IF NOT EXISTS {schema}.other (id BIGINT);",
        ..first
    };
    assert_ne!(other.checksum(), checksum);
}

#[test]
fn the_advisory_key_follows_the_schema() {
    assert_eq!(advisory_key("kg_one"), advisory_key("kg_one"));
    assert_ne!(advisory_key("kg_one"), advisory_key("kg_two"));
}

#[test]
fn an_identifier_is_quoted_with_its_quotes_doubled() {
    assert_eq!(quote_ident("kg_one"), "\"kg_one\"");
    assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    assert_eq!(ledger_name("kg_one"), "\"kg_one\".khive_schema_migrations");
    assert!(ledger_ddl("kg_one")
        .starts_with("CREATE TABLE IF NOT EXISTS \"kg_one\".khive_schema_migrations ("));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "render_schema_sql requires a validated Postgres schema name")]
fn render_schema_sql_debug_asserts_validated_schema_name() {
    let _ = render_schema_sql("CREATE TABLE {schema}.t (id BIGINT);", "bad;schema");
}

#[test]
fn the_text_search_migration_guards_pg_trgm_creation_with_a_clear_refusal() {
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.name == "text-search")
        .expect("text-search migration");
    let sql = without_comments(migration.sql);
    assert!(sql.contains("CREATE EXTENSION IF NOT EXISTS pg_trgm"));
    assert!(sql.contains("WHEN insufficient_privilege THEN"));
    assert!(sql.contains("requires the pg_trgm extension"));
}
