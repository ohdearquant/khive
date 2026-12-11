use super::super::declaration::{KindPolicy, StampCapability};
use super::*;

#[test]
fn guarded_property_patch_requires_a_declared_reservation_check() {
    assert!(STORE_WRITES.contains(&"try_patch_note_properties"));
    let sites = scan_sources(&[(
        "sample/src/lib.rs".into(),
        "fn write(store: &dyn NoteStore) { reject_reserved_secret_gate_property(Some(&properties)); store.try_patch_note_properties(id, ns, kind, &patch); }".into(),
    )])
    .unwrap();
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].class, DetectedClass::WholeObject);
    assert!(check_inventory(&sites, &[], 0)
        .unwrap_err()
        .contains("unmapped"));
    let row = RouteInventoryEntry {
        id: "synthetic.guarded-patch",
        site: "sample/src/lib.rs::write",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        reservation: Reservation::NamedCheck {
            function: "reject_reserved_secret_gate_property",
            file: "khive-runtime/src/secret_gate.rs",
        },
        kind_policy: KindPolicy::None,
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Missing,
    };
    check_inventory(&sites, &[row], 1).unwrap();
    assert_eq!(
        check_inventory(&sites, &[row], 0).unwrap_err(),
        "Missing acceptance count 1 differs from pinned 0"
    );
    let unchecked = scan_sources(&[(
        "sample/src/lib.rs".into(),
        "fn write(store: &dyn NoteStore) { store.try_patch_note_properties(id, ns, kind, &patch); }".into(),
    )])
    .unwrap();
    assert_eq!(unchecked.len(), 1);
    assert_eq!(unchecked[0].class, DetectedClass::WholeObject);
    assert_eq!(
        check_inventory(&unchecked, &[row], 1).unwrap_err(),
        "sample/src/lib.rs::write: whole-object write lacks its named check/callee"
    );
}

#[test]
fn synthetic_census_controls() {
    let vector_sites = scan_sources(&[(
        "sample/src/lib.rs".into(),
        "fn entity() { let _ = vec![PlanStatement { statement: entity_upsert_statement(&value) }]; } fn note() { let _ = vec![note_upsert_statement(&value); 2]; }".into(),
    )])
    .unwrap();
    assert_eq!(vector_sites.len(), 2);
    assert!(vector_sites.iter().any(|site| {
        site.key == "sample/src/lib.rs::entity"
            && site.evidence.contains("builder.entity_upsert_statement")
    }));
    assert!(vector_sites.iter().any(|site| {
        site.key == "sample/src/lib.rs::note"
            && site.evidence.contains("builder.note_upsert_statement")
    }));
    assert!(check_inventory(&vector_sites, &[], 0)
        .unwrap_err()
        .contains("unmapped"));

    let whole = scan_sources(&[(
        "sample/src/lib.rs".into(),
        "fn write(store: &dyn NoteStore, note: Note) { store.upsert_note(note); }".into(),
    )])
    .unwrap();
    assert!(check_inventory(&whole, &[], 0)
        .unwrap_err()
        .contains("unmapped"));
    assert!(check_inventory(&[], &ROUTE_INVENTORY[..1], 1)
        .unwrap_err()
        .contains("orphan"));

    for path in [
        "$.\"khive:secret_gate\"",
        "$[\"khive:secret_gate\"]",
        "$.khive:secret_gate",
        "$",
    ] {
        let source = format!("fn write(store: &dyn NoteStore) {{ store.try_patch_note_property(id, ns, filter, {path:?}, value, now); }}");
        let sites = scan_sources(&[("sample/src/lib.rs".into(), source)]).unwrap();
        assert_eq!(sites[0].class, DetectedClass::WholeObject, "{path}");
        let row = RouteInventoryEntry {
            id: "synthetic.single-key",
            site: "sample/src/lib.rs::write",
            target: Substrate::Note,
            write_class: WriteClass::SingleKey { key_path: "$.safe" },
            reservation: Reservation::ByConstruction,
            ..ROUTE_INVENTORY[0]
        };
        assert!(
            check_inventory(&sites, &[row], 1)
                .unwrap_err()
                .contains("write class"),
            "{path}"
        );
    }

    let single_key_sql = [
        "UPDATE",
        "notes",
        "SET",
        "properties",
        "=",
        "json_set(properties,",
        "'$.read',",
        "1),",
        "updated_at",
        "=",
        "2",
        "WHERE",
        "json_extract(properties,",
        "'$.status')",
        "=",
        "'pending'",
    ]
    .join(" ");
    assert_eq!(sql_target(&single_key_sql), Some(Substrate::Note));
    assert_eq!(sql_single_key_path(&single_key_sql), Some("$.read".into()));
    for prefix in [
        vec!["INSERT", "INTO", "entities"],
        vec!["INSERT", "OR", "IGNORE", "INTO", "entities"],
        vec!["INSERT", "OR", "REPLACE", "INTO", "entities"],
        vec!["REPLACE", "INTO", "entities"],
    ] {
        assert_eq!(sql_target(&prefix.join(" ")), Some(Substrate::Entity));
    }
    for (replace, target) in [
        (
            "REPLACE INTO notes (id, properties) VALUES (?1, ?2)",
            Substrate::Note,
        ),
        (
            "REPLACE INTO entities (id, properties) VALUES (?1, ?2)",
            Substrate::Entity,
        ),
    ] {
        assert_eq!(sql_target(replace), Some(target));
        let replace_sites = scan_sources(&[(
            "sample/src/lib.rs".into(),
            format!("fn replace() {{ let _ = {replace:?}; }}"),
        )])
        .unwrap();
        assert_eq!(replace_sites[0].target, target);
        assert!(check_inventory(&replace_sites, &[], 0)
            .unwrap_err()
            .contains("unmapped sample/src/lib.rs::replace"));
    }
    assert_eq!(
        sql_target(&["UPDATE", "entities", "SET", "properties", "=", "?1"].join(" ")),
        Some(Substrate::Entity)
    );
    assert_eq!(
        sql_target(&["UPDATE", "notes", "SET", "updated_at", "=", "?1"].join(" ")),
        None
    );
    for sql in [
        [
            "UPDATE",
            "notes",
            "SET",
            "properties",
            "=",
            "json_set(properties,",
            "'$.status',",
            "1,",
            "'$.at',",
            "2)",
            "WHERE",
            "id",
            "=",
            "1",
        ]
        .join(" "),
        [
            "UPDATE",
            "notes",
            "SET",
            "properties",
            "=",
            "json_set(properties,",
            "'$.nested.key',",
            "1)",
            "WHERE",
            "id",
            "=",
            "1",
        ]
        .join(" "),
        [
            "UPDATE",
            "notes",
            "SET",
            "properties",
            "=",
            "json_remove(json_set(properties,",
            "'$.safe',",
            "1),",
            "'$.other')",
            "WHERE",
            "id",
            "=",
            "1",
        ]
        .join(" "),
    ] {
        assert_eq!(sql_single_key_path(&sql), None, "{sql}");
    }

    let excluded = scan_sources(&[("sample/src/lib.rs".into(),
        "#[cfg(test)] mod tests { fn hidden(s: &dyn NoteStore, n: Note) { s.upsert_note(n); } } #[test] fn other(s: &dyn NoteStore, n: Note) { s.upsert_note(n); }".into())]).unwrap();
    assert!(excluded.is_empty());
    assert!(check_inventory(&excluded, &[], 0).is_ok());

    let probe = (
        "sample/src/probe.rs".into(),
        "fn write(s: &dyn NoteStore, n: Note) { s.upsert_note(n); }".into(),
    );
    for declaration in [
        "#[cfg(test)] #[path = \"probe.rs\"] mod tests;",
        "#[cfg(all(test, feature = \"extra\"))] #[path = \"probe.rs\"] mod tests;",
        "#[cfg(test)] mod probe;",
    ] {
        let sources = vec![
            ("sample/src/lib.rs".into(), declaration.into()),
            probe.clone(),
        ];
        let sites = scan_sources(&sources).unwrap();
        assert!(sites.is_empty(), "{declaration}");
        assert!(check_inventory(&sites, &[], 0).is_ok(), "{declaration}");
    }
    for declaration in [
        "#[path = \"probe.rs\"] mod production;",
        "#[cfg(any(test, feature = \"extra\"))] #[path = \"probe.rs\"] mod production;",
        "#[cfg(test)] #[path = \"probe.rs\"] mod tests; #[path = \"probe.rs\"] mod production;",
    ] {
        let sources = vec![
            ("sample/src/lib.rs".into(), declaration.into()),
            probe.clone(),
        ];
        let sites = scan_sources(&sources).unwrap();
        assert_eq!(sites.len(), 1, "{declaration}");
        assert!(
            check_inventory(&sites, &[], 0)
                .unwrap_err()
                .contains("unmapped"),
            "{declaration}"
        );
    }

    let transitive = scan_sources(&[
        (
            "sample/src/lib.rs".into(),
            "#[cfg(test)] #[path = \"probe.rs\"] mod tests;".into(),
        ),
        ("sample/src/probe.rs".into(), "mod nested;".into()),
        (
            "sample/src/probe/nested.rs".into(),
            "fn write(s: &dyn NoteStore, n: Note) { s.upsert_note(n); }".into(),
        ),
    ])
    .unwrap();
    assert!(transitive.is_empty());

    let included_test_module = scan_sources(&[
        (
            "sample/src/lib.rs".into(),
            "include!(\"included.rs\");".into(),
        ),
        (
            "sample/src/included.rs".into(),
            "#[cfg(all(test, feature = \"extra\"))] mod tests { fn hidden(s: &dyn NoteStore, n: Note) { s.upsert_note(n); } }".into(),
        ),
    ])
    .unwrap();
    assert!(included_test_module.is_empty());

    let mut trait_sources = live_workspace_sources()
        .into_iter()
        .filter(|(path, _)| {
            path == "khive-storage/src/entity.rs" || path == "khive-storage/src/note.rs"
        })
        .collect::<Vec<_>>();
    assert!(check_store_trait_methods(&trait_sources).is_ok());
    let note_trait = trait_sources
        .iter_mut()
        .find(|(path, _)| path == "khive-storage/src/note.rs")
        .expect("note trait source");
    // The method goes in after the opening brace of the declaration, whatever
    // bounds the declaration carries.
    let declaration = "pub trait NoteStore";
    assert_eq!(note_trait.1.matches(declaration).count(), 1);
    let start = note_trait
        .1
        .find(declaration)
        .expect("NoteStore declaration");
    let brace = start + note_trait.1[start..].find('{').expect("NoteStore body");
    note_trait
        .1
        .insert_str(brace + 1, " fn write_note_properties(&self) {}");
    assert!(check_store_trait_methods(&trait_sources)
        .unwrap_err()
        .contains("unclassified store method write_note_properties"));
}

#[test]
fn storage_write_reach_holds_postgres_writes_behind_the_store_traits() {
    let reach = |source: &str| {
        check_storage_write_reach(&[("khive-db-postgres/src/note.rs".into(), source.into())])
    };
    let behind = "async fn write_in_tx(s: &str) { let sql = format!(\"UPDATE {notes} SET properties = $1 WHERE id = $2\", notes = PostgresStores::table_for(s, \"notes\")); } impl NoteStore for PostgresStores { async fn upsert_note(&self) { write_in_tx(\"s\").await; } }";
    assert_eq!(
        reach(behind).unwrap(),
        BTreeSet::from(["khive-db-postgres/src/note.rs::write_in_tx".to_owned()])
    );
    // A table bound by `let` and spelled through any placeholder name is read.
    let bound = "async fn import(s: &str) { let notes_tbl = table(s, \"notes\"); let sql = format!(\"INSERT INTO {notes_tbl} (id, properties) VALUES ($1, $2)\"); } impl NoteStore for PostgresStores { async fn upsert_note(&self) { import(\"s\").await; } }";
    assert!(reach(bound)
        .unwrap()
        .contains("khive-db-postgres/src/note.rs::import"));
    // A write a pack could name is refused, whatever the width of its `pub`.
    for visibility in ["pub", "pub(crate)", "pub(super)"] {
        let public = behind.replacen(
            "async fn write_in_tx",
            &format!("{visibility} async fn write_in_tx"),
            1,
        );
        assert!(
            reach(&public).unwrap_err().contains(
                "note.rs::write_in_tx: reaches an entity or note write and is neither private"
            ),
            "{visibility}"
        );
    }
    // A second way in beside the trait is refused.
    let side_door = behind.to_owned()
        + " impl PostgresStores { pub async fn raw(&self) { write_in_tx(\"s\").await; } }";
    assert!(reach(&side_door)
        .unwrap_err()
        .contains("note.rs::PostgresStores::raw: reaches"));
    let other_trait = behind.replace("impl NoteStore for", "impl GraphStore for");
    assert!(reach(&other_trait)
        .unwrap_err()
        .contains("PostgresStores::upsert_note: reaches"));
    // A write nothing calls is not shown to sit behind the traits.
    let orphan = "async fn write_in_tx(s: &str) { let sql = format!(\"UPDATE {notes} SET properties = $1\", notes = PostgresStores::table_for(s, \"notes\")); }";
    assert!(reach(orphan)
        .unwrap_err()
        .contains("with no EntityStore or NoteStore caller"));
    // Nothing read is refused, never passed.
    assert!(check_storage_write_reach(&[]).is_err());
    // A declared restore import is held by its own check, not by the traits,
    // and is not counted among the store writers.
    let restore = "async fn import_ndjson_claimed(s: &str) { let notes_tbl = table(s, \"notes\"); let sql = format!(\"INSERT INTO {notes_tbl} (id, properties) VALUES ($1, $2)\"); }";
    assert!(check_storage_write_reach(&[(
        "khive-db-postgres/src/transfer.rs".into(),
        restore.into()
    )])
    .unwrap()
    .is_empty());
    // The same function under any other name is an ordinary writer.
    assert!(check_storage_write_reach(&[(
        "khive-db-postgres/src/transfer.rs".into(),
        restore.replace("import_ndjson_claimed", "import_rows")
    )])
    .unwrap_err()
    .contains("transfer.rs::import_rows: reaches"));
}

#[test]
fn restore_import_reach_refuses_a_call_from_outside_the_storage_crates() {
    let declared = || {
        vec![
            (
                "khive-db/src/transfer.rs".to_owned(),
                "pub async fn import_ndjson(b: &B, s: &str) {} impl B { pub async fn import_ndjson(&self, s: &str) { import_ndjson(self, s).await } }".to_owned(),
            ),
            (
                "khive-db-postgres/src/transfer.rs".to_owned(),
                "pub async fn import_ndjson(b: &mut P, s: &str) { import_ndjson_claimed(b, s).await } async fn import_ndjson_claimed(b: &mut P, s: &str) {}".to_owned(),
            ),
            (
                "khive-storage/src/transfer.rs".to_owned(),
                "pub trait TransferStore { async fn import_ndjson(&self, ndjson: &str); async fn parity_report(&self) { self.export_ndjson().await; } }".to_owned(),
            ),
        ]
    };
    let with = |path: &str, source: &str| {
        let mut sources = declared();
        sources.push((path.to_owned(), source.to_owned()));
        sources
    };
    let clean = "pub fn handle(s: &S) { s.export_ndjson(); }";
    // The storage crates and a trait signature are not reaches.
    assert_eq!(
        check_restore_import_reach(&with("khive-pack-kg/src/handlers.rs", clean), &[]),
        Ok(())
    );
    // A verb handler calling either import, or the trait method, is refused.
    for (path, source, key) in [
        (
            "khive-pack-kg/src/handlers.rs",
            "pub async fn handle(b: &B, body: &str) { khive_db::import_ndjson(b, body).await; }",
            "khive-pack-kg/src/handlers.rs::handle",
        ),
        (
            "khive-mcp/src/serve/request.rs",
            "impl Server { async fn restore(&self, body: &str) { self.store.import_ndjson(body).await; } }",
            "khive-mcp/src/serve/request.rs::Server::restore",
        ),
        (
            "khive-pack-memory/src/lib.rs",
            "use khive_db_postgres::import_ndjson;",
            "khive-pack-memory/src/lib.rs::use",
        ),
        (
            "khive-runtime/src/verbs.rs",
            "pub trait Restore { fn run(&self) { self.store().import_ndjson(\"\"); } }",
            "khive-runtime/src/verbs.rs::Restore::run",
        ),
        (
            "khive-pack-kg/src/handlers.rs",
            "mod inner { pub fn handle(s: &S) { s.import_ndjson(\"\"); } }",
            "khive-pack-kg/src/handlers.rs::handle",
        ),
    ] {
        let failure = check_restore_import_reach(&with(path, source), &[]).unwrap_err();
        assert!(
            failure.contains(&format!(
                "{key}: reaches a restore import outside the storage crates"
            )),
            "{failure}"
        );
        // An operator command added to the closed list by name is admitted.
        assert_eq!(check_restore_import_reach(&with(path, source), &[key]), Ok(()));
    }
    // A call inside a test module is not production reach.
    assert_eq!(
        check_restore_import_reach(
            &with(
                "khive-pack-kg/src/handlers.rs",
                "#[cfg(test)] mod tests { fn t(s: &S) { s.import_ndjson(\"\"); } }"
            ),
            &[]
        ),
        Ok(())
    );
    // A listed caller that no longer names an import is refused, so the list
    // stays closed over what exists.
    assert!(check_restore_import_reach(
        &with("khive-cli/src/restore.rs", clean),
        &["khive-cli/src/restore.rs::handle"]
    )
    .unwrap_err()
    .contains("listed as a restore import caller but names no restore import"));
    // A declared import that is gone is refused.
    let mut missing = with("khive-pack-kg/src/handlers.rs", clean);
    missing.retain(|(path, _)| path != "khive-db-postgres/src/transfer.rs");
    assert!(check_restore_import_reach(&missing, &[])
        .unwrap_err()
        .contains(
            "khive-db-postgres/src/transfer.rs::import_ndjson_claimed: declared restore import not found"
        ));
    // Nothing read outside the storage crates is refused, never passed.
    let mut storage_only = declared();
    storage_only.retain(|(path, _)| !path.starts_with("khive-storage/"));
    assert_eq!(
        check_restore_import_reach(&storage_only, &[]),
        Err("no source outside the storage crates was read".to_owned())
    );
}
