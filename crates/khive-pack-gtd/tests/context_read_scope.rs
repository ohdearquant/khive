use khive_pack_gtd::GtdPack;
use khive_pack_kg::KgPack;
use khive_runtime::{
    KhiveRuntime, Namespace, RequestIdentity, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{EdgeRelation, Event, SqlStatement};
use khive_types::{EventKind, SubstrateKind};
use serde_json::{json, Value};
use uuid::Uuid;

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl Fixture {
    fn new(visible: &[&str]) -> Self {
        let runtime = KhiveRuntime::memory().unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(runtime.clone()));
        builder.register(GtdPack::new(runtime.clone()));
        builder.with_visible_namespaces(
            visible
                .iter()
                .map(|ns| Namespace::parse(ns).unwrap())
                .collect(),
        );
        let registry = builder.build().unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { runtime, registry }
    }

    async fn entity(&self, namespace: &str) -> Uuid {
        let reply = self
            .registry
            .dispatch(
                "create",
                json!({
                    "kind":"concept", "name":format!("context {namespace}"),
                    "namespace":namespace, "skip_dedup_check":true,
                }),
            )
            .await
            .unwrap();
        Uuid::parse_str(reply["id"].as_str().unwrap()).unwrap()
    }

    async fn task_state(&self) -> Value {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut rows = Vec::new();
        for sql in [
            "SELECT id, namespace, content, properties, version FROM notes WHERE kind='task' ORDER BY id",
            "SELECT id, namespace, source_id, target_id, relation, deleted_at FROM graph_edges ORDER BY id",
        ] {
            rows.push(format!("{:?}", reader.query_all(SqlStatement::new(sql, vec![])).await.unwrap()));
        }
        json!(rows)
    }

    async fn assert_context(&self, reply: &Value, namespace: &str, target: Uuid) -> Uuid {
        let id = Uuid::parse_str(
            reply
                .get("full_id")
                .unwrap_or(&reply["id"])
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let token = self
            .runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let note = self
            .runtime
            .notes(&token)
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(note.namespace, namespace);
        assert_eq!(
            note.properties.unwrap()["context_entity_id"],
            target.to_string()
        );
        let edge = self
            .runtime
            .get_edge_by_natural_key_including_deleted(
                &token,
                namespace,
                id,
                target,
                EdgeRelation::Annotates,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edge.namespace, namespace);
        assert_eq!((edge.source_id, edge.target_id), (id, target));
        assert!(edge.deleted_at.is_none());
        id
    }
}

fn create_args(verb: &str, context: Value) -> Value {
    match verb {
        "gtd.assign" => json!({"title":"context task", "context_entity_id":context}),
        "create" => {
            json!({"kind":"note", "note_kind":"task", "title":"context task", "context_entity_id":context})
        }
        _ => unreachable!(),
    }
}

fn assert_not_readable(error: RuntimeError, id: Uuid) -> String {
    let RuntimeError::NotFound(message) = error else {
        panic!("expected the context not-found refusal, got {error:?}");
    };
    assert_eq!(
        message,
        format!("context_entity_id {id} is not a readable entity")
    );
    message.replace(&id.to_string(), "<id>")
}

#[tokio::test]
async fn primary_context_is_canonical_and_annotated_on_both_creates() {
    let f = Fixture::new(&[]);
    let context = f.entity("local").await;
    for verb in ["gtd.assign", "create"] {
        let reply = f
            .registry
            .dispatch(
                verb,
                create_args(verb, json!(context.to_string().to_uppercase())),
            )
            .await
            .unwrap();
        f.assert_context(&reply, "local", context).await;
    }
}

#[tokio::test]
async fn configured_visible_context_survives_explicit_write_namespace_and_updates() {
    let f = Fixture::new(&["context-visible"]);
    let first = f.entity("context-visible").await;
    let second = f.entity("context-visible").await;
    for verb in ["gtd.assign", "create"] {
        for namespace in [None, Some("task-owner")] {
            let mut args = create_args(verb, json!(first));
            if let Some(namespace) = namespace {
                args["namespace"] = json!(namespace);
            }
            let reply = f.registry.dispatch(verb, args).await.unwrap();
            let owner = namespace.unwrap_or("local");
            let id = f.assert_context(&reply, owner, first).await;
            let mut update = json!({"id":id,"properties":{"context_entity_id":second}});
            if let Some(namespace) = namespace {
                update["namespace"] = json!(namespace);
            }
            f.registry.dispatch("update", update).await.unwrap();
            f.assert_context(&reply, owner, second).await;
        }
    }
}

#[tokio::test]
async fn request_identity_context_uses_both_namespaces_with_and_without_explicit_namespace() {
    let f = Fixture::new(&[]);
    let context = f.entity("identity-context").await;
    let next = f.entity("identity-context").await;
    let hidden = f.entity("identity-hidden").await;
    let identity = RequestIdentity {
        namespace: "local".into(),
        visible_namespaces: vec!["local".into(), "identity-context".into()],
        ..Default::default()
    };
    for explicit in [false, true] {
        for verb in ["gtd.assign", "create"] {
            let mut args = create_args(verb, json!(context));
            if explicit {
                args["namespace"] = json!("local");
            }
            let reply = f
                .registry
                .dispatch_with_identity(verb, args, Some(identity.clone()))
                .await
                .unwrap();
            let id = f.assert_context(&reply, "local", context).await;
            let mut args = json!({"id":id,"properties":{"context_entity_id":next}});
            if explicit {
                args["namespace"] = json!("local");
            }
            f.registry
                .dispatch_with_identity("update", args, Some(identity.clone()))
                .await
                .unwrap();
            f.assert_context(&reply, "local", next).await;
            let before = f.task_state().await;
            let mut hidden_args = create_args(verb, json!(hidden));
            if explicit {
                hidden_args["namespace"] = json!("local");
            }
            assert_not_readable(
                f.registry
                    .dispatch_with_identity(verb, hidden_args, Some(identity.clone()))
                    .await
                    .unwrap_err(),
                hidden,
            );
            assert_eq!(f.task_state().await, before);
        }
    }
}

#[tokio::test]
async fn hidden_records_and_missing_ids_have_identical_refusals_before_substrate() {
    let f = Fixture::new(&[]);
    let hidden = f.entity("hidden-context").await;
    let note = f
        .registry
        .dispatch(
            "create",
            json!({
                "kind":"observation","content":"hidden note","namespace":"hidden-context"
            }),
        )
        .await
        .unwrap();
    let note = Uuid::parse_str(note["id"].as_str().unwrap()).unwrap();
    let token = f
        .runtime
        .authorize(Namespace::parse("hidden-context").unwrap())
        .unwrap();
    let event = Event::new(
        "hidden-context",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "context-fixture",
    );
    let event_id = event.id;
    f.runtime
        .events(&token)
        .unwrap()
        .append_event(event)
        .await
        .unwrap();
    for verb in ["gtd.assign", "create"] {
        let before = f.task_state().await;
        let missing = Uuid::new_v4();
        let refusal = assert_not_readable(
            f.registry
                .dispatch(verb, create_args(verb, json!(missing)))
                .await
                .unwrap_err(),
            missing,
        );
        for id in [hidden, note, event_id] {
            assert_eq!(
                assert_not_readable(
                    f.registry
                        .dispatch(verb, create_args(verb, json!(id)))
                        .await
                        .unwrap_err(),
                    id
                ),
                refusal
            );
            assert_eq!(f.task_state().await, before);
        }
    }
}

#[tokio::test]
async fn tombstoned_and_merged_contexts_do_not_disclose_a_merge_target() {
    let f = Fixture::new(&["context-visible"]);
    let deleted = f.entity("context-visible").await;
    f.registry
        .dispatch("delete", json!({"id":deleted}))
        .await
        .unwrap();
    let merged = f.entity("context-visible").await;
    let kept = f.entity("context-visible").await;
    f.registry
        .dispatch(
            "merge",
            json!({"into_id":kept,"from_id":merged,"namespace":"context-visible"}),
        )
        .await
        .unwrap();
    for verb in ["gtd.assign", "create"] {
        let before = f.task_state().await;
        for id in [deleted, merged] {
            let refusal = assert_not_readable(
                f.registry
                    .dispatch(verb, create_args(verb, json!(id)))
                    .await
                    .unwrap_err(),
                id,
            );
            assert!(!refusal.contains(&kept.to_string()));
            assert_eq!(f.task_state().await, before);
        }
    }
}

#[tokio::test]
async fn readable_nonentities_keep_the_existing_kind_refusal() {
    let f = Fixture::new(&["context-visible"]);
    let note = f
        .registry
        .dispatch(
            "create",
            json!({"kind":"observation","content":"visible note","namespace":"context-visible"}),
        )
        .await
        .unwrap();
    let id = Uuid::parse_str(note["id"].as_str().unwrap()).unwrap();
    let token = f
        .runtime
        .authorize(Namespace::parse("context-visible").unwrap())
        .unwrap();
    let event = Event::new(
        "context-visible",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "context-fixture",
    );
    let event_id = event.id;
    f.runtime
        .events(&token)
        .unwrap()
        .append_event(event)
        .await
        .unwrap();
    for verb in ["gtd.assign", "create"] {
        for (id, kind) in [(id, "note kind \"observation\""), (event_id, "event")] {
            let before = f.task_state().await;
            let error = f
                .registry
                .dispatch(verb, create_args(verb, json!(id)))
                .await
                .unwrap_err();
            let RuntimeError::InvalidInput(message) = error else {
                panic!("wrong refusal: {error:?}");
            };
            assert_eq!(
                message,
                format!("context_entity_id {id} must reference a KG entity; got {kind}")
            );
            assert_eq!(f.task_state().await, before);
        }
    }
}

#[tokio::test]
async fn visible_only_dependencies_still_refuse_on_both_creates() {
    let f = Fixture::new(&["context-visible"]);
    let blocker = f
        .registry
        .dispatch(
            "gtd.assign",
            json!({"title":"foreign blocker","namespace":"context-visible"}),
        )
        .await
        .unwrap();
    for verb in ["gtd.assign", "create"] {
        let mut args = create_args(verb, Value::Null);
        args.as_object_mut().unwrap().remove("context_entity_id");
        args["depends_on"] = json!([blocker["full_id"]]);
        let before = f.task_state().await;
        let error = f.registry.dispatch(verb, args).await.unwrap_err();
        assert!(matches!(error, RuntimeError::NotFound(_)), "{error:?}");
        assert_eq!(f.task_state().await, before);
    }
}

#[tokio::test]
async fn context_reads_keep_the_stored_reference_after_entity_deletion() {
    let f = Fixture::new(&["context-visible"]);
    let target = f.entity("context-visible").await;
    let task = f
        .registry
        .dispatch("gtd.assign", create_args("gtd.assign", json!(target)))
        .await
        .unwrap();
    f.registry
        .dispatch("delete", json!({"id":target}))
        .await
        .unwrap();
    let before = f.task_state().await;
    let matches = f
        .registry
        .dispatch("gtd.tasks", json!({"context_entity_id":target}))
        .await
        .unwrap();
    assert_eq!(matches.as_array().unwrap().len(), 1);
    assert_eq!(matches[0]["full_id"], task["full_id"]);
    assert_eq!(
        matches[0]["properties"]["context_entity_id"],
        target.to_string()
    );
    assert_eq!(f.task_state().await, before);
}
