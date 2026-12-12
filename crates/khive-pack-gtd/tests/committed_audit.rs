use khive_pack_gtd::GtdPack;
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig, RuntimeError, VerifiedActor};
use khive_runtime::{VerbRegistry, VerbRegistryBuilder};
use khive_storage::{Event, EventFilter, Note, PageRequest, SqlStatement};
use khive_types::{EventKind, EventOutcome};
use serde_json::{json, Value};
use uuid::Uuid;

fn runtime(actor: Option<&str>) -> KhiveRuntime {
    KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        actor_id: actor.map(str::to_owned),
        packs: vec!["kg".into(), "gtd".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap()
}

fn registry(runtime: &KhiveRuntime, namespace: &str, audit: bool) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(GtdPack::new(runtime.clone()));
    builder.with_default_namespace(namespace);
    builder.with_actor_id(runtime.config().actor_id.clone());
    if audit {
        builder
            .with_runtime_event_store(runtime)
            .expect("enable audit events for the fixture");
    }
    builder.build().unwrap()
}

async fn events(runtime: &KhiveRuntime, namespace: &str) -> Vec<Event> {
    runtime
        .backend()
        .events_for_namespace(namespace)
        .unwrap()
        .query_events(
            EventFilter::default(),
            PageRequest {
                limit: 50,
                offset: 0,
            },
        )
        .await
        .unwrap()
        .items
}

async fn assign(registry: &VerbRegistry, params: Value) -> Uuid {
    registry.dispatch("gtd.assign", params).await.unwrap()["full_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn canonical_gtd_events_keep_actor_namespace_write_facts_and_diagnostics() {
    let runtime = runtime(Some("configured-author"));
    let local = registry(&runtime, "local", true);
    let foreign = registry(&runtime, "tenant-other", true);
    let writer = VerifiedActor::new("verified-author").unwrap();
    let params = json!({"title":"tracked task", "status":"inbox", "idempotency_key":"audit-task"});
    let task = assign(&local, params.clone()).await;
    assert_eq!(assign(&local, params).await, task);
    local
        .dispatch_as(
            "gtd.transition",
            json!({"id":task,"status":"next"}),
            writer.clone(),
        )
        .await
        .unwrap();
    local
        .dispatch_as(
            "gtd.transition",
            json!({"id":task,"status":"next"}),
            writer.clone(),
        )
        .await
        .unwrap();
    local
        .dispatch_as(
            "gtd.complete",
            json!({"id":task,"status":"done"}),
            writer.clone(),
        )
        .await
        .unwrap();
    assert!(matches!(
        local
            .dispatch("gtd.assign", json!({}))
            .await
            .unwrap_err()
            .refusal_source(),
        RuntimeError::InvalidInput(_)
    ));

    let other_task = assign(
        &foreign,
        json!({"title":"a separate namespace", "status":"waiting", "namespace":"tenant-other"}),
    )
    .await;
    let foreign_rows = events(&runtime, "tenant-other").await;
    assert_eq!(
        foreign_rows
            .iter()
            .filter_map(|e| e.target_id)
            .collect::<Vec<_>>(),
        vec![other_task]
    );
    let local_rows = events(&runtime, "local").await;
    assert!(local_rows
        .iter()
        .all(|row| row.target_id != Some(other_task)));
    let find = |kind: &str| -> &Event {
        let found: Vec<_> = local_rows
            .iter()
            .filter(|row| row.payload["gtd_write"]["kind"] == kind)
            .collect();
        assert_eq!(found.len(), 1, "{kind} evidence");
        found[0]
    };
    let assignment = find("assignment");
    let replay = find("assignment_replay");
    let transition = find("transition");
    let completion = find("completion");
    for row in [assignment, replay, transition, completion] {
        assert_eq!(row.target_id, Some(task));
        assert_eq!(row.payload["gtd_write"]["task_id"], json!(task));
    }
    assert_eq!(
        assignment.payload["gtd_write"]["actor"],
        "actor:configured-author"
    );
    assert_eq!(assignment.payload["gtd_write"]["to_status"], "inbox");
    assert!(assignment.payload["gtd_write"].get("from_status").is_none());
    assert!(replay.payload["gtd_write"].get("to_status").is_none());
    assert_eq!(
        transition.payload["gtd_write"]["actor"],
        "actor:verified-author"
    );
    assert_eq!(transition.payload["gtd_write"]["from_status"], "inbox");
    assert_eq!(transition.payload["gtd_write"]["to_status"], "next");
    assert_eq!(completion.payload["gtd_write"]["from_status"], "next");
    assert_eq!(completion.payload["gtd_write"]["to_status"], "done");

    let diagnostics: Vec<_> = local_rows
        .iter()
        .filter_map(|e| e.payload.get("gtd_write_diagnostic"))
        .collect();
    for event in [assignment, transition, completion] {
        assert!(diagnostics.contains(&&json!({"kind":"linked","event_ids":[event.id]})));
    }
    for reason in [
        "assignment_replay",
        "same_status_noop",
        "refused_after_handler",
    ] {
        assert!(diagnostics.contains(&&json!({"kind":"no_lifecycle_change","reason":reason})));
    }

    let anonymous = self::runtime(None);
    let local = registry(&anonymous, "local", false);
    let task = assign(&local, json!({"title":"anonymous task"})).await;
    let rows = events(&anonymous, "local").await;
    let created: Vec<_> = rows
        .iter()
        .filter(|row| row.kind == EventKind::NoteCreated && row.target_id == Some(task))
        .collect();
    assert_eq!(
        created.len(),
        1,
        "unkeyed assignment must emit one NoteCreated"
    );
    let evidence = created[0];
    assert_eq!(evidence.actor, "anonymous:local");
    assert_eq!(evidence.verb, "create");
    assert_eq!(evidence.payload["id"], json!(task));
    assert_eq!(evidence.payload["kind"], "task");
    assert_eq!(evidence.payload["namespace"], "local");
    assert!(evidence.payload["gtd_write"].get("actor").is_none());
}

#[tokio::test]
async fn unkeyed_assignment_rolls_back_task_and_event_when_annotation_write_fails() {
    let runtime = runtime(Some("writer"));
    let registry = registry(&runtime, "local", false);
    let context = registry
        .dispatch(
            "create",
            json!({"kind":"concept", "name":"assignment context"}),
        )
        .await
        .unwrap();
    let params = json!({"title":"annotated task", "context_entity_id":context["id"]});
    let sql = runtime.sql();
    sql.writer()
        .await
        .unwrap()
        .execute_script(
            "CREATE TRIGGER refuse_assignment_annotation BEFORE INSERT ON graph_edges \
             WHEN NEW.relation = 'annotates' \
             BEGIN SELECT RAISE(ABORT, 'assignment annotation refused'); END;"
                .into(),
        )
        .await
        .unwrap();

    registry
        .dispatch("gtd.assign", params.clone())
        .await
        .unwrap_err();
    let row = sql
        .reader()
        .await
        .unwrap()
        .query_row(SqlStatement {
            sql: "SELECT count(*) AS task_count FROM notes WHERE kind = 'task'".into(),
            params: vec![],
            label: Some("test_assignment_annotation_task_count".into()),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.i64_or_none("task_count"), Some(0));
    assert!(events(&runtime, "local")
        .await
        .iter()
        .all(|row| row.kind != EventKind::NoteCreated));

    sql.writer()
        .await
        .unwrap()
        .execute_script("DROP TRIGGER refuse_assignment_annotation;".into())
        .await
        .unwrap();
    let task = assign(&registry, params).await;
    let rows = events(&runtime, "local").await;
    let created: Vec<_> = rows
        .iter()
        .filter(|row| row.kind == EventKind::NoteCreated)
        .collect();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].target_id, Some(task));
    assert_eq!(created[0].payload["gtd_write"]["kind"], "assignment");
}

#[tokio::test]
async fn repair_evidence_distinguishes_dry_run_and_keeps_observed_status_only_on_repair() {
    let runtime = runtime(Some("repair-author"));
    let registry = registry(&runtime, "local", true);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let mut note = Note::new("local", "task", "a historical repair target");
    note.properties = Some(json!({"status":"archived"}));
    let id = note.id;
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(note)
        .await
        .unwrap();
    let mut params = json!({"items":[{
        "id":id, "changes":{"status":{"observed":"\"archived\"", "value":"done"}},
    }]});
    let preview = registry
        .dispatch("gtd.repair", params.clone())
        .await
        .unwrap();
    assert_eq!(preview["accepted"], 1);
    assert_eq!(preview["applied"], 0);
    let prior = events(&runtime, "local").await;
    assert!(prior.iter().all(|e| e.payload.get("gtd_write").is_none()));
    assert!(prior.iter().any(|e| e.payload["gtd_write_diagnostic"]
        == json!({
            "kind":"no_lifecycle_change","reason":"repair_dry_run",
        })));

    params["apply"] = json!(true);
    let result = registry.dispatch("gtd.repair", params).await.unwrap();
    assert_eq!(result["applied"], 1);
    let after = events(&runtime, "local").await;
    let evidence = after
        .iter()
        .find(|e| e.payload["gtd_write"]["kind"] == "repair")
        .unwrap();
    assert_eq!(evidence.target_id, Some(id));
    assert_eq!(evidence.payload["gtd_write"]["from_status"], "archived");
    assert_eq!(evidence.payload["gtd_write"]["to_status"], "done");
    let counts = runtime
        .read_event_counts(
            &token,
            json!({
                "since":"2020-01-01T00:00:00Z","group_by":["from_status","to_status","actor"],
            }),
        )
        .await
        .unwrap();
    assert_eq!(counts["counts_by_transition_and_actor"], json!([]));
    assert_eq!(counts["missing_transition_evidence"]["count"], 0);
}

#[tokio::test]
async fn gtd_core_event_failure_rolls_back_mutation_and_late_audit_failure_keeps_it() {
    let runtime = runtime(Some("writer"));
    let registry = registry(&runtime, "local", true);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let task = assign(&registry, json!({"title":"guarded task", "status":"inbox"})).await;
    let set_trigger = |body: &str| {
        let sql = runtime.sql();
        let body = body.to_owned();
        async move {
            sql.writer()
                .await
                .unwrap()
                .execute_script(body)
                .await
                .unwrap();
        }
    };
    set_trigger(
        "CREATE TRIGGER refuse_gtd_event BEFORE INSERT ON events WHEN NEW.kind = 'task_transitioned' \
         BEGIN SELECT RAISE(ABORT, 'core event refused'); END;",
    ).await;
    let params = json!({"id":task, "status":"next"});
    registry
        .dispatch("gtd.transition", params.clone())
        .await
        .unwrap_err();
    let store = runtime.notes(&token).unwrap();
    assert_eq!(
        store
            .get_note(task)
            .await
            .unwrap()
            .unwrap()
            .properties
            .unwrap()["status"],
        "inbox"
    );
    assert!(events(&runtime, "local")
        .await
        .iter()
        .all(|row| row.kind != EventKind::TaskTransitioned));

    set_trigger(
        "DROP TRIGGER refuse_gtd_event; \
         CREATE TRIGGER refuse_gtd_diagnostic BEFORE INSERT ON events \
         WHEN NEW.kind = 'audit' AND NEW.verb = 'gtd.transition' AND NEW.outcome = 'success' \
         BEGIN SELECT RAISE(ABORT, 'later audit refused'); END;",
    )
    .await;
    let error = registry
        .dispatch("gtd.transition", params)
        .await
        .unwrap_err();
    assert!(matches!(error, RuntimeError::AuditObligation { .. }));
    assert_eq!(
        store
            .get_note(task)
            .await
            .unwrap()
            .unwrap()
            .properties
            .unwrap()["status"],
        "next"
    );
    let rows = events(&runtime, "local").await;
    let core: Vec<_> = rows
        .iter()
        .filter(|row| row.kind == EventKind::TaskTransitioned)
        .collect();
    assert_eq!(core.len(), 1);
    assert_eq!(core[0].outcome, EventOutcome::Success);
    assert_eq!(core[0].payload["gtd_write"]["from_status"], "inbox");
    assert_eq!(core[0].payload["gtd_write"]["to_status"], "next");
}

#[tokio::test]
async fn partial_repair_audit_withholds_foreign_commit_without_disclosing_its_identity() {
    let runtime = runtime(Some("repair-author"));
    let registry = registry(&runtime, "local", true);
    let mut ids = Vec::new();
    for namespace in ["hidden-repair-scope", "local"] {
        let token = runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let mut note = Note::new(namespace, "task", "historical target");
        note.properties = Some(json!({"status":"archived"}));
        ids.push(note.id);
        runtime
            .notes(&token)
            .unwrap()
            .upsert_note(note)
            .await
            .unwrap();
    }
    let [foreign_id, local_id]: [Uuid; 2] = ids.try_into().unwrap();
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_script(format!(
            "CREATE TRIGGER fail_second_repair BEFORE UPDATE ON notes WHEN NEW.id = '{local_id}' \
         BEGIN SELECT RAISE(ABORT, 'second repair refused'); END;",
        ))
        .await
        .unwrap();

    let items = [foreign_id, local_id].map(|id| {
        json!({
            "id":id, "changes":{"status":{"observed":"\"archived\"", "value":"done"}},
        })
    });
    let request = json!({"apply":true, "items":items});
    registry.dispatch("gtd.repair", request).await.unwrap_err();
    let foreign = events(&runtime, "hidden-repair-scope").await;
    let committed = foreign
        .iter()
        .find(|row| row.target_id == Some(foreign_id))
        .unwrap();
    assert_eq!(committed.payload["gtd_write"]["to_status"], "done");

    let local = events(&runtime, "local").await;
    assert!(local
        .iter()
        .all(|row| row.target_id != Some(local_id) && row.target_id != Some(foreign_id)));
    let diagnostic = local
        .iter()
        .find_map(|row| row.payload.get("gtd_write_diagnostic"))
        .unwrap();
    assert_eq!(diagnostic["kind"], "withheld");
    assert_eq!(diagnostic["withheld_event_count"], 1);
    assert!(diagnostic.get("event_ids").is_none());
    assert!(!diagnostic.to_string().contains("hidden-repair-scope"));
    assert!(!diagnostic.to_string().contains(&committed.id.to_string()));
    assert!(!diagnostic.to_string().contains(&foreign_id.to_string()));
}

#[tokio::test]
async fn revisit_records_date_edit_evidence_and_keeps_assertions_and_foreign_ids_separate() {
    let runtime = runtime(Some("revisit-actor"));
    let local = registry(&runtime, "local", true);
    let task = assign(&local, json!({"title":"parked task", "status":"waiting"})).await;
    let private_scope = registry(&runtime, "revisit-private", true);
    let other = assign(
        &private_scope,
        json!({
            "title":"foreign parked task", "status":"waiting", "namespace":"revisit-private",
        }),
    )
    .await;
    let update = |id: Uuid, date: &str, expected_status: &str| json!({"id":id, "revisit_at":date, "expected_status":expected_status});
    let write = local
        .dispatch(
            "gtd.revisit",
            update(task, "2026-12-01T18:00:00Z", "waiting"),
        )
        .await
        .unwrap();
    assert_eq!(write["changed"], true);
    let unchanged = local
        .dispatch(
            "gtd.revisit",
            update(task, "2026-12-01T13:00:00-05:00", "waiting"),
        )
        .await
        .unwrap();
    assert_eq!(unchanged["changed"], false);
    let refusal = local
        .dispatch(
            "gtd.revisit",
            update(task, "2026-12-02T18:00:00Z", "someday"),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        refusal.refusal_source(),
        RuntimeError::InvalidInput(_)
    ));
    let foreign = local
        .dispatch(
            "gtd.revisit",
            update(other, "2026-12-01T18:00:00Z", "waiting"),
        )
        .await
        .unwrap();
    assert_eq!(foreign["changed"], true);

    let local_events = events(&runtime, "local").await;
    let facts: Vec<_> = local_events
        .iter()
        .filter(|row| row.payload["gtd_write"]["kind"] == "revisit")
        .collect();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].kind, EventKind::NoteUpdated);
    assert_eq!(facts[0].target_id, Some(task));
    assert_eq!(
        facts[0].payload["gtd_write"],
        json!({
            "kind":"revisit", "task_id":task, "actor":"actor:revisit-actor",
        })
    );
    let diagnostics: Vec<_> = local_events
        .iter()
        .filter(|row| row.verb == "gtd.revisit")
        .filter_map(|row| row.payload.get("gtd_write_diagnostic"))
        .collect();
    assert_eq!(diagnostics.len(), 4);
    assert!(diagnostics.contains(&&json!({"kind":"linked","event_ids":[facts[0].id]})));
    for reason in ["same_status_noop", "refused_after_handler"] {
        assert!(diagnostics.contains(&&json!({"kind":"no_lifecycle_change","reason":reason})));
    }
    assert!(diagnostics.contains(&&json!({"kind":"withheld","withheld_event_count":1})));
    let foreign_events = events(&runtime, "revisit-private").await;
    let foreign_fact = foreign_events
        .iter()
        .find(|row| row.payload["gtd_write"]["kind"] == "revisit")
        .unwrap();
    assert_eq!(foreign_fact.target_id, Some(other));
    for diagnostic in diagnostics {
        assert!(!diagnostic
            .to_string()
            .contains(&foreign_fact.id.to_string()));
        assert!(!diagnostic.to_string().contains("revisit-private"));
    }

    let token = runtime.authorize(Namespace::local()).unwrap();
    let counts = runtime
        .read_event_counts(
            &token,
            json!({
                "since":"2020-01-01T00:00:00Z", "group_by":["from_status","to_status","actor"],
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        counts["counts_by_transition_and_actor"],
        json!([
            {"from_status":null,"to_status":"waiting","actor":"actor:revisit-actor","count":1},
        ])
    );
    assert_eq!(counts["missing_transition_evidence"]["count"], 0);
    assert_eq!(counts["settlement_unknown_count"], 0);
    assert_eq!(counts["withheld_gtd_write_event_count"], 1);
}

#[tokio::test]
async fn annotation_has_one_note_event_without_a_transition_or_missing_evidence() {
    let runtime = runtime(Some("writer"));
    let registry = registry(&runtime, "local", true);
    let task = assign(&registry, json!({"title":"annotation", "status":"next"})).await;
    let result = registry
        .dispatch(
            "gtd.transition",
            json!({
                "id":task, "status":"next", "note":"review complete",
            }),
        )
        .await
        .unwrap();
    assert_eq!(result["note_recorded"], true);
    let rows = events(&runtime, "local").await;
    assert!(rows
        .iter()
        .all(|row| row.kind != EventKind::TaskTransitioned));
    let updates: Vec<_> = rows
        .iter()
        .filter(|row| row.kind == EventKind::NoteUpdated)
        .collect();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].target_id, Some(task));
    assert_eq!(updates[0].verb, "gtd.transition");
    assert_eq!(
        updates[0].payload["gtd_write"],
        json!({
            "kind":"annotation", "actor":"actor:writer", "task_id":task,
        })
    );
    assert!(!updates[0].payload.to_string().contains("review complete"));

    let token = runtime.authorize(Namespace::local()).unwrap();
    let counts = runtime
        .read_event_counts(
            &token,
            json!({
                "since":"2020-01-01T00:00:00Z","group_by":["from_status","to_status","actor"],
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        counts["counts_by_transition_and_actor"],
        json!([
            {"from_status":null,"to_status":"next","actor":"actor:writer","count":1},
        ]),
        "only assignment supplies a status"
    );
    assert_eq!(counts["missing_transition_evidence"]["count"], 0);
}

#[tokio::test]
async fn annotation_event_failure_rolls_back_the_exact_task_snapshot() {
    let runtime = runtime(Some("writer"));
    let registry = registry(&runtime, "local", true);
    let task = assign(&registry, json!({"title":"annotation", "status":"next"})).await;
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.notes(&token).unwrap();
    let before = store.get_note(task).await.unwrap().unwrap();
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_script(
            "CREATE TRIGGER reject_annotation BEFORE INSERT ON events
         WHEN NEW.kind = 'note_updated' AND NEW.verb = 'gtd.transition'
         BEGIN SELECT RAISE(ABORT, 'annotation event refused'); END;"
                .into(),
        )
        .await
        .unwrap();
    registry
        .dispatch(
            "gtd.transition",
            json!({
                "id":task, "status":"next", "note":"must roll back",
            }),
        )
        .await
        .expect_err("event insert failed");
    let after = store.get_note(task).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert!(events(&runtime, "local")
        .await
        .iter()
        .all(|row| row.payload["gtd_write"]["kind"] != "annotation"));
}

#[tokio::test]
async fn revisit_event_failure_preserves_the_exact_task_snapshot() {
    let runtime = runtime(Some("revisit-actor"));
    let registry = registry(&runtime, "local", true);
    let task = assign(
        &registry,
        json!({
            "title":"parked task", "status":"waiting", "revisit_at":"2026-12-01T18:00:00Z",
        }),
    )
    .await;
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.notes(&token).unwrap();
    let before = store.get_note(task).await.unwrap().unwrap();
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_script(
            "CREATE TRIGGER reject_revisit_event BEFORE INSERT ON events
         WHEN NEW.kind = 'note_updated' AND NEW.verb = 'gtd.revisit'
         BEGIN SELECT RAISE(ABORT, 'revisit event refused'); END;"
                .into(),
        )
        .await
        .unwrap();
    registry
        .dispatch(
            "gtd.revisit",
            json!({
                "id":task, "revisit_at":"2026-12-02T18:00:00Z", "expected_status":"waiting",
            }),
        )
        .await
        .unwrap_err();
    let after = store.get_note(task).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    let rows = events(&runtime, "local").await;
    assert!(rows
        .iter()
        .all(|row| row.payload["gtd_write"]["kind"] != "revisit"));
}
