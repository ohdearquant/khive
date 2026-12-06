use std::path::Path;
use std::sync::Arc;

use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{
    Gate, KhiveRuntime, Namespace, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

pub const VERB: &str = "memory.supersede_census";
pub const ACTOR: &str = "census-reader";
pub const NOTICE: &str = "Targets in declared owned namespaces are listed too and may reflect intentional writes. Only the selected local store is checked, and remote targets are reported without lookup.";

pub struct Fixture {
    pub registry: VerbRegistry,
    pub runtime: KhiveRuntime,
    pub directory: TempDir,
}

pub fn open(path: &Path) -> KhiveRuntime {
    KhiveRuntime::new_for_test(RuntimeConfig {
        db_path: Some(path.to_path_buf()),
        actor_id: Some(ACTOR.into()),
        brain_profile: None,
        events_split: None,
        packs: vec!["kg".into(), "memory".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap()
}

pub fn registry(runtime: &KhiveRuntime, actor: &str, gate: Option<Arc<dyn Gate>>) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(actor.into()));
    builder.with_visible_namespaces(vec![
        Namespace::parse("work").unwrap(),
        Namespace::parse("owned").unwrap(),
    ]);
    builder.with_owned_namespaces(vec![Namespace::parse("owned").unwrap()]);
    if let Some(gate) = gate {
        builder.with_gate(gate);
    }
    builder.register(KgPack::new(runtime.clone()));
    builder.register(MemoryPack::new(runtime.clone()));
    let registry = builder.build().unwrap();
    runtime.install_edge_rules(registry.all_edge_rules());
    registry
}

pub async fn fixture(statements: Vec<SqlStatement>) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let runtime = open(&directory.path().join("census.db"));
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime.entities(&token).unwrap();
    runtime.graph(&token).unwrap();
    runtime.notes(&token).unwrap();
    // Historical supersedes can violate today's write guard. Seed only this
    // private fixture through the real SQL writer, never a production store.
    write(&runtime, statements).await;
    let registry = registry(&runtime, ACTOR, None);
    Fixture {
        directory,
        runtime,
        registry,
    }
}

pub async fn write(runtime: &KhiveRuntime, statements: Vec<SqlStatement>) {
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_batch(statements)
        .await
        .unwrap();
}

pub fn target(number: u128) -> Uuid {
    Uuid::from_u128((0x1234_5678_u128 << 96) + number)
}

pub fn note(id: Uuid, namespace: &str, reference: Option<&str>, deleted: bool) -> SqlStatement {
    SqlStatement::new(
        "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at,deleted_at) VALUES(?1,?2,'memory','census fixture',?3,1,1,?4)",
        vec![SqlValue::Text(id.to_string()),SqlValue::Text(namespace.into()),
            reference.map(|value| SqlValue::Json(json!({"supersedes":value}))).unwrap_or(SqlValue::Null),
            if deleted { SqlValue::Integer(2) } else { SqlValue::Null }],
    )
}

pub fn edge(
    id: u128,
    namespace: &str,
    source: Uuid,
    target: Uuid,
    remote: Option<&str>,
) -> SqlStatement {
    SqlStatement::new(
        "INSERT INTO graph_edges(namespace,id,source_id,target_id,relation,created_at,updated_at,target_backend) VALUES(?1,?2,?3,?4,'supersedes',1,1,?5)",
        vec![SqlValue::Text(namespace.into()),SqlValue::Text(Uuid::from_u128(id).to_string()),SqlValue::Text(source.to_string()),SqlValue::Text(target.to_string()),SqlValue::from_opt_text(remote)],
    )
}

pub async fn snapshot(runtime: &KhiveRuntime) -> Value {
    let mut reader = runtime.sql().reader().await.unwrap();
    let mut snapshot = serde_json::Map::new();
    for table in [
        "entities",
        "notes",
        "graph_edges",
        "notes_seq",
        "graph_edges_seq",
    ] {
        let rows = reader
            .query_all(SqlStatement::new(
                format!("SELECT * FROM {table} ORDER BY 1"),
                vec![],
            ))
            .await
            .unwrap();
        snapshot.insert(table.into(), serde_json::to_value(rows).unwrap());
    }
    Value::Object(snapshot)
}

pub fn reads(runtime: &KhiveRuntime) -> u64 {
    runtime
        .backend()
        .pool()
        .reader_acquisition_snapshot()
        .acquisitions
}

pub async fn pending_prefix() -> (Fixture, String) {
    let mut rows = vec![note(Uuid::from_u128(1), "work", Some("12345678"), false)];
    rows.extend((1..=1001).map(|number| note(target(number), "local", None, true)));
    rows.push(note(target(1002), "private-target", None, true));
    let fixture = fixture(rows).await;
    let first = fixture
        .registry
        .dispatch(VERB, json!({"namespace":"work"}))
        .await
        .unwrap();
    assert_eq!(first["examined"], 1000);
    assert_eq!(first["findings"], json!([]));
    assert_eq!(first["notice"], NOTICE);
    let cursor = first["next_cursor"]
        .as_str()
        .expect("empty page retains continuation")
        .to_owned();
    (fixture, cursor)
}
