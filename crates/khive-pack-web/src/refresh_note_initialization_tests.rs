use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_runtime::{KhiveRuntime, Namespace, NamespaceToken, RuntimeConfig};
use khive_storage::{Edge, EdgeRelation, Entity};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::{json, Value};
use uuid::Uuid;

use super::latest_receipt;
use crate::receipt::{capture_for_body, RECEIPT_PROVENANCE_VALUE, RECEIPT_TAG};

#[derive(Clone, Copy, Debug)]
enum Read {
    Latest,
    CaptureLatest,
    CaptureHint,
}

const BODY: &str = "blake3:0000000000000000000000000000000000000000000000000000000000000000";

async fn legacy_receipts(
    backend: &StorageBackend,
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    read: Read,
) -> (Entity, Uuid, Value, Uuid, usize) {
    backend.prepare_serving_store_schemas().unwrap();
    let receipt_id = Uuid::from_u128(2);
    let mut entity = Entity::new("work", "document", "Receipt body");
    entity.id = Uuid::from_u128(1);
    entity.properties = Some(json!({"capture_receipt_id":receipt_id.to_string()}));
    runtime
        .entities(token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();
    let request = json!({"body_entity_id":entity.id.to_string(), "content_ref":BODY});
    let mut receipts = vec![
        ("work", receipt_id, 10_i64, request.clone()),
        ("other", Uuid::from_u128(4), 30, request.clone()),
    ];
    let latest = if matches!(read, Read::CaptureHint) {
        let newer = Uuid::from_u128(3);
        receipts.push((
            "work",
            newer,
            20,
            json!({"body_entity_id":entity.id.to_string(), "content_ref":"another body"}),
        ));
        newer
    } else {
        receipt_id
    };
    backend.pool().try_writer().unwrap().autocommit_sqlite(|conn| {
        for (namespace, id, created, request) in &receipts {
            let properties = json!({
                "tags":[RECEIPT_TAG], "khive:web_receipt":RECEIPT_PROVENANCE_VALUE,
                "request":request
            });
            conn.execute(
                concat!(
                    "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at) ",
                    "VALUES (?1,?2,'observation','legacy capture',?3,?4,?4)"
                ),
                rusqlite::params![id.to_string(), namespace, properties.to_string(), created],
            )?;
            conn.execute("DELETE FROM notes_seq WHERE note_id=?1", [id.to_string()])?;
        }
        Ok(())
    }).unwrap();
    for (namespace, id, _, _) in &receipts {
        let scoped = runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let now = chrono::Utc::now();
        runtime
            .graph(&scoped)
            .unwrap()
            .upsert_edge(Edge {
                id: Uuid::new_v4().into(),
                namespace: (*namespace).into(),
                source_id: *id,
                target_id: entity.id,
                relation: EdgeRelation::Annotates,
                weight: 1.0,
                created_at: now,
                updated_at: now,
                deleted_at: None,
                metadata: None,
                target_backend: None,
            })
            .await
            .unwrap();
    }
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    (entity, receipt_id, request, latest, receipts.len())
}

fn observe_repairs(backend: &StorageBackend) -> Arc<AtomicUsize> {
    let inserts = Arc::new(AtomicUsize::new(0));
    let observed = inserts.clone();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            conn.test_authorizer(Some(move |context: AuthContext<'_>| {
                if matches!(
                    context.action,
                    AuthAction::Insert {
                        table_name: "notes_seq"
                    }
                ) {
                    observed.fetch_add(1, Ordering::Release);
                }
                Authorization::Allow
            }))
        })
        .unwrap();
    inserts
}

#[tokio::test(flavor = "current_thread")]
async fn cold_receipt_reads_leave_the_worker_responsive_and_preserve_capture_selection() {
    for read in [Read::Latest, Read::CaptureLatest, Read::CaptureHint] {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("web.db");
        let backend = Arc::new(
            StorageBackend::sqlite_for_test_with_journal_mode_in(
                &database,
                true,
                Duration::from_secs(2),
                directory.path().join("locks"),
            )
            .unwrap(),
        );
        let runtime = KhiveRuntime::from_backend(backend.clone(), RuntimeConfig::no_embeddings());
        let token = runtime
            .authorize(Namespace::parse("work").unwrap())
            .unwrap();
        let (entity, receipt_id, request, latest, count) =
            legacy_receipts(&backend, &runtime, &token, read).await;
        assert_eq!(
            runtime
                .latest_annotating_note_with_property(
                    &token,
                    entity.id,
                    "observation",
                    RECEIPT_TAG,
                    crate::receipt::RECEIPT_PROVENANCE_KEY,
                    RECEIPT_PROVENANCE_VALUE,
                )
                .await
                .unwrap(),
            Some(latest)
        );
        assert_eq!(
            backend.notes_seq_repair_run_count(),
            0,
            "selection does not warm note hydration"
        );
        let inserts = observe_repairs(&backend);
        let outside = rusqlite::Connection::open(&database).unwrap();
        outside.execute_batch("BEGIN IMMEDIATE").unwrap();
        let reader = runtime.clone();
        let reader_token = token.clone();
        let document = entity.clone();
        let pending = tokio::spawn(async move {
            match read {
                Read::Latest => latest_receipt(&reader, &reader_token, document.id)
                    .await
                    .map(|id| id.map(|id| (id, Value::Null))),
                Read::CaptureLatest | Read::CaptureHint => {
                    capture_for_body(&reader, &reader_token, &document, BODY).await
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while inserts.load(Ordering::Acquire) == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("actual note hydration reaches the repair INSERT");
        assert!(
            !pending.is_finished(),
            "external writer must still block {read:?}"
        );
        let mut heartbeat = tokio::time::interval(Duration::from_millis(20));
        heartbeat.tick().await;
        for _ in 0..4 {
            heartbeat.tick().await;
            assert!(
                !pending.is_finished(),
                "same-worker timer ran before repair completion: {read:?}"
            );
            assert!(!outside.is_autocommit());
            assert_eq!(backend.notes_seq_repair_run_count(), 0);
        }
        outside.execute_batch("ROLLBACK").unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let expected = match read {
            Read::Latest => Some((receipt_id, Value::Null)),
            Read::CaptureLatest | Read::CaptureHint => Some((receipt_id, request.clone())),
        };
        assert_eq!(result, expected, "{read:?}");
        assert_eq!(
            latest_receipt(&runtime, &token, entity.id).await.unwrap(),
            Some(latest)
        );
        assert_eq!(
            capture_for_body(&runtime, &token, &entity, BODY)
                .await
                .unwrap(),
            Some((receipt_id, request))
        );
        assert_eq!(inserts.load(Ordering::Acquire), 1);
        assert_eq!(backend.notes_seq_repair_run_count(), 1);
        let ledger_rows: i64 = outside
            .query_row("SELECT count(*) FROM notes_seq", [], |row| row.get(0))
            .unwrap();
        assert_eq!(usize::try_from(ledger_rows).unwrap(), count);
    }
}
