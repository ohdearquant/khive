//! A bound `link` commits its edge and its event in one transaction (ADR-228 Amendment 6).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

fn link_args(source: Uuid, target: Uuid, relation: &str) -> Value {
    json!({"source_id": source, "target_id": target, "relation": relation})
}

async fn bind_read_write(
    url: &PostgresUrl,
    schema: &str,
    data: &Path,
) -> (KhiveRuntime, VerbRegistry) {
    let bound = runtime_under(data)
        .bind_postgres_project(
            &["kg"],
            PostgresProject::new(url.clone(), schema.to_owned(), OpenMode::ReadWrite),
        )
        .await
        .expect("bind read-write Postgres project");
    let registry = registry_over(&bound);
    (bound, registry)
}

/// Run `statements` in one committed transaction on a connection of their own.
async fn run_setup_sql(url: &PostgresUrl, schema: &str, statements: &str) {
    let mut admin = PostgresStore::open(url, schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write store for setup");
    let transaction = admin
        .write_transaction("test_setup")
        .await
        .expect("setup tx");
    transaction
        .batch_execute(statements)
        .await
        .expect("setup statements");
    transaction.commit().await.expect("commit setup");
}

/// The rows in `local` with this natural key, read on a fresh connection: `(id, weight, deleted)`.
async fn edges_with_key(
    url: &PostgresUrl,
    schema: &str,
    source: Uuid,
    target: Uuid,
    relation: &str,
) -> Vec<(String, f64, bool)> {
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only for edges");
    let query = format!(
        "SELECT id, weight, deleted_at IS NOT NULL FROM \"{schema}\".graph_edges \
         WHERE namespace = 'local' AND source_id = '{source}' AND target_id = '{target}' \
         AND relation = '{relation}' ORDER BY id"
    );
    let transaction = store.read_transaction().await.expect("edges read tx");
    let rows = transaction
        .query_typed(&query, &[])
        .await
        .expect("edges query");
    let edges = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    transaction.commit().await.expect("commit edges read");
    edges
}

/// The link events of edges from `source` to `target`, read on a fresh connection in write
/// order: `(kind, mutation, carries a preimage)`.
async fn link_events_between(
    url: &PostgresUrl,
    schema: &str,
    source: Uuid,
    target: Uuid,
) -> Vec<(String, String, bool)> {
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only for events");
    let query = format!(
        "SELECT kind, COALESCE((payload::jsonb)->>'mutation', ''), \
         COALESCE(jsonb_typeof((payload::jsonb)->'previous') = 'object', false) \
         FROM \"{schema}\".events \
         WHERE kind IN ('link_created', 'edge_updated') \
         AND (payload::jsonb)->>'source_id' = '{source}' \
         AND (payload::jsonb)->>'target_id' = '{target}' \
         ORDER BY created_at, id"
    );
    let transaction = store.read_transaction().await.expect("events read tx");
    let rows = transaction
        .query_typed(&query, &[])
        .await
        .expect("events query");
    let events = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    transaction.commit().await.expect("commit events read");
    events
}

fn created_event() -> Vec<(String, String, bool)> {
    vec![("link_created".to_owned(), "created".to_owned(), false)]
}

/// Whether `error` is, or is caused by, `StorageError::WriteOutcomeUnknown`.
fn outcome_unknown(error: &RuntimeError) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if matches!(
            cause.downcast_ref::<StorageError>(),
            Some(StorageError::WriteOutcomeUnknown { .. })
        ) {
            return true;
        }
        current = cause.source();
    }
    false
}

/// On a read-write binding a create, a live replacement and a resurrection each commit one edge
/// and one event of the matching kind, with the disposition and the preimage. A tombstone without
/// `resurrect` and a missing endpoint change nothing and write no event.
#[tokio::test]
async fn bound_link_commits_one_edge_and_one_event_per_write() {
    let Some(url) = live_url("bound_link_commits_one_edge_and_one_event_per_write") else {
        return;
    };

    run_in_schema(url, "link_unit", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        let (note_b, tombstoned) = (Uuid::new_v4(), Uuid::new_v4());
        let (entity_a, ts) = (seeded.entity_a, seeded.created_at_micros);
        run_setup_sql(
            &url,
            &schema,
            &format!(
                "INSERT INTO \"{schema}\".notes \
                   (id, namespace, kind, status, name, content, key, created_at, updated_at) \
                 VALUES ('{note_b}', 'local', 'observation', 'active', 'Beta note', \
                   'Observed on Beta', 'beta-note', {ts}, {ts}); \
                 INSERT INTO \"{schema}\".graph_edges \
                   (namespace, id, source_id, target_id, relation, weight, created_at, updated_at, \
                    deleted_at) \
                 VALUES ('local', '{tombstoned}', '{note_b}', '{entity_a}', 'annotates', 1.0, \
                   {ts}, {ts}, {ts});"
            ),
        )
        .await;

        // A create.
        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("create link");
        let created =
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates").await;
        assert_eq!(created.len(), 1, "one edge for the create: {created:?}");
        assert!(!created[0].2, "the created edge is live");
        assert_eq!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await,
            created_event()
        );

        // A live replacement.
        let mut replace = link_args(seeded.entity_a, seeded.entity_b, "extends");
        replace["weight"] = json!(0.5);
        registry
            .dispatch("link", replace)
            .await
            .expect("replace link");
        let replaced =
            edges_with_key(&url, &schema, seeded.entity_a, seeded.entity_b, "extends").await;
        assert_eq!(
            replaced.len(),
            1,
            "one edge after the replacement: {replaced:?}"
        );
        assert_eq!(replaced[0].1, 0.5, "the replacement wrote its weight");
        assert!(!replaced[0].2, "the replaced edge is live");
        assert_eq!(
            link_events_between(&url, &schema, seeded.entity_a, seeded.entity_b).await,
            vec![("edge_updated".to_owned(), "updated".to_owned(), true)]
        );

        // A tombstone without `resurrect` is refused and left as it was.
        let refused = registry
            .dispatch("link", link_args(note_b, entity_a, "annotates"))
            .await;
        assert!(
            refused.is_err(),
            "a tombstone without resurrect must refuse: {refused:?}"
        );
        assert_eq!(
            edges_with_key(&url, &schema, note_b, entity_a, "annotates").await,
            vec![(tombstoned.to_string(), 1.0, true)]
        );
        assert!(link_events_between(&url, &schema, note_b, entity_a)
            .await
            .is_empty());

        // With `resurrect` the row comes back live, with its preimage.
        let mut resurrect = link_args(note_b, entity_a, "annotates");
        resurrect["resurrect"] = json!(true);
        registry
            .dispatch("link", resurrect)
            .await
            .expect("resurrect link");
        let restored = edges_with_key(&url, &schema, note_b, entity_a, "annotates").await;
        assert_eq!(
            restored.len(),
            1,
            "one edge after the resurrection: {restored:?}"
        );
        assert!(!restored[0].2, "the resurrected edge is live");
        assert_eq!(
            link_events_between(&url, &schema, note_b, entity_a).await,
            vec![("edge_updated".to_owned(), "resurrected".to_owned(), true)]
        );

        // A missing endpoint changes nothing and writes no event.
        let absent = Uuid::new_v4();
        let missing = registry
            .dispatch("link", link_args(seeded.note_a, absent, "annotates"))
            .await;
        assert!(
            missing.is_err(),
            "a missing endpoint must refuse: {missing:?}"
        );
        assert!(
            edges_with_key(&url, &schema, seeded.note_a, absent, "annotates")
                .await
                .is_empty()
        );
        assert!(link_events_between(&url, &schema, seeded.note_a, absent)
            .await
            .is_empty());
    })
    .await;
}

/// When the event append fails the edge does not survive it: a create leaves no row and a
/// replacement leaves the prior row, both read on a fresh connection. With the fault removed
/// the same link commits.
#[tokio::test]
async fn bound_link_rolls_the_edge_back_when_its_event_append_fails() {
    let Some(url) = live_url("bound_link_rolls_the_edge_back_when_its_event_append_fails") else {
        return;
    };

    run_in_schema(url, "link_append_fault", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        run_setup_sql(
            &url,
            &schema,
            &format!(
                "CREATE FUNCTION \"{schema}\".refuse_link_event() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN \
                   IF NEW.kind IN ('link_created', 'edge_updated') THEN \
                     RAISE EXCEPTION 'injected event append failure'; \
                   END IF; \
                   RETURN NEW; \
                 END $$; \
                 CREATE TRIGGER refuse_link_event BEFORE INSERT ON \"{schema}\".events \
                 FOR EACH ROW EXECUTE FUNCTION \"{schema}\".refuse_link_event();"
            ),
        )
        .await;

        let create = registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        assert!(
            create.is_err(),
            "the create must fail with its append: {create:?}"
        );
        assert!(
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates")
                .await
                .is_empty(),
            "no edge row survives a failed append"
        );

        let mut replace = link_args(seeded.entity_a, seeded.entity_b, "extends");
        replace["weight"] = json!(0.5);
        let replaced = registry.dispatch("link", replace).await;
        assert!(
            replaced.is_err(),
            "the replacement must fail with its append: {replaced:?}"
        );
        assert_eq!(
            edges_with_key(&url, &schema, seeded.entity_a, seeded.entity_b, "extends").await,
            vec![(seeded.edge_ab.to_string(), 0.9, false)],
            "a failed replacement keeps the prior row"
        );
        assert!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b)
                .await
                .is_empty()
        );
        assert!(
            link_events_between(&url, &schema, seeded.entity_a, seeded.entity_b)
                .await
                .is_empty()
        );

        run_setup_sql(
            &url,
            &schema,
            &format!("DROP TRIGGER refuse_link_event ON \"{schema}\".events;"),
        )
        .await;
        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("the same link commits once the fault is gone");
        assert_eq!(
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates")
                .await
                .len(),
            1
        );
        assert_eq!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await,
            created_event()
        );
    })
    .await;
}

/// What a deferred trigger on `graph_edges` does when the link's `COMMIT` runs it.
#[derive(Clone, Copy, Debug)]
enum AtCommit {
    /// Raise an `ERROR` with this SQLSTATE, so the server rolls the transaction back.
    Raise { code: &'static str },
    /// Raise a `WARNING` and let the commit go on.
    Warn,
}

/// Bind, arm a deferred trigger that `COMMIT` runs, link once, and read what landed. After a
/// raised error, drop the trigger and link again: the same link then commits once.
async fn link_with_commit_trigger(test_name: &str, label: &str, at_commit: AtCommit) {
    let Some(url) = live_url(test_name) else {
        return;
    };

    run_in_schema(url, label, false, move |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        let body = match at_commit {
            AtCommit::Raise { code, .. } => {
                format!("RAISE EXCEPTION 'injected commit refusal' USING ERRCODE = '{code}';")
            }
            AtCommit::Warn => "RAISE WARNING 'injected commit warning'; RETURN NULL;".to_owned(),
        };
        run_setup_sql(
            &url,
            &schema,
            &format!(
                "CREATE FUNCTION \"{schema}\".at_commit() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN {body} END $$; \
                 CREATE CONSTRAINT TRIGGER at_commit AFTER INSERT ON \"{schema}\".graph_edges \
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                 EXECUTE FUNCTION \"{schema}\".at_commit();"
            ),
        )
        .await;

        let outcome = registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        let edges =
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates").await;
        let events = link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await;
        let AtCommit::Raise { code } = at_commit else {
            outcome.expect("a COMMIT that warns and then succeeds commits the link");
            assert_eq!(edges.len(), 1, "the commit landed: {edges:?}");
            assert_eq!(events, created_event(), "one event, with the edge");
            return;
        };
        match &outcome {
            Err(error) => assert!(
                outcome_unknown(error),
                "an ERROR {code} reply to COMMIT settles nothing, got {error:?}"
            ),
            Ok(value) => panic!("the refused COMMIT must fail the link, got {value}"),
        }
        assert!(edges.is_empty(), "the commit did not land: {edges:?}");
        assert!(events.is_empty(), "no event without the edge: {events:?}");

        run_setup_sql(
            &url,
            &schema,
            &format!("DROP TRIGGER at_commit ON \"{schema}\".graph_edges;"),
        )
        .await;
        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("the same link commits once the refusal is gone");
        assert_eq!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await,
            created_event()
        );
    })
    .await;
}

/// A `COMMIT` refused by a deferred integrity check (class `23`) settles nothing: the call reports
/// an unknown outcome, though here the server rolled back and neither the edge nor its event is
/// there.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_its_commit_fails_an_integrity_check() {
    link_with_commit_trigger(
        "bound_link_reports_an_unknown_outcome_when_its_commit_fails_an_integrity_check",
        "link_commit_integrity",
        AtCommit::Raise { code: "23514" },
    )
    .await;
}

/// A `COMMIT` refused with a serialization failure (`40001`) settles nothing, though here the
/// server rolled back.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_its_commit_fails_to_serialize() {
    link_with_commit_trigger(
        "bound_link_reports_an_unknown_outcome_when_its_commit_fails_to_serialize",
        "link_commit_serialization",
        AtCommit::Raise { code: "40001" },
    )
    .await;
}

/// A `COMMIT` refused with a detected deadlock (`40P01`) settles nothing, though here the server
/// rolled back.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_its_commit_hits_a_deadlock() {
    link_with_commit_trigger(
        "bound_link_reports_an_unknown_outcome_when_its_commit_hits_a_deadlock",
        "link_commit_deadlock",
        AtCommit::Raise { code: "40P01" },
    )
    .await;
}

/// A `COMMIT` that sends a `WARNING` notice and then succeeds commits the edge and its event.
#[tokio::test]
async fn bound_link_commits_when_its_commit_warns_first() {
    link_with_commit_trigger(
        "bound_link_commits_when_its_commit_warns_first",
        "link_commit_warning",
        AtCommit::Warn,
    )
    .await;
}

/// A read-only binding and a binding whose writer claim is gone refuse `link` and write nothing.
#[tokio::test]
async fn bound_link_refuses_on_a_read_only_binding_and_a_lost_claim() {
    let Some(url) = live_url("bound_link_refuses_on_a_read_only_binding_and_a_lost_claim") else {
        return;
    };

    run_in_schema(url, "link_refusals", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        let reader = runtime_under(data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadOnly),
            )
            .await
            .expect("bind read-only Postgres project");
        let read_only = registry_over(&reader);
        let refused = read_only
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        assert!(
            refused.is_err(),
            "a read-only binding must refuse link: {refused:?}"
        );

        run_setup_sql(
            &url,
            &schema,
            &format!("DELETE FROM \"{schema}\".khive_writer_claim;"),
        )
        .await;
        for attempt in ["first", "second"] {
            let refused = registry
                .dispatch(
                    "link",
                    link_args(seeded.note_a, seeded.entity_b, "annotates"),
                )
                .await;
            assert!(
                refused.is_err(),
                "the {attempt} link after the claim is gone must refuse: {refused:?}"
            );
        }
        assert!(
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates")
                .await
                .is_empty()
        );
        assert!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b)
                .await
                .is_empty()
        );
    })
    .await;
}

/// A second tenant in the same database, holding the same record ids in its own schema, sees
/// nothing of the links written in the first.
#[tokio::test]
async fn bound_link_writes_only_its_own_tenant() {
    let Some(url) = live_url("bound_link_writes_only_its_own_tenant") else {
        return;
    };

    run_in_schema(url, "link_tenant_a", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        let other_schema = fresh_schema("link_tenant_b");
        let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
            .await
            .expect("open and migrate the second tenant");
        seed_rows(&url, &other_schema, &seeded).await;

        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("link in the first tenant");
        let mut replace = link_args(seeded.entity_a, seeded.entity_b, "extends");
        replace["weight"] = json!(0.5);
        registry
            .dispatch("link", replace)
            .await
            .expect("replace in the first tenant");

        let own = link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await;
        let their_new = edges_with_key(
            &url,
            &other_schema,
            seeded.note_a,
            seeded.entity_b,
            "annotates",
        )
        .await;
        let their_seeded = edges_with_key(
            &url,
            &other_schema,
            seeded.entity_a,
            seeded.entity_b,
            "extends",
        )
        .await;
        let mut their_events =
            link_events_between(&url, &other_schema, seeded.note_a, seeded.entity_b).await;
        their_events.extend(
            link_events_between(&url, &other_schema, seeded.entity_a, seeded.entity_b).await,
        );
        drop_schema(&mut other).await;

        assert_eq!(
            own,
            created_event(),
            "the first tenant holds its link event"
        );
        assert!(
            their_new.is_empty(),
            "the second tenant gained an edge: {their_new:?}"
        );
        assert_eq!(
            their_seeded,
            vec![(seeded.edge_ab.to_string(), 0.9, false)],
            "the second tenant's edge changed"
        );
        assert!(
            their_events.is_empty(),
            "the second tenant gained events: {their_events:?}"
        );
    })
    .await;
}

/// Where a relay cuts the `COMMIT` it is armed for.
#[derive(Clone, Copy, Debug)]
enum CommitCut {
    /// The `COMMIT` reaches the server, which commits; its reply never reaches the client.
    AfterTheServerCommits,
    /// The `COMMIT` never reaches the server, which rolls back when the connection closes.
    BeforeTheServerSeesIt,
    /// The `COMMIT` reaches the server, which commits; the client gets a `FATAL` reply in place of
    /// the server's, as when the backend is terminated after its commit record is durable.
    FatalAfterTheServerCommits,
    /// The `COMMIT` reaches the server, which commits; the client gets an `ERROR` reply with a
    /// serialization-failure code in place of the server's, as when an error is raised after the
    /// commit record is durable.
    ErrorAfterTheServerCommits,
}

/// The simple-query message `batch_execute("COMMIT")` sends.
const COMMIT_QUERY: &[u8] = b"Q\0\0\0\x0bCOMMIT\0";
const INSERT_STATEMENT: &[u8] = b"INSERT INTO";

/// A TCP relay in front of the test server. While armed, it cuts the first `COMMIT` sent on a
/// connection that sent an `INSERT` since arming, then closes that connection with no reply that
/// settles the outcome.
struct CommitCutRelay {
    addr: std::net::SocketAddr,
    armed: Arc<AtomicBool>,
    cuts: Arc<AtomicU32>,
}

impl CommitCutRelay {
    async fn start(host: String, port: u16, cut: CommitCut) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the relay");
        let addr = listener.local_addr().expect("relay address");
        let armed = Arc::new(AtomicBool::new(false));
        let cuts = Arc::new(AtomicU32::new(0));
        let (relay_armed, relay_cuts) = (Arc::clone(&armed), Arc::clone(&cuts));
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = TcpStream::connect((host.as_str(), port)).await else {
                    continue;
                };
                tokio::spawn(relay_connection(
                    client,
                    server,
                    cut,
                    Arc::clone(&relay_armed),
                    Arc::clone(&relay_cuts),
                ));
            }
        });
        Self { addr, armed, cuts }
    }
}

/// An error reply with this severity, SQLSTATE and message.
fn error_reply(severity: &str, code: &str, message: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    for (tag, value) in [
        (b'S', severity),
        (b'V', severity),
        (b'C', code),
        (b'M', message),
    ] {
        fields.push(tag);
        fields.extend_from_slice(value.as_bytes());
        fields.push(0);
    }
    fields.push(0);
    let length = u32::try_from(fields.len() + 4).expect("reply length");
    let mut reply = vec![b'E'];
    reply.extend_from_slice(&length.to_be_bytes());
    reply.extend_from_slice(&fields);
    reply
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn relay_connection(
    client: TcpStream,
    server: TcpStream,
    cut: CommitCut,
    armed: Arc<AtomicBool>,
    cuts: Arc<AtomicU32>,
) {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let cutting = Arc::new(AtomicBool::new(false));
    let replied = Arc::new(AtomicBool::new(false));
    let (pump_cutting, pump_replied) = (Arc::clone(&cutting), Arc::clone(&replied));
    let server_pump = tokio::spawn(async move {
        let mut buffer = vec![0_u8; 16 * 1024];
        loop {
            let read = match from_server.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(read) => read,
            };
            if pump_cutting.load(Ordering::SeqCst) {
                // The reply to the cut COMMIT: it never reaches the client. A FATAL or an ERROR
                // cut sends that reply in its place before the connection closes.
                let substitute = match cut {
                    CommitCut::FatalAfterTheServerCommits => Some(error_reply(
                        "FATAL",
                        "57P01",
                        "terminating connection due to administrator command",
                    )),
                    CommitCut::ErrorAfterTheServerCommits => Some(error_reply(
                        "ERROR",
                        "40001",
                        "could not serialize access due to concurrent update",
                    )),
                    CommitCut::AfterTheServerCommits | CommitCut::BeforeTheServerSeesIt => None,
                };
                if let Some(reply) = substitute {
                    let _ = to_client.write_all(&reply).await;
                }
                pump_replied.store(true, Ordering::SeqCst);
                return;
            }
            if to_client.write_all(&buffer[..read]).await.is_err() {
                return;
            }
        }
    });

    let keep = COMMIT_QUERY.len().max(INSERT_STATEMENT.len());
    let mut buffer = vec![0_u8; 16 * 1024];
    let mut tail: Vec<u8> = Vec::new();
    let mut inserted = false;
    loop {
        let read = match from_client.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let chunk = &buffer[..read];
        let mut window = std::mem::take(&mut tail);
        let carried = window.len();
        window.extend_from_slice(chunk);
        if armed.load(Ordering::SeqCst) {
            inserted |= find(&window, INSERT_STATEMENT).is_some();
            if let (true, Some(at)) = (inserted, find(&window, COMMIT_QUERY)) {
                if armed.swap(false, Ordering::SeqCst) {
                    cuts.fetch_add(1, Ordering::SeqCst);
                    cutting.store(true, Ordering::SeqCst);
                    match cut {
                        CommitCut::AfterTheServerCommits
                        | CommitCut::FatalAfterTheServerCommits
                        | CommitCut::ErrorAfterTheServerCommits => {
                            let _ = to_server.write_all(chunk).await;
                            let deadline = Instant::now() + Duration::from_secs(10);
                            while !replied.load(Ordering::SeqCst) && Instant::now() < deadline {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }
                        CommitCut::BeforeTheServerSeesIt => {
                            let ahead = at.saturating_sub(carried);
                            let _ = to_server.write_all(&chunk[..ahead]).await;
                        }
                    }
                    break;
                }
            }
        }
        if to_server.write_all(chunk).await.is_err() {
            break;
        }
        let start = window.len().saturating_sub(keep);
        tail = window[start..].to_vec();
    }
    server_pump.abort();
    let _ = server_pump.await;
}

/// Bind through a relay that cuts the link's `COMMIT`, then read the project on a fresh
/// connection to the server itself.
async fn link_with_commit_cut(test_name: &str, label: &str, cut: CommitCut) {
    let Some(url) = live_url(test_name) else {
        return;
    };
    if !url
        .params()
        .iter()
        .any(|(key, value)| key == "sslmode" && value == "disable")
    {
        eprintln!(
            "skipping {test_name}: the relay reads the wire protocol and needs sslmode=disable"
        );
        return;
    }
    let text = std::env::var("KHIVE_TEST_POSTGRES_URL").expect("the URL live_url read");
    let (host, port) = (url.host().to_owned(), url.port());
    let authority = format!("@{host}:{port}");
    assert!(
        text.contains(&authority),
        "the relay rewrites a URL of the form user@host:port"
    );
    let relay = CommitCutRelay::start(host, port, cut).await;
    let relayed = PostgresUrl::parse(&text.replacen(&authority, &format!("@{}", relay.addr), 1))
        .expect("relay URL");

    run_in_schema(url, label, false, move |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&relayed, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;

        relay.armed.store(true, Ordering::SeqCst);
        let outcome = registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        assert_eq!(
            relay.cuts.load(Ordering::SeqCst),
            1,
            "the relay cut one COMMIT"
        );
        match &outcome {
            Err(error) => assert!(
                outcome_unknown(error),
                "a COMMIT with no reply that settles it is an unknown outcome, got {error:?}"
            ),
            Ok(value) => panic!(
                "a COMMIT with no reply that settles it must not report success, got {value}"
            ),
        }

        // Both rows or neither, and at most one event, since the call did not send the write
        // again.
        let edges =
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates").await;
        let events = link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await;
        match cut {
            CommitCut::AfterTheServerCommits
            | CommitCut::FatalAfterTheServerCommits
            | CommitCut::ErrorAfterTheServerCommits => {
                assert_eq!(edges.len(), 1, "the commit landed: {edges:?}");
                assert_eq!(events, created_event(), "one event, with the edge");
            }
            CommitCut::BeforeTheServerSeesIt => {
                assert!(edges.is_empty(), "the commit did not land: {edges:?}");
                assert!(events.is_empty(), "no event without the edge: {events:?}");
            }
        }
    })
    .await;
}

/// `COMMIT` reaches the server and its reply is lost: the call reports an unknown outcome, and
/// the edge and its event are both there.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_a_landed_commit_loses_its_reply() {
    link_with_commit_cut(
        "bound_link_reports_an_unknown_outcome_when_a_landed_commit_loses_its_reply",
        "link_cut_landed",
        CommitCut::AfterTheServerCommits,
    )
    .await;
}

/// `COMMIT` never reaches the server: the call reports an unknown outcome, and neither the edge
/// nor its event is there.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_its_commit_never_arrives() {
    link_with_commit_cut(
        "bound_link_reports_an_unknown_outcome_when_its_commit_never_arrives",
        "link_cut_lost",
        CommitCut::BeforeTheServerSeesIt,
    )
    .await;
}

/// `COMMIT` lands and the client gets a `FATAL` reply: the call reports an unknown outcome, not a
/// rollback, and the edge and its event are both there.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_a_landed_commit_gets_a_fatal_reply() {
    link_with_commit_cut(
        "bound_link_reports_an_unknown_outcome_when_a_landed_commit_gets_a_fatal_reply",
        "link_cut_fatal",
        CommitCut::FatalAfterTheServerCommits,
    )
    .await;
}

/// `COMMIT` lands and the client gets an `ERROR` reply with a code a pre-commit check also raises:
/// the call reports an unknown outcome, not a rollback, and reading back finds the edge and its
/// event.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_a_landed_commit_gets_an_error_reply() {
    link_with_commit_cut(
        "bound_link_reports_an_unknown_outcome_when_a_landed_commit_gets_an_error_reply",
        "link_cut_error",
        CommitCut::ErrorAfterTheServerCommits,
    )
    .await;
}
