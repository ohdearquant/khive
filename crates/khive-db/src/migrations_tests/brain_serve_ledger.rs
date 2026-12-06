use super::*;

#[test]
fn v70_preserves_historical_serve_rows_and_matches_fresh_schema() {
    let mut upgraded = open_memory();
    migrate_through(&mut upgraded, 69);
    for (id, served, resolved, attribution) in [
        ("legacy-null", None, Some("fallback"), None),
        (
            "legacy-marker",
            Some("scoring"),
            Some("ignored"),
            Some("historical_unknown"),
        ),
        ("legacy-profile", Some("scoring"), None, Some("profile")),
    ] {
        upgraded
            .execute(
                "INSERT INTO brain_serve_ledger
                 (id, namespace, consumer_kind, served_by_profile_id, resolved_profile_id,
                  target_id, query_class, query_raw, served_at, serve_attribution)
                 VALUES (?1, 'local', 'recall', ?2, ?3, ?1, 'class', 'query', 1, ?4)",
                rusqlite::params![id, served, resolved, attribution],
            )
            .unwrap();
    }

    let mut fresh = open_memory();
    assert_eq!(
        run_migrations(&mut upgraded).unwrap(),
        latest_schema_version()
    );
    assert_eq!(run_migrations(&mut fresh).unwrap(), latest_schema_version());

    let schema = |conn: &Connection| {
        let mut query = conn
            .prepare("SELECT type, name, sql FROM sqlite_schema WHERE tbl_name = 'brain_serve_ledger' ORDER BY type, name")
            .unwrap();
        query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let installed_schema = schema(&upgraded);
    assert_eq!(installed_schema, schema(&fresh));

    for (row_id, marker, accounting) in [
        ("legacy-null", None, "fallback"),
        ("legacy-marker", Some("historical_unknown"), "scoring"),
        ("legacy-profile", Some("profile"), "scoring"),
    ] {
        let result = upgraded
            .query_row(
                "SELECT rank, served_to_actor, serve_attribution, accounting_profile_id
                 FROM brain_serve_ledger WHERE id = ?1",
                [row_id],
                |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            result,
            (None, None, marker.map(str::to_owned), accounting.into())
        );
    }
    let plan: String = upgraded
        .query_row(
            "EXPLAIN QUERY PLAN SELECT rank FROM brain_serve_ledger
             WHERE namespace = ?1 AND consumer_kind = 'recall' AND served_at >= ?2 AND served_at < ?3",
            rusqlite::params!["local", 0, 10],
            |row| row.get(3),
        )
        .unwrap();
    assert!(
        plan.contains("idx_brain_serve_ledger_recall_window"),
        "{plan}"
    );

    let changes = upgraded.total_changes();
    assert_eq!(
        run_migrations(&mut upgraded).unwrap(),
        latest_schema_version()
    );
    assert_eq!(upgraded.total_changes(), changes);
    assert_eq!(schema(&upgraded), installed_schema);
}
