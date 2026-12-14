//! The one-time move of quarantined messages stored before ingest addressed every quarantine to
//! the configured actor.

use khive_pack_comm::quarantine_readdress::{readdress_legacy_quarantine, QuarantineReaddress};
use khive_pack_comm::CommPack;
use khive_pack_kg as _;
use khive_runtime::{
    ChannelIngestCapability, KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

const MAINTAINER: &str = "maintainer";
const LANDING: &str = "alice";
const NAMESPACE: &str = "local";
const ELSEWHERE: &str = "elsewhere";

/// A store written by a runtime with no configured actor, the way every quarantine was
/// addressed before ingest sent quarantines to the configured actor.
struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl Fixture {
    fn new() -> Self {
        let config = RuntimeConfig {
            db_path: None,
            packs: vec!["kg".to_owned(), CommPack::NAME.to_owned()],
            actor_id: None,
            ..RuntimeConfig::no_embeddings()
        };
        let runtime = KhiveRuntime::new(config).expect("in-memory SQLite runtime");
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&["kg".to_owned()], runtime.clone(), &mut builder)
            .expect("register kg");
        builder.register(CommPack::new_with_channel_ingest_capability(
            runtime.clone(),
            ChannelIngestCapability::grant_for_direct_composition(),
        ));
        let registry = builder.build().expect("comm registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply schema plans");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { runtime, registry }
    }

    async fn ingest(&self, external_id: &str, quarantined: bool) -> String {
        self.ingest_in(NAMESPACE, external_id, quarantined).await
    }

    async fn ingest_in(&self, namespace: &str, external_id: &str, quarantined: bool) -> String {
        let receipt = self
            .registry
            .dispatch(
                "comm.ingest",
                json!({
                    "namespace": namespace,
                    "from": "external:sender",
                    "to": LANDING,
                    "content": format!("inbound {external_id}"),
                    "external_id": external_id,
                    "channel_kind": "email",
                    "channel_slug": "fixture-mailbox",
                    "metadata": {"quarantined": quarantined, "quarantine_reason": "off-allowlist"},
                }),
            )
            .await
            .expect("ingest");
        receipt["full_id"]
            .as_str()
            .expect("ingest receipt full_id")
            .to_owned()
    }

    async fn inbox_ids(&self, actor: &str) -> Vec<String> {
        let inbox = self
            .registry
            .dispatch_with_identity(
                "comm.inbox",
                json!({"status": "all", "limit": 200}),
                Some(RequestIdentity {
                    namespace: "local".to_owned(),
                    actor_id: Some(actor.to_owned()),
                    ..Default::default()
                }),
            )
            .await
            .expect("inbox");
        inbox["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .map(|message| message["full_id"].as_str().expect("full_id").to_owned())
            .collect()
    }

    async fn row(&self, id: &str) -> (Value, i64) {
        let sql = self.runtime.sql();
        let mut reader = sql.reader().await.expect("reader");
        let row = reader
            .query_row(SqlStatement {
                sql: "SELECT properties, updated_at FROM notes WHERE id = ?1".into(),
                params: vec![SqlValue::Text(id.to_owned())],
                label: None,
            })
            .await
            .expect("read note")
            .expect("note row");
        let properties = match row.get("properties") {
            Some(SqlValue::Text(text)) => serde_json::from_str(text).expect("properties json"),
            other => panic!("properties column: {other:?}"),
        };
        (properties, row.i64("updated_at").expect("updated_at"))
    }

    async fn text_column(&self, id: &str, column: &str) -> String {
        let sql = self.runtime.sql();
        let mut reader = sql.reader().await.expect("reader");
        let row = reader
            .query_row(SqlStatement {
                sql: format!("SELECT {column} FROM notes WHERE id = ?1"),
                params: vec![SqlValue::Text(id.to_owned())],
                label: None,
            })
            .await
            .expect("read note")
            .expect("note row");
        match row.get(column) {
            Some(SqlValue::Text(text)) => text.clone(),
            other => panic!("{column} column: {other:?}"),
        }
    }

    async fn call(&self, actor: &str, verb: &str, args: Value) -> Option<Value> {
        self.registry
            .dispatch_with_identity(
                verb,
                args,
                Some(RequestIdentity {
                    namespace: "local".to_owned(),
                    actor_id: Some(actor.to_owned()),
                    ..Default::default()
                }),
            )
            .await
            .ok()
    }

    /// The read paths through which `actor` finds the message `id`, in the order inbox, thread,
    /// read, get, search. `query` is a word of the message's stored content.
    async fn paths_finding(&self, actor: &str, id: &str, query: &str) -> Vec<&'static str> {
        let names =
            |value: Option<Value>| value.is_some_and(|value| value.to_string().contains(id));
        let mut found = Vec::new();
        if self.inbox_ids(actor).await.iter().any(|seen| seen == id) {
            found.push("inbox");
        }
        if names(self.call(actor, "comm.thread", json!({"id": id})).await) {
            found.push("thread");
        }
        if names(self.call(actor, "comm.read", json!({"id": id})).await) {
            found.push("read");
        }
        if names(self.call(actor, "get", json!({"id": id})).await) {
            found.push("get");
        }
        let hits = self
            .call(actor, "search", json!({"kind": "note", "query": query}))
            .await;
        if hits.as_ref().and_then(Value::as_array).is_some_and(|hits| {
            hits.iter().any(|hit| {
                ["id", "full_id"].iter().any(|key| {
                    hit[*key]
                        .as_str()
                        .is_some_and(|hit_id| hit_id.len() >= 8 && id.starts_with(hit_id))
                })
            })
        }) {
            found.push("search");
        }
        found
    }

    async fn markers(&self) -> Vec<(String, String, String)> {
        let sql = self.runtime.sql();
        let mut reader = sql.reader().await.expect("reader");
        reader
            .query_all(SqlStatement {
                sql: "SELECT step, namespace, actor FROM comm_maintenance ORDER BY step, namespace"
                    .into(),
                params: vec![],
                label: None,
            })
            .await
            .expect("read comm_maintenance")
            .iter()
            .map(
                |row| match (row.get("step"), row.get("namespace"), row.get("actor")) {
                    (
                        Some(SqlValue::Text(step)),
                        Some(SqlValue::Text(namespace)),
                        Some(SqlValue::Text(actor)),
                    ) => (step.clone(), namespace.clone(), actor.clone()),
                    other => panic!("comm_maintenance row: {other:?}"),
                },
            )
            .collect()
    }

    async fn execute(&self, sql: &str, params: Vec<SqlValue>) {
        let access = self.runtime.sql();
        let mut writer = access.writer().await.expect("writer");
        writer
            .execute(SqlStatement {
                sql: sql.into(),
                params,
                label: None,
            })
            .await
            .expect("execute");
    }

    async fn readdress(&self, actor: Option<&str>) -> QuarantineReaddress {
        self.readdress_in(NAMESPACE, actor).await
    }

    async fn readdress_in(&self, namespace: &str, actor: Option<&str>) -> QuarantineReaddress {
        let sql = self.runtime.sql();
        readdress_legacy_quarantine(sql.as_ref(), namespace, actor)
            .await
            .expect("readdress")
    }
}

fn marker(namespace: &str) -> (String, String, String) {
    (
        "quarantine_readdress".to_owned(),
        namespace.to_owned(),
        MAINTAINER.to_owned(),
    )
}

fn done_marker() -> Vec<(String, String, String)> {
    vec![marker(NAMESPACE)]
}

#[tokio::test]
async fn a_quarantine_stored_before_the_rule_moves_to_the_configured_actor_once() {
    let f = Fixture::new();
    let quarantined = f.ingest("legacy-quarantine", true).await;
    let ordinary = f.ingest("ordinary-mail", false).await;

    // Control: before the step the landing actor reads the quarantined message and the
    // configured actor does not.
    let landing = f.inbox_ids(LANDING).await;
    assert!(
        landing.contains(&quarantined),
        "landing actor reads the legacy quarantine"
    );
    assert!(landing.contains(&ordinary));
    assert!(!f.inbox_ids(MAINTAINER).await.contains(&quarantined));
    let (ordinary_before, ordinary_updated_before) = f.row(&ordinary).await;

    assert_eq!(
        f.readdress(Some(MAINTAINER)).await,
        QuarantineReaddress::Completed { moved: 1 }
    );

    let landing = f.inbox_ids(LANDING).await;
    assert!(
        !landing.contains(&quarantined),
        "landing actor no longer reads it"
    );
    assert!(
        landing.contains(&ordinary),
        "ordinary mail stays with its recipient"
    );
    assert!(f.inbox_ids(MAINTAINER).await.contains(&quarantined));
    let (moved, moved_updated) = f.row(&quarantined).await;
    assert_eq!(moved["to_actor"], MAINTAINER);
    assert_eq!(moved["quarantine_readdressed_from"], LANDING);
    assert_eq!(
        f.row(&ordinary).await,
        (ordinary_before, ordinary_updated_before)
    );
    assert_eq!(f.markers().await, done_marker());

    // A second run reads the record and changes nothing.
    assert_eq!(
        f.readdress(Some(MAINTAINER)).await,
        QuarantineReaddress::AlreadyDone
    );
    assert_eq!(f.row(&quarantined).await, (moved, moved_updated));
    assert_eq!(f.markers().await, done_marker());
}

#[tokio::test]
async fn a_recorded_step_is_read_before_any_message_is_selected() {
    let f = Fixture::new();
    let quarantined = f.ingest("legacy-quarantine", true).await;
    let (before, updated_before) = f.row(&quarantined).await;
    f.execute(
        "INSERT INTO comm_maintenance(step, namespace, actor, completed_at) VALUES(?1, ?2, ?3, ?4)",
        vec![
            SqlValue::Text("quarantine_readdress".to_owned()),
            SqlValue::Text(NAMESPACE.to_owned()),
            SqlValue::Text("earlier-maintainer".to_owned()),
            SqlValue::Integer(1),
        ],
    )
    .await;

    assert_eq!(
        f.readdress(Some(MAINTAINER)).await,
        QuarantineReaddress::AlreadyDone
    );
    assert_eq!(f.row(&quarantined).await, (before, updated_before));
    assert!(f.inbox_ids(LANDING).await.contains(&quarantined));
}

#[tokio::test]
async fn no_configured_actor_moves_nothing_and_records_nothing() {
    let f = Fixture::new();
    let quarantined = f.ingest("legacy-quarantine", true).await;
    f.ingest("ordinary-mail", false).await;
    let (before, updated_before) = f.row(&quarantined).await;

    for actor in [None, Some(""), Some("   ")] {
        assert_eq!(
            f.readdress(actor).await,
            QuarantineReaddress::NoConfiguredActor { remaining: 1 }
        );
    }
    assert_eq!(f.row(&quarantined).await, (before, updated_before));
    assert!(f.markers().await.is_empty());

    // The unrecorded step still runs once an actor is configured.
    assert_eq!(
        f.readdress(Some(MAINTAINER)).await,
        QuarantineReaddress::Completed { moved: 1 }
    );
    assert_eq!(f.markers().await, done_marker());
}

#[tokio::test]
async fn messages_move_in_pages_and_the_record_follows_the_last_one() {
    // Two of the messages stay as they are, so 130 leaves exactly one full page to move and the
    // record follows an empty last page; 131 leaves a full page and one more message.
    for count in [130_usize, 131] {
        let f = Fixture::new();
        let mut ids = Vec::with_capacity(count);
        for n in 0..count {
            ids.push(f.ingest(&format!("legacy-{n}"), true).await);
        }
        // One already addressed to the configured actor and one soft-deleted stay as they are.
        // SQLite's JSON expression indexes refuse a live message whose properties do not
        // parse; the Postgres statement test covers that row.
        f.execute(
            "UPDATE notes SET properties = json_set(properties, '$.to_actor', ?2) WHERE id = ?1",
            vec![
                SqlValue::Text(ids[0].clone()),
                SqlValue::Text(MAINTAINER.to_owned()),
            ],
        )
        .await;
        f.execute(
            "UPDATE notes SET deleted_at = 1 WHERE id = ?1",
            vec![SqlValue::Text(ids[1].clone())],
        )
        .await;

        assert_eq!(
            f.readdress(Some(MAINTAINER)).await,
            QuarantineReaddress::Completed {
                moved: count as u64 - 2
            },
            "{count} quarantined messages"
        );
        assert!(f
            .row(&ids[0])
            .await
            .0
            .get("quarantine_readdressed_from")
            .is_none());
        assert_eq!(f.row(&ids[1]).await.0["to_actor"], LANDING);
        for id in &ids[2..] {
            let (properties, _) = f.row(id).await;
            assert_eq!(properties["to_actor"], MAINTAINER);
            assert_eq!(properties["quarantine_readdressed_from"], LANDING);
        }
        assert_eq!(f.markers().await, done_marker());
    }
}

/// A message that another writer readdresses between its page read and its update is read again
/// in a second pass and moved; the step is recorded only after a pass in which every selected
/// message moved.
#[tokio::test]
async fn a_message_changed_under_the_step_moves_in_a_second_pass() {
    let f = Fixture::new();
    let mut ids = [
        f.ingest("legacy-a", true).await,
        f.ingest("legacy-b", true).await,
    ];
    ids.sort();
    let (first, second) = (&ids[0], &ids[1]);
    // While the first message moves, another writer readdresses the second to a third actor,
    // so the second's update, which checks the actor its page read, changes nothing.
    f.execute(
        &format!(
            "CREATE TRIGGER fixture_concurrent_readdress AFTER UPDATE OF properties ON notes \
             WHEN NEW.id = '{first}' AND json_extract(NEW.properties, '$.to_actor') = '{MAINTAINER}' \
             BEGIN UPDATE notes SET properties = json_set(properties, '$.to_actor', 'bob') \
             WHERE id = '{second}' AND json_extract(properties, '$.to_actor') = '{LANDING}'; END"
        ),
        vec![],
    )
    .await;

    assert_eq!(
        f.readdress(Some(MAINTAINER)).await,
        QuarantineReaddress::Completed { moved: 2 }
    );
    let (first_row, _) = f.row(first).await;
    assert_eq!(first_row["to_actor"], MAINTAINER);
    assert_eq!(first_row["quarantine_readdressed_from"], LANDING);
    let (second_row, _) = f.row(second).await;
    assert_eq!(second_row["to_actor"], MAINTAINER);
    assert_eq!(second_row["quarantine_readdressed_from"], "bob");
    assert_eq!(f.markers().await, done_marker());
}

/// After the move the landing actor finds the message through none of inbox, thread, read, get
/// and search, and the configured actor finds it through each.
#[tokio::test]
async fn every_read_path_follows_the_moved_message_to_the_configured_actor() {
    let f = Fixture::new();
    let quarantined = f.ingest("legacy-quarantine", true).await;
    let content = f.text_column(&quarantined, "content").await;
    let query = content
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|word| word.len() >= 5)
        .expect("a searchable word in the stored content")
        .to_owned();
    let every = vec!["inbox", "thread", "read", "get", "search"];

    // Control: before the step the landing actor finds it through every path and the configured
    // actor through none.
    assert_eq!(f.paths_finding(LANDING, &quarantined, &query).await, every);
    assert_eq!(
        f.paths_finding(MAINTAINER, &quarantined, &query).await,
        Vec::<&str>::new()
    );

    assert_eq!(
        f.readdress(Some(MAINTAINER)).await,
        QuarantineReaddress::Completed { moved: 1 }
    );

    assert_eq!(
        f.paths_finding(LANDING, &quarantined, &query).await,
        Vec::<&str>::new()
    );
    assert_eq!(
        f.paths_finding(MAINTAINER, &quarantined, &query).await,
        every
    );
}

/// The step moves only messages in the namespace it runs on and records only that namespace; the
/// other namespace's own step then moves its message.
#[tokio::test]
async fn the_step_moves_only_messages_in_its_own_namespace() {
    let f = Fixture::new();
    let here = f.ingest("legacy-here", true).await;
    let elsewhere = f.ingest_in(ELSEWHERE, "legacy-elsewhere", true).await;
    assert_eq!(f.text_column(&elsewhere, "namespace").await, ELSEWHERE);
    let elsewhere_before = f.row(&elsewhere).await;

    assert_eq!(
        f.readdress(Some(MAINTAINER)).await,
        QuarantineReaddress::Completed { moved: 1 }
    );
    assert_eq!(f.row(&here).await.0["to_actor"], MAINTAINER);
    assert_eq!(f.row(&elsewhere).await, elsewhere_before);
    assert_eq!(f.markers().await, done_marker());

    // Control: the same message moves when the step runs on its own namespace.
    assert_eq!(
        f.readdress_in(ELSEWHERE, Some(MAINTAINER)).await,
        QuarantineReaddress::Completed { moved: 1 }
    );
    let (moved, _) = f.row(&elsewhere).await;
    assert_eq!(moved["to_actor"], MAINTAINER);
    assert_eq!(moved["quarantine_readdressed_from"], LANDING);
    assert_eq!(
        f.markers().await,
        vec![marker(ELSEWHERE), marker(NAMESPACE)]
    );
}
