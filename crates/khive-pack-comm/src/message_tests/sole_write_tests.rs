use super::*;
use std::sync::Arc;
use std::time::Duration;

use khive_runtime::{
    runtime_error_value, DomainDisposition, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::BlobStore as _;

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    path: std::path::PathBuf,
    directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("messages.db");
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
                actor_id: Some("actor:sender".into()),
                packs: vec!["kg".into(), "comm".into()],
                ..RuntimeConfig::no_embeddings()
            },
        );
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(crate::CommPack::new(runtime.clone()));
        builder.with_actor_id(Some("actor:sender".into()));
        builder.with_default_namespace("local");
        let registry = builder.build().unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        runtime.notes_async(&token).await.unwrap();
        runtime.attachments().unwrap();
        Self {
            runtime,
            registry,
            path,
            directory,
        }
    }

    fn hold_writer(&self) -> rusqlite::Connection {
        let connection = rusqlite::Connection::open(&self.path).unwrap();
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        connection
    }

    async fn message_count(&self) -> usize {
        let token = self.runtime.authorize(Namespace::local()).unwrap();
        self.runtime
            .list_notes(&token, Some("message"), 100, 0)
            .await
            .unwrap()
            .len()
    }

    async fn refused(&self, args: Value) -> (DomainDisposition, Value) {
        let error = self
            .registry
            .dispatch_with_disposition("comm.send", args, None)
            .await
            .expect_err("external writer must refuse the message transaction");
        let (source, disposition) = error.into_parts();
        assert!(matches!(
            source.refusal_source(),
            RuntimeError::Storage(storage)
                if matches!(storage.without_sqlite_write_stage(), StorageError::WriterTaskBusy { .. })
        ));
        (disposition, runtime_error_value(source, disposition))
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn actor_message_begin_refusal_is_not_committed_and_retry_creates_one_pair() {
    for keyed in [false, true] {
        let fixture = Fixture::new().await;
        let mut args = json!({"to":"actor:recipient", "content":"one atomic message pair"});
        if keyed {
            args["idempotency_key"] = json!("sole-write-refusal");
        }
        let lock = fixture.hold_writer();
        let (disposition, wire) = fixture.refused(args.clone()).await;
        assert_eq!(disposition, DomainDisposition::NotCommitted, "{wire}");
        assert_eq!(wire["domain_disposition"], "not_committed");
        assert_eq!(wire["retryable"], true, "{wire}");
        assert_eq!(fixture.message_count().await, 0);
        lock.execute_batch("ROLLBACK").unwrap();
        let before = fixture
            .runtime
            .backend()
            .pool()
            .writer_acquisition_snapshot();
        fixture.registry.dispatch("comm.send", args).await.unwrap();
        let after = fixture
            .runtime
            .backend()
            .pool()
            .writer_acquisition_snapshot();
        assert_eq!(
            after.writer_task_acquisitions - before.writer_task_acquisitions,
            1
        );
        assert_eq!(fixture.message_count().await, 2);
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn attachment_message_refusal_keeps_unknown_and_does_not_offer_retry() {
    for keyed in [false, true] {
        let fixture = Fixture::new().await;
        let blobs = Arc::new(
            khive_db::stores::blob::FsBlobStore::new(fixture.directory.path().join("blobs"), 0)
                .unwrap(),
        );
        let content_ref = blobs
            .put(b"already stored attachment".to_vec())
            .await
            .unwrap();
        fixture.runtime.install_blob_store(blobs.clone()).unwrap();
        let mut args = json!({
            "to":"actor:recipient", "content":"message with prior attachment object",
            "attachments":[content_ref.to_string()]
        });
        if keyed {
            args["idempotency_key"] = json!("attachment-refusal");
        }
        let lock = fixture.hold_writer();
        let (disposition, wire) = fixture.refused(args).await;
        assert_eq!(disposition, DomainDisposition::Unknown, "{wire}");
        assert_eq!(wire["domain_disposition"], "unknown");
        assert_ne!(
            wire["retryable"], true,
            "earlier effects are not certified: {wire}"
        );
        assert_eq!(fixture.message_count().await, 0);
        assert_eq!(blobs.size(&content_ref).await.unwrap(), Some(25));
        lock.execute_batch("ROLLBACK").unwrap();
    }
}

#[test]
fn sole_message_queue_refusal_changes_only_observed_wire_disposition() {
    // This captured flat mapping has only unescaped single-quoted strings, unsigned
    // integers, and None/True/False. Reject unsupported quoting rather than treating
    // this fixture decoder as a general Python parser.
    fn quoted(token: &str) -> &str {
        let text = token
            .strip_prefix('\'')
            .unwrap()
            .strip_suffix('\'')
            .unwrap();
        assert!(!text.contains(['\'', '\\', ',']));
        text
    }

    fn scalar(token: &str) -> Value {
        match token {
            "None" => Value::Null,
            "True" => Value::Bool(true),
            "False" => Value::Bool(false),
            text if text.starts_with('\'') => Value::String(quoted(text).to_owned()),
            number => {
                assert!(!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()));
                json!(number.parse::<u64>().unwrap())
            }
        }
    }

    assert_eq!(scalar("False"), json!(false));
    assert_eq!(scalar("'True'"), json!("True"));
    assert_eq!(scalar("'None'"), json!("None"));
    let captured: String =
        serde_json::from_str(include_str!("fixtures/writer-queue-refusal.txt")).unwrap();
    let mapping = captured
        .strip_prefix("driver-level exception: VerbFailure(\"Verb comm.send failed: {")
        .unwrap()
        .strip_suffix("}\")")
        .unwrap();
    let mut fields = serde_json::Map::new();
    for entry in mapping.split(", ") {
        let (key, value) = entry.split_once(": ").unwrap();
        assert!(fields
            .insert(quoted(key).to_owned(), scalar(value))
            .is_none());
    }
    let mut expected = Value::Object(fields);
    let canonical: Value =
        serde_json::from_str(include_str!("fixtures/writer-queue-refusal.json")).unwrap();
    assert_eq!(
        expected, canonical,
        "the captured text governs the JSON fixture"
    );
    assert_eq!(expected["domain_disposition"], "unknown");
    expected["domain_disposition"] = json!("not_committed");
    let error = message_write_failure(
        Uuid::new_v4(),
        RequestedWritePhase::SoleAtomicWrite,
        StorageError::WriteQueueFull { timeout_ms: 250 }.into(),
    );
    assert_eq!(
        runtime_error_value(error, DomainDisposition::Unknown),
        expected,
        "all observed error fields, including nullable capability and operation, survive"
    );
}

#[test]
fn message_write_proof_preserves_typed_settlement_and_outbound_probe() {
    for sole_write in [false, true] {
        let phase = if sole_write {
            RequestedWritePhase::SoleAtomicWrite
        } else {
            RequestedWritePhase::Unproven
        };
        for state in [
            WriterTaskRequestState::NotStarted,
            WriterTaskRequestState::TransactionRolledBack,
        ] {
            let error = message_write_failure(
                Uuid::new_v4(),
                phase,
                StorageError::writer_task_terminated(state).into(),
            );
            assert_eq!(
                error.batch_write_disposition(),
                sole_write.then_some(DomainDisposition::NotCommitted)
            );
            assert_eq!(
                error.writer_task_failure_context().unwrap().request_state,
                state
            );
        }
        let outbound = Uuid::new_v4();
        let error = message_write_failure(
            outbound,
            phase,
            StorageError::WriteOutcomeUnknown {
                source: Box::new(std::io::Error::other("lost commit acknowledgement")),
            }
            .into(),
        );
        let wire = runtime_error_value(error, DomainDisposition::Unknown);
        assert_eq!(wire["domain_disposition"], "unknown");
        assert_ne!(wire["retryable"], true);
        assert!(wire.to_string().contains(&outbound.to_string()));
        assert!(wire["message"].as_str().unwrap().contains("comm.delivered"));
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn node_and_reply_pairs_preserve_their_distinct_refusal_contracts() {
    for (verb, recipient, marked, retryable) in [
        ("comm.send", "KHIVE1:fixture", true, false),
        ("comm.reply", "actor:recipient", false, true),
    ] {
        let fixture = Fixture::new().await;
        let token = fixture.runtime.authorize(Namespace::local()).unwrap();
        let lock = fixture.hold_writer();
        // A recovery call can omit its inline transport after sealing earlier.
        let result = dual_write_message_with_transport(
            &fixture.runtime,
            &token,
            verb,
            "local",
            "local",
            None,
            "node message pair",
            None,
            "2001-01-01T00:00:00Z",
            None,
            Some("actor:sender"),
            Some(recipient),
            None,
            None,
            None,
            &[],
            None,
            None,
        )
        .await;
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("the locked writer must refuse the node pair"),
        };
        assert!(matches!(
            error.refusal_source(),
            RuntimeError::Storage(storage)
                if matches!(storage.without_sqlite_write_stage(), StorageError::WriterTaskBusy { .. })
        ));
        assert_eq!(
            error.batch_write_disposition(),
            marked.then_some(DomainDisposition::Unknown)
        );
        let wire = runtime_error_value(error, DomainDisposition::Unknown);
        assert_eq!(wire["domain_disposition"], "unknown");
        assert_eq!(wire["retryable"], retryable);
        assert_eq!(fixture.message_count().await, 0);
        lock.execute_batch("ROLLBACK").unwrap();
    }
}

#[test]
fn message_write_phase_uses_the_actual_send_inputs() {
    use RequestedWritePhase::{AfterPossibleWrite, SoleAtomicWrite, Unproven};

    let attachments = [khive_storage::NewAttachment {
        role: "document".into(),
        content_ref: khive_storage::ContentRef::from_hex("a".repeat(64)).unwrap(),
        media_type: None,
        size_bytes: None,
    }];
    let captured: Value =
        serde_json::from_str(include_str!("fixtures/writer-queue-refusal.json")).unwrap();
    for (verb, from, to, attached, expected_phase) in [
        (
            "comm.send",
            Some("sender"),
            Some("recipient"),
            false,
            SoleAtomicWrite,
        ),
        ("comm.send", None, Some("recipient"), false, Unproven),
        ("comm.send", Some("sender"), None, false, Unproven),
        ("comm.send", None, None, false, Unproven),
        (
            "comm.send",
            Some("sender"),
            Some("recipient"),
            true,
            AfterPossibleWrite,
        ),
        (
            "comm.send",
            Some("sender"),
            Some("KHIVE1:fixture"),
            false,
            AfterPossibleWrite,
        ),
        (
            "comm.send",
            Some("sender"),
            Some(" KHIVE1:fixture "),
            false,
            AfterPossibleWrite,
        ),
        (
            "comm.reply",
            Some("sender"),
            Some("recipient"),
            false,
            Unproven,
        ),
        (
            "comm.reply",
            Some("sender"),
            Some("KHIVE1:fixture"),
            true,
            Unproven,
        ),
    ] {
        let phase = message_write_phase(
            verb,
            from,
            to,
            if attached { &attachments } else { &[] },
            None,
        );
        assert_eq!(phase, expected_phase, "{verb} {from:?} {to:?} {attached}");
        let mut expected = captured.clone();
        match expected_phase {
            Unproven => {}
            SoleAtomicWrite => expected["domain_disposition"] = json!("not_committed"),
            AfterPossibleWrite => expected["retryable"] = json!(false),
        }
        let error = message_write_failure(
            Uuid::new_v4(),
            phase,
            StorageError::WriteQueueFull { timeout_ms: 250 }.into(),
        );
        assert_eq!(
            runtime_error_value(error, DomainDisposition::Unknown),
            expected
        );
    }
}
