use super::*;

// Stored evidence simulates a forward decision followed by a backward wall clock.
const FORWARD_DECISION: i64 = 4_102_444_800_000_000;

async fn foreign_grant(f: &Fixture, name: &str) -> (Uuid, NamespaceToken, String) {
    let target = f.register("owner", name).await;
    let viewer =
        f.rt.authorize_with_visibility(
            Namespace::parse("viewer").unwrap(),
            vec![Namespace::parse("owner").unwrap()],
        )
        .unwrap();
    let request = f
        .call_for(
            &viewer,
            "tool.request",
            json!({"tool":name,"actor":"agent:earlier"}),
        )
        .await;
    let id = request["request_id"].as_str().unwrap().to_owned();
    let granted = f.call_for(&viewer, "tool.grant", json!({"id":id})).await;
    assert_eq!(granted["grant"]["registry_id"], target.to_string());
    f.write(
        "UPDATE tool_grants SET decided_at = ?1 WHERE id = ?2",
        vec![
            SqlValue::Integer(FORWARD_DECISION),
            SqlValue::Text(id.clone()),
        ],
    )
    .await;
    assert_eq!(
        f.call_for(
            &viewer,
            "tool.check",
            json!({"tool":name,"actor":"agent:earlier"})
        )
        .await["grant_id"],
        id
    );
    f.grant("owner", VERB, RESTORER).await;
    f.unregister("owner", target).await;
    assert!(f.entity("owner", target).await.updated_at < FORWARD_DECISION);
    (target, viewer, id)
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn backward_clock_restore_ends_old_foreign_pin_and_preserves_new_decision() {
    let f = Fixture::new(None);
    let name = "backward-clock";
    let (target, viewer, earlier) = foreign_grant(&f, name).await;
    let before = serde_json::to_value(f.row("tool_grants", &earlier).await).unwrap();
    let result = f
        .restore("owner", json!({"tool":target,"namespace":"owner"}))
        .await
        .unwrap();
    assert_eq!(result["restored"], true);
    let restored = f.entity("owner", target).await;
    assert_eq!(restored.updated_at, FORWARD_DECISION + 1);
    assert_eq!(
        restored.properties.as_ref().unwrap()["restored_at"],
        FORWARD_DECISION + 1
    );
    assert_eq!(
        serde_json::to_value(f.row("tool_grants", &earlier).await).unwrap(),
        before,
        "foreign grant is evidence, never a restore write target"
    );
    let checked = f
        .call_for(
            &viewer,
            "tool.check",
            json!({"tool":name,"actor":"agent:earlier"}),
        )
        .await;
    assert_ne!(checked["source"], "grant", "{checked}");
    assert!(
        !f.grant_active("viewer", &earlier, "agent:earlier", name, target)
            .await
    );
    let events =
        f.rt.events(&f.token("owner"))
            .unwrap()
            .query_events(
                khive_storage::EventFilter {
                    target_id: Some(target),
                    kinds: vec![EventKind::ToolRegistrationRestored],
                    ..Default::default()
                },
                khive_storage::PageRequest {
                    limit: 10,
                    offset: 0,
                },
            )
            .await
            .unwrap()
            .items;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["restored_at"], FORWARD_DECISION + 1);

    let requested = f
        .call_for(
            &viewer,
            "tool.request",
            json!({"tool":name,"actor":"agent:later"}),
        )
        .await;
    let later = requested["request_id"].as_str().unwrap();
    f.call_for(&viewer, "tool.grant", json!({"id":later})).await;
    assert_eq!(
        f.row("tool_grants", later).await.i64("decided_at").unwrap(),
        FORWARD_DECISION + 2
    );
    let checked = f
        .call_for(
            &viewer,
            "tool.check",
            json!({"tool":name,"actor":"agent:later"}),
        )
        .await;
    assert_eq!(checked["grant_id"], later, "{checked}");
    assert!(
        f.grant_active("viewer", later, "agent:later", name, target)
            .await
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_checks_grant_cutoff_on_its_writer_and_rolls_back_every_effect() {
    let f = Fixture::new(None);
    let (target, _, earlier) = foreign_grant(&f, "cutoff-race").await;
    f.write(
        format!(
            concat!(
                "CREATE TRIGGER move_restore_cutoff AFTER UPDATE OF deleted_at ON entities ",
                "WHEN NEW.id = '{}' AND OLD.deleted_at IS NOT NULL AND NEW.deleted_at IS NULL ",
                "BEGIN UPDATE tool_grants SET decided_at = NEW.updated_at + 1 WHERE id = '{}'; END"
            ),
            target, earlier
        ),
        vec![],
    )
    .await;
    let before = f.state().await;
    let error = f
        .restore("owner", json!({"tool":target,"namespace":"owner"}))
        .await
        .unwrap_err();
    let RuntimeError::Khive(error) = error else {
        panic!("expected retry conflict: {error}");
    };
    assert_eq!(error.kind(), khive_types::ErrorKind::Conflict);
    let message = error.to_string();
    assert!(message.contains("cutoff changed"), "{message}");
    assert!(!message.contains(&earlier), "{message}");
    assert_eq!(
        f.state().await,
        before,
        "restore row, trigger grant update and required event must all roll back"
    );
    f.write("DROP TRIGGER move_restore_cutoff", vec![]).await;
    assert_eq!(
        f.restore("owner", json!({"tool":target,"namespace":"owner"}))
            .await
            .unwrap()["restored"],
        true
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn exhausted_pinned_grant_cutoff_refuses_without_a_restore_write() {
    let f = Fixture::new(None);
    let (target, _, earlier) = foreign_grant(&f, "cutoff-overflow").await;
    f.write(
        "UPDATE tool_grants SET decided_at = ?1 WHERE id = ?2",
        vec![SqlValue::Integer(i64::MAX), SqlValue::Text(earlier.clone())],
    )
    .await;
    let before = f.state().await;
    let reason = invalid_input(
        f.restore("owner", json!({"tool":target,"namespace":"owner"}))
            .await
            .unwrap_err(),
    );
    assert!(
        reason.contains("grant decision timestamp is exhausted"),
        "{reason}"
    );
    assert_eq!(f.state().await, before);
    f.write(
        "UPDATE tool_grants SET decided_at = ?1 WHERE id = ?2",
        vec![SqlValue::Integer(FORWARD_DECISION), SqlValue::Text(earlier)],
    )
    .await;
    assert_eq!(
        f.restore("owner", json!({"tool":target,"namespace":"owner"}))
            .await
            .unwrap()["restored"],
        true
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn exhausted_restore_stamp_refuses_a_new_grant_without_changing_its_request() {
    let f = Fixture::new(None);
    let name = "decision-overflow";
    let (target, viewer, _) = foreign_grant(&f, name).await;
    f.restore("owner", json!({"tool":target,"namespace":"owner"}))
        .await
        .unwrap();
    f.write(
        "UPDATE entities SET properties = json_set(properties, '$.restored_at', ?1), version = version + 1 WHERE id = ?2",
        vec![
            SqlValue::Integer(i64::MAX),
            SqlValue::Text(target.to_string()),
        ],
    )
    .await;
    let requested = f
        .call_for(
            &viewer,
            "tool.request",
            json!({"tool":name,"actor":"agent:later"}),
        )
        .await;
    let later = requested["request_id"].as_str().unwrap();
    let before = f.state().await;
    let error = ToolPack::new(f.rt.clone())
        .dispatch("tool.grant", json!({"id":later}), &f.registry, &viewer)
        .await
        .unwrap_err();
    assert!(invalid_input(error).contains("registry restore timestamp is exhausted"));
    assert_eq!(f.state().await, before);
    f.write(
        "UPDATE entities SET properties = json_set(properties, '$.restored_at', ?1), version = version + 1 WHERE id = ?2",
        vec![
            SqlValue::Integer(FORWARD_DECISION + 1),
            SqlValue::Text(target.to_string()),
        ],
    )
    .await;
    assert_eq!(
        f.call_for(&viewer, "tool.grant", json!({"id":later})).await["grant"]["status"],
        "granted"
    );
}

fn cutoff_uses_registry_decision_index(rows: &[SqlRow]) -> bool {
    rows.iter().any(|row| {
        let detail = row.text("detail").expect("query-plan detail");
        detail.contains("SEARCH grants USING COVERING INDEX idx_tool_grants_registry_decided")
            && detail.contains("(registry_id=?)")
    })
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_cutoff_uses_the_pinned_decision_index_on_reader_and_writer() {
    const CUTOFF: &str = include_str!("../../sql/restore-grant-cutoff.sql");
    let f = Fixture::new(None);
    let (target, _, _) = foreign_grant(&f, "indexed-cutoff").await;
    f.write(
        concat!(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<512) ",
            "INSERT INTO tool_grants(id,namespace,actor,tool,status,requested_at,decided_at,registry_id,definition_digest) ",
            "SELECT 'noise-'||x,'noise','noise','unrelated','denied',1,?1,'other-registry-'||x,'digest' FROM n"
        ),
        vec![SqlValue::Integer(i64::MAX)],
    ).await;
    f.write(
        concat!(
            "INSERT INTO tool_grants(id,namespace,actor,tool,status,requested_at,decided_at,registry_id,definition_digest) ",
            "VALUES ('older-other-namespace','viewer-2','earlier','indexed-cutoff','denied',1,?1,?2,'digest')"
        ),
        vec![SqlValue::Integer(FORWARD_DECISION - 1),SqlValue::Text(target.to_string())],
    ).await;
    let columns = f
        .rows(
            "PRAGMA index_info('idx_tool_grants_registry_decided')",
            vec![],
        )
        .await;
    assert_eq!(
        columns
            .iter()
            .map(|row| row.text("name").unwrap())
            .collect::<Vec<_>>(),
        ["registry_id", "decided_at"]
    );
    let ddl = f.rows("SELECT sql FROM sqlite_master WHERE type='index' AND name='idx_tool_grants_registry_decided'", vec![]).await;
    assert_eq!(ddl.len(), 1);
    assert!(ddl[0]
        .text("sql")
        .unwrap()
        .contains("WHERE registry_id IS NOT NULL"));

    let params = vec![SqlValue::Text(target.to_string())];
    let explain = format!("EXPLAIN QUERY PLAN {CUTOFF}");
    let plan = f.rows(&explain, params.clone()).await;
    assert!(cutoff_uses_registry_decision_index(&plan), "{plan:?}");
    assert!(
        !plan
            .iter()
            .any(|row| row.text("detail").unwrap().contains("SCAN grants")),
        "{plan:?}"
    );
    let selected = f.rows(CUTOFF, params.clone()).await;
    assert_eq!(selected.len(), 1);
    assert_eq!(
        selected[0].i64("latest_decided_at").unwrap(),
        FORWARD_DECISION
    );

    let writer_params = params.clone();
    let writer_explain = explain.clone();
    let observed =
        f.rt.sql()
            .atomic_unit(Box::new(move |writer| {
                Box::pin(async move {
                    let plan = writer
                        .query_all(SqlStatement::new(writer_explain, writer_params.clone()))
                        .await?;
                    let row = writer
                        .query_row(SqlStatement::new(CUTOFF, writer_params))
                        .await?;
                    Ok(Box::new((plan, row)) as Box<dyn std::any::Any + Send>)
                })
            }))
            .await
            .unwrap();
    let (writer_plan, row) = *observed
        .downcast::<(Vec<SqlRow>, Option<SqlRow>)>()
        .unwrap();
    assert!(
        cutoff_uses_registry_decision_index(&writer_plan),
        "{writer_plan:?}"
    );
    assert_eq!(
        row.unwrap().i64("latest_decided_at").unwrap(),
        FORWARD_DECISION
    );

    let before = f.state().await;
    f.write("DROP INDEX idx_tool_grants_registry_decided", vec![])
        .await;
    let no_index_plan = f.rows(&explain, params.clone()).await;
    assert!(
        !cutoff_uses_registry_decision_index(&no_index_plan),
        "index-removal control: {no_index_plan:?}"
    );
    assert_eq!(
        f.rows(CUTOFF, params.clone()).await[0]
            .i64("latest_decided_at")
            .unwrap(),
        FORWARD_DECISION
    );
    for _ in 0..2 {
        f.registry
            .apply_schema_plans_with_map(&Default::default(), f.rt.backend())
            .unwrap();
        assert_eq!(
            f.state().await,
            before,
            "installing or reapplying the index must preserve stored rows"
        );
        let plan = f.rows(&explain, params.clone()).await;
        assert!(cutoff_uses_registry_decision_index(&plan), "{plan:?}");
    }
}
