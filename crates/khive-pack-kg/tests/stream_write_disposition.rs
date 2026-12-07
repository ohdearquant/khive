//! Whole-call evidence only for stream paths with one domain transaction.
use std::sync::Arc;
use std::time::Duration;

use khive_pack_kg::KgPack;
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, Namespace, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::StorageError;
use serde_json::{json, Value};

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    path: std::path::PathBuf,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("streams.db");
        let backend = khive_db::StorageBackend::sqlite_for_test_with_journal_mode_in(
            &path,
            true,
            Duration::from_millis(10),
            directory.path().join("leases"),
        )
        .unwrap();
        backend.prepare_core_schema().unwrap();
        let runtime = KhiveRuntime::from_backend(
            Arc::new(backend),
            RuntimeConfig {
                db_path: None,
                events_split: None,
                actor_id: Some("actor:stream-test".into()),
                packs: vec!["kg".into(), "gtd".into()],
                ..RuntimeConfig::no_embeddings()
            },
        );
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(runtime.clone()));
        builder.register(khive_pack_gtd::GtdPack::new(runtime.clone()));
        builder.with_actor_id(Some("actor:stream-test".into()));
        builder.with_default_namespace("local");
        let registry = builder.build().unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        runtime.notes_async(&token).await.unwrap();
        Self {
            runtime,
            registry,
            path,
            _directory: directory,
        }
    }

    fn hold_writer(&self) -> rusqlite::Connection {
        let connection = rusqlite::Connection::open(&self.path).unwrap();
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        connection
    }

    async fn notes(&self) -> usize {
        let token = self.runtime.authorize(Namespace::local()).unwrap();
        self.runtime
            .list_notes(&token, None, 100, 0)
            .await
            .unwrap()
            .len()
    }

    async fn refused(&self, verb: &str, args: Value, expected: DomainDisposition) {
        let error = self
            .registry
            .dispatch_with_disposition(verb, args, None)
            .await
            .unwrap_err();
        let (source, disposition) = error.into_parts();
        assert!(
            matches!(source.refusal_source(), RuntimeError::Storage(storage)
            if matches!(storage.without_sqlite_write_stage(), StorageError::WriterTaskBusy { .. })),
            "{source:?}"
        );
        assert_eq!(disposition, expected, "{source:?}");
        let wire = runtime_error_value(source, disposition);
        if expected == DomainDisposition::NotCommitted {
            assert_eq!(wire["domain_disposition"], "not_committed");
            assert_eq!(wire["retryable"], true, "{wire}");
        } else {
            assert_eq!(wire["domain_disposition"], "unknown");
            // Preserve the source's retry hint; it is not whole-call proof.
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn sole_append_refusal_and_retry_have_one_domain_transaction() {
    for explicit_false in [false, true] {
        let fixture = Fixture::new().await;
        let mut args = json!({"stream":"single", "record":{"marker":"one"}});
        if explicit_false {
            args["embed"] = json!(false);
        }
        let lock = fixture.hold_writer();
        fixture
            .refused(
                "stream.append",
                args.clone(),
                DomainDisposition::NotCommitted,
            )
            .await;
        assert_eq!(fixture.notes().await, 0);
        lock.execute_batch("ROLLBACK").unwrap();
        let before = fixture
            .runtime
            .backend()
            .pool()
            .writer_acquisition_snapshot();
        let reply = fixture
            .registry
            .dispatch("stream.append", args)
            .await
            .unwrap();
        let after = fixture
            .runtime
            .backend()
            .pool()
            .writer_acquisition_snapshot();
        assert_eq!(
            after.writer_task_acquisitions - before.writer_task_acquisitions,
            1
        );
        assert_eq!(reply["seq"], 1);
        assert_eq!(fixture.notes().await, 1);
        let page = fixture
            .registry
            .dispatch("stream.read", json!({"stream":"single"}))
            .await
            .unwrap();
        assert_eq!(page["head_seq"], 1);
        assert_eq!(page["entries"][0]["id"], reply["id"]);
        assert_eq!(page["entries"][0]["record"], json!({"marker":"one"}));
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn atomic_append_batch_refusal_and_retry_have_one_domain_transaction() {
    for explicit_false in [false, true] {
        let fixture = Fixture::new().await;
        let ops: Vec<_> = (0..100)
            .map(|index| {
                let mut member = json!({"op":"append", "stream":"batch", "record":{"index":index}});
                if explicit_false {
                    member["embed"] = json!(false);
                }
                member
            })
            .collect();
        let args = json!({"ops":ops, "atomic":true});
        let lock = fixture.hold_writer();
        fixture
            .refused(
                "stream.batch",
                args.clone(),
                DomainDisposition::NotCommitted,
            )
            .await;
        assert_eq!(fixture.notes().await, 0);
        lock.execute_batch("ROLLBACK").unwrap();
        let before = fixture
            .runtime
            .backend()
            .pool()
            .writer_acquisition_snapshot();
        let reply = fixture
            .registry
            .dispatch("stream.batch", args)
            .await
            .unwrap();
        let after = fixture
            .runtime
            .backend()
            .pool()
            .writer_acquisition_snapshot();
        assert_eq!(
            after.writer_task_acquisitions - before.writer_task_acquisitions,
            1
        );
        assert_eq!(reply["results"].as_array().unwrap().len(), 100);
        assert_eq!(reply["results"][0]["seq"], 1);
        assert_eq!(reply["results"][99]["seq"], 100);
        assert_eq!(fixture.notes().await, 100);
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn excluded_stream_paths_keep_unknown_admission_errors() {
    for (verb, args) in [
        (
            "stream.append",
            json!({"stream":"excluded", "record":{}, "embed":true}),
        ),
        (
            "stream.append",
            json!({"stream":"excluded", "record":{"title":"task"}, "note_kind":"task", "embed":false}),
        ),
        (
            "stream.batch",
            json!({"atomic":false, "ops":[{"op":"append", "stream":"excluded", "record":{}}]}),
        ),
        (
            "stream.batch",
            json!({"atomic":true, "ops":[{"op":"append", "stream":"excluded", "record":{}, "embed":true}]}),
        ),
        (
            "stream.batch",
            json!({"atomic":true, "ops":[{"op":"append", "stream":"excluded", "record":{}}, {"op":"write", "key":"excluded/key", "kind":"observation", "doc":{}, "embed":false}]}),
        ),
    ] {
        let fixture = Fixture::new().await;
        let lock = fixture.hold_writer();
        fixture
            .refused(verb, args, DomainDisposition::Unknown)
            .await;
        assert_eq!(fixture.notes().await, 0);
        lock.execute_batch("ROLLBACK").unwrap();
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn non_atomic_batch_retains_a_committed_member_before_a_later_refusal() {
    let fixture = Fixture::new().await;
    let reply = fixture
        .registry
        .dispatch(
            "stream.batch",
            json!({"atomic":false, "ops":[
                {"op":"append", "stream":"partial", "record":{"kept":true}},
                {"op":"append", "stream":"partial", "record":{"kept":false}, "expected_seq":1}
            ]}),
        )
        .await
        .unwrap();
    assert_eq!(reply["results"][0]["seq"], 1);
    assert_eq!(reply["results"][1]["details"]["reason"], "seq_conflict");
    assert_eq!(fixture.notes().await, 1);
    let page = fixture
        .registry
        .dispatch("stream.read", json!({"stream":"partial"}))
        .await
        .unwrap();
    assert_eq!(page["head_seq"], 1);
    assert_eq!(page["entries"][0]["record"], json!({"kept":true}));
}
