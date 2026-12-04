//! ADR-191 A1.2/A1.3: routed records and their main-backend body roots.
//! The registry uses the production multi-backend factory composition seam.

use khive_db::{stores::blob::FsBlobStore, StorageBackend};
use khive_pack_kg::KgPack;
use khive_pack_web::WebPack;
use khive_runtime::engine_config::WebSectionConfig;
use khive_runtime::{
    BackendId, KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{
    EdgeFilter, Entity, EntityFilter, EventFilter, PageRequest, TextFilter, TextQueryMode,
    TextSearchRequest,
};
use khive_types::{EventKind, Namespace};
use serde_json::json;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, OnceLock},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

// The backend-routing suite exhausts the measured 256-fd test host only when fixtures overlap.
#[cfg(unix)]
const LOW_NOFILE_CEILING: u64 = 256;
const HIGH_NOFILE_FIXTURES: usize = 16;
static FIXTURE_PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();

#[cfg(unix)]
fn fixture_budget(soft_nofile: u64) -> usize {
    if soft_nofile <= LOW_NOFILE_CEILING {
        1
    } else {
        HIGH_NOFILE_FIXTURES
    }
}

#[cfg(unix)]
#[test]
fn fixture_budget_serializes_at_the_measured_nofile_limit() {
    assert_eq!(fixture_budget(256), 1);
    assert_eq!(fixture_budget(257), HIGH_NOFILE_FIXTURES);
}

fn fixture_limit() -> usize {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return 1;
        }
        fixture_budget(limit.rlim_cur)
    }
    #[cfg(not(unix))]
    {
        HIGH_NOFILE_FIXTURES
    }
}

fn config(root: &Path, backend: &str) -> RuntimeConfig {
    RuntimeConfig {
        db_path: None,
        actor_id: None,
        backend_id: BackendId::parse(backend).unwrap(),
        web: WebSectionConfig {
            read_roots: vec![root.canonicalize().unwrap().to_string_lossy().into_owned()],
            ..Default::default()
        },
        ..RuntimeConfig::no_embeddings()
    }
}

fn migrated_backend(path: &Path) -> Arc<StorageBackend> {
    let backend = StorageBackend::sqlite_for_test(path).unwrap();
    assert_eq!(backend.pool().max_readers(), 2);
    backend.pool().run_migrations().unwrap();
    Arc::new(backend)
}

fn registry(main: &KhiveRuntime, routed: &KhiveRuntime) -> VerbRegistry {
    let _linked_packs = (KgPack::new(main.clone()), WebPack::new(routed.clone()));
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs_with_runtimes(
        &["kg".into(), "web".into()],
        &HashMap::from([("web".into(), routed.clone())]),
        main,
        &mut builder,
    )
    .unwrap();
    let registry = builder.build().unwrap();
    main.install_edge_rules(registry.all_edge_rules());
    routed.install_edge_rules(registry.all_edge_rules());
    registry
}

struct Fixture {
    _dir: tempfile::TempDir,
    tree: std::path::PathBuf,
    main_backend: Arc<StorageBackend>,
    routed_backend: Arc<StorageBackend>,
    main: KhiveRuntime,
    routed: KhiveRuntime,
    registry: VerbRegistry,
    // Rust drops fields in declaration order; release this after the file-backed stores.
    _permit: OwnedSemaphorePermit,
}

impl Fixture {
    async fn new() -> Self {
        let permits = FIXTURE_PERMITS
            .get_or_init(|| Arc::new(Semaphore::new(fixture_limit())))
            .clone();
        let permit = permits.acquire_owned().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().canonicalize().unwrap().join("served");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(
            tree.join("index.html"),
            b"<html><body>routed page</body></html>",
        )
        .unwrap();
        std::fs::write(tree.join("data.json"), b"{\"routed\":true}").unwrap();
        let main_path = dir.path().join("main.db");
        let routed_path = dir.path().join("web.db");
        let main_backend = migrated_backend(&main_path);
        let main = KhiveRuntime::from_backend(main_backend.clone(), config(&tree, "main"));
        let routed_backend = migrated_backend(&routed_path);
        let routed = KhiveRuntime::from_backend(routed_backend.clone(), config(&tree, "web-map"))
            .with_core_backend(main_backend.clone());
        let store = Arc::new(FsBlobStore::new(dir.path().join("blobs"), 0).unwrap());
        main.install_blob_store(store.clone()).unwrap();
        routed.install_blob_store(store).unwrap();
        let registry = registry(&main, &routed);
        Self {
            _dir: dir,
            tree,
            main_backend,
            routed_backend,
            main,
            routed,
            registry,
            _permit: permit,
        }
    }

    async fn ingest(&self) {
        self.registry
            .dispatch(
                "web.ingest",
                json!({
                    "source": self.tree.to_string_lossy(),
                    "origin": "https://routed.example.test",
                }),
            )
            .await
            .unwrap();
    }
}

async fn entities(runtime: &KhiveRuntime) -> Vec<Entity> {
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime
        .entities(&token)
        .unwrap()
        .query_entities(
            "local",
            EntityFilter::default(),
            PageRequest {
                offset: 0,
                limit: 1_000,
            },
        )
        .await
        .unwrap()
        .items
}

async fn fetched_entities(runtime: &KhiveRuntime) -> Vec<Entity> {
    entities(runtime)
        .await
        .into_iter()
        .filter(|entity| {
            entity
                .properties
                .as_ref()
                .and_then(|properties| properties.get("blob_ref"))
                .is_some_and(|reference| reference.is_string())
        })
        .collect()
}

// Must fail if the core pointer is absent, roots move to web, or records move to main.
#[tokio::test]
async fn a9_web_pack_scoped_backend_routes_records_and_attachments() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    assert_ne!(fixture.main.backend_id(), fixture.routed.backend_id());
    assert_eq!(
        fixture.routed.core().backend_id(),
        fixture.main.backend_id()
    );
    let records = entities(&fixture.routed).await;
    assert!(!records.is_empty());
    assert!(entities(&fixture.main).await.is_empty());
    let token = fixture.main.authorize(Namespace::local()).unwrap();
    let notes = fixture
        .routed
        .notes(&token)
        .unwrap()
        .query_notes(
            "local",
            None,
            PageRequest {
                offset: 0,
                limit: 1_000,
            },
        )
        .await
        .unwrap()
        .items;
    assert!(!notes.is_empty());
    assert_eq!(
        fixture
            .main
            .notes(&token)
            .unwrap()
            .count_notes("local", None)
            .await
            .unwrap(),
        0
    );
    assert!(
        fixture
            .routed
            .graph(&token)
            .unwrap()
            .count_edges(EdgeFilter::default())
            .await
            .unwrap()
            > 0
    );
    assert_eq!(
        fixture
            .main
            .graph(&token)
            .unwrap()
            .count_edges(EdgeFilter::default())
            .await
            .unwrap(),
        0
    );
    let main_attachments = fixture.main.attachments().unwrap();
    let web_attachments = fixture.routed.backend().attachments().unwrap();
    let mut rooted = 0;
    let mut selected = 0;
    for entity in records {
        let roots = main_attachments.list_attachments(entity.id).await.unwrap();
        assert!(web_attachments
            .list_attachments(entity.id)
            .await
            .unwrap()
            .is_empty());
        if let Some(reference) = entity
            .properties
            .as_ref()
            .and_then(|p| p["blob_ref"].as_str())
        {
            assert_eq!(roots.len(), 1);
            assert_eq!(roots[0].role, "content");
            assert_eq!(roots[0].content_ref.as_str(), reference);
            rooted += 1;
            if entity
                .properties
                .as_ref()
                .and_then(|properties| properties.get("url"))
                .is_some()
            {
                let properties = entity.properties.as_ref().unwrap();
                assert_eq!(properties["request_headers"], json!({}));
                assert_eq!(properties["vary"], json!([]));
                assert!(
                    entity.content_ref.is_none(),
                    "the routed graph has no local content attachment projection"
                );
                selected += 1;
            }
        } else {
            assert!(roots.is_empty());
        }
    }
    assert!(rooted >= 2, "page and resource each root their body");
    assert_eq!(selected, 2, "both disk documents persist selection context");
    let mut rooted_extractions = 0;
    for note in notes {
        let roots = main_attachments.list_attachments(note.id).await.unwrap();
        let is_extraction = note
            .properties
            .as_ref()
            .and_then(|properties| properties.get("tags"))
            .and_then(|tags| tags.as_array())
            .is_some_and(|tags| {
                tags.iter()
                    .any(|tag| tag.as_str() == Some("web.extraction"))
            });
        if is_extraction {
            assert_eq!(roots.len(), 1, "extraction receipt roots its input body");
            assert_eq!(roots[0].role, "source");
            assert_eq!(
                roots[0].content_ref.as_str(),
                note.properties.as_ref().unwrap()["request"]["source_content_ref"]
                    .as_str()
                    .unwrap()
            );
            rooted_extractions += 1;
        } else {
            assert!(roots.is_empty(), "capture receipt has no attachment");
        }
        assert!(web_attachments
            .list_attachments(note.id)
            .await
            .unwrap()
            .is_empty());
    }
    assert!(rooted_extractions > 0, "ingest ran applicable extraction");
}

// The web graph backend has no projection of the canonical main attachment;
// restoring the old graph-projected source check must make this test fail.
#[tokio::test]
async fn routed_extract_reads_canonical_main_content_root_without_graph_projection() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let page = fetched_entities(&fixture.routed)
        .await
        .into_iter()
        .find(|entity| entity.entity_type.as_deref() == Some("page"))
        .expect("ingest creates a fetched page");
    let source_ref = page.properties.as_ref().unwrap()["blob_ref"]
        .as_str()
        .unwrap();
    assert!(
        page.content_ref.is_none(),
        "routed entity lookup cannot project the main backend's attachment"
    );
    let main_root = fixture
        .main
        .attachments()
        .unwrap()
        .get_attachment(page.id, "content")
        .await
        .unwrap()
        .expect("canonical main owns the source body");
    assert_eq!(main_root.content_ref.as_str(), source_ref);
    assert!(fixture
        .routed
        .backend()
        .attachments()
        .unwrap()
        .get_attachment(page.id, "content")
        .await
        .unwrap()
        .is_none());
    let capture_id = uuid::Uuid::parse_str(
        page.properties.as_ref().unwrap()["capture_receipt_id"]
            .as_str()
            .expect("routed ingest binds its body-owning capture receipt"),
    )
    .unwrap();
    let token = fixture.routed.authorize(Namespace::local()).unwrap();
    let capture = fixture
        .routed
        .notes(&token)
        .unwrap()
        .get_note(capture_id)
        .await
        .unwrap()
        .expect("capture receipt stays in the routed graph backend");
    let capture_request = &capture.properties.as_ref().unwrap()["request"];
    assert_eq!(capture_request["body_entity_id"], page.id.to_string());
    assert_eq!(capture_request["content_ref"], source_ref);

    let reply = fixture
        .registry
        .dispatch("web.extract", json!({ "id": page.id, "kinds": ["text"] }))
        .await
        .expect("routed extraction must verify the canonical main attachment");
    assert_eq!(reply["status"], "complete");
    assert!(reply["result"]["text"]["id"].as_str().is_some());
    let receipt_id = uuid::Uuid::parse_str(reply["receipt_id"].as_str().unwrap()).unwrap();
    let source_root = fixture
        .main
        .attachments()
        .unwrap()
        .get_attachment(receipt_id, "source")
        .await
        .unwrap()
        .expect("extraction note roots the verified source body");
    assert_eq!(source_root.content_ref.as_str(), source_ref);
}

// Must fail if web.extract leaves the derived body unrooted, roots it in the
// routed database, or creates a second root when extraction is retried.
#[tokio::test]
async fn routed_extract_roots_derived_text_in_main_backend_once() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let page = fetched_entities(&fixture.routed)
        .await
        .into_iter()
        .find(|entity| entity.entity_type.as_deref() == Some("page"))
        .expect("ingest creates a fetched page");
    let token = fixture.main.authorize(Namespace::local()).unwrap();

    for _ in 0..2 {
        let reply = fixture
            .registry
            .dispatch("web.extract", json!({ "id": page.id, "kinds": ["text"] }))
            .await
            .expect("extract routed page text");
        let text_id = uuid::Uuid::parse_str(reply["result"]["text"]["id"].as_str().unwrap())
            .expect("derived text id");
        let derived = fixture
            .routed
            .entities(&token)
            .unwrap()
            .get_entity(text_id)
            .await
            .unwrap()
            .expect("derived text resource stays in web backend");
        assert_eq!(derived.entity_type.as_deref(), Some("resource"));
        assert!(fixture
            .main
            .entities(&token)
            .unwrap()
            .get_entity(text_id)
            .await
            .unwrap()
            .is_none());

        let roots = fixture
            .main
            .attachments()
            .unwrap()
            .list_attachments(text_id)
            .await
            .unwrap();
        assert_eq!(roots.len(), 1, "derived text has one durable root");
        assert_eq!(roots[0].role, "content");
        assert_eq!(roots[0].media_type.as_deref(), Some("text/plain"));
        assert_eq!(
            roots[0].content_ref.as_str(),
            derived.properties.as_ref().unwrap()["blob_ref"]
                .as_str()
                .unwrap()
        );
        assert!(fixture
            .routed
            .backend()
            .attachments()
            .unwrap()
            .list_attachments(text_id)
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn a9_control_web_pack_without_binding_writes_to_default_backend() {
    let fixture = Fixture::new().await;
    let shared = &fixture.main;
    let registry = registry(shared, shared);
    registry
        .dispatch(
            "web.ingest",
            json!({
                "source": fixture.tree.to_string_lossy(),
                "origin": "https://default.example.test",
            }),
        )
        .await
        .unwrap();
    let fetched = fetched_entities(shared).await;
    assert!(!fetched.is_empty());
    for entity in fetched {
        assert_eq!(
            shared
                .attachments()
                .unwrap()
                .list_attachments(entity.id)
                .await
                .unwrap()
                .len(),
            1
        );
        registry
            .dispatch("delete", json!({ "id": entity.id, "hard": true }))
            .await
            .unwrap();
        assert!(shared
            .attachments()
            .unwrap()
            .list_attachments(entity.id)
            .await
            .unwrap()
            .is_empty());
    }
    assert!(!entities(shared).await.is_empty());
    assert!(entities(&fixture.routed).await.is_empty());
}

// Must fail if cleanup is omitted, soft deletion unroots the body, or routing stays on main.
#[tokio::test]
async fn routed_hard_delete_removes_main_attachments_after_record_commit() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let token = fixture.main.authorize(Namespace::local()).unwrap();
    let documents = fetched_entities(&fixture.routed).await;
    assert!(documents
        .iter()
        .any(|entity| entity.entity_type.as_deref() == Some("page")));
    assert!(documents
        .iter()
        .any(|entity| entity.entity_type.as_deref() == Some("resource")));
    for (index, entity) in documents.into_iter().enumerate() {
        let roots = fixture.main.attachments().unwrap();
        assert_eq!(roots.list_attachments(entity.id).await.unwrap().len(), 1);
        let id = if index == 0 {
            entity.id.simple().to_string()[..12].to_string()
        } else {
            entity.id.to_string()
        };
        fixture
            .registry
            .dispatch("delete", json!({ "id": id }))
            .await
            .unwrap();
        assert_eq!(roots.list_attachments(entity.id).await.unwrap().len(), 1);
        let reply = fixture
            .registry
            .dispatch("delete", json!({ "id": id, "hard": true }))
            .await
            .unwrap();
        assert_eq!(reply["deleted"], true);
        assert!(fixture
            .routed
            .entities(&token)
            .unwrap()
            .get_entity_including_deleted(entity.id)
            .await
            .unwrap()
            .is_none());
        assert!(roots.list_attachments(entity.id).await.unwrap().is_empty());
        assert!(
            !fixture
                .registry
                .cleanup_deleted_entity_attachments(&fixture.main, &token, entity.id)
                .await
                .unwrap(),
            "repeating the second commit succeeds without removing more rows"
        );
    }
}

// Abort the selected DELETE: web is the first commit, core cleanup is the second.
#[tokio::test]
async fn routed_hard_delete_interrupted_cleanup_leaves_only_orphan_attachments() {
    for fail_core in [false, true] {
        let fixture = Fixture::new().await;
        fixture.ingest().await;
        let entity = fetched_entities(&fixture.routed)
            .await
            .into_iter()
            .find(|entity| entity.entity_type.as_deref() == Some("page"))
            .unwrap();
        let (fault_backend, trigger, fault_marker) = if fail_core {
            (
                &fixture.main_backend,
                format!(
                    "CREATE TRIGGER i3135_delete_fault BEFORE DELETE ON attachments \
                     WHEN OLD.record_uuid = '{}' AND OLD.substrate = 'entity' \
                     BEGIN SELECT RAISE(ABORT, 'i3135-injected-core-attachment-delete'); END;",
                    entity.id
                ),
                "i3135-injected-core-attachment-delete",
            )
        } else {
            (
                &fixture.routed_backend,
                format!(
                    "CREATE TRIGGER i3135_delete_fault BEFORE DELETE ON entities \
                     WHEN OLD.id = '{}' \
                     BEGIN SELECT RAISE(ABORT, 'i3135-injected-routed-entity-delete'); END;",
                    entity.id
                ),
                "i3135-injected-routed-entity-delete",
            )
        };
        // This trigger belongs only to the fixture's TempDir database. A SQL
        // TEMP trigger would be connection-local and miss the runtime's queued
        // or standalone SqlAccess writer. Release the pooled writer before dispatch.
        {
            let writer = fault_backend.pool().try_writer().unwrap();
            writer
                .autocommit(|conn| Ok(conn.execute_batch(&trigger)?))
                .unwrap();
        }
        let error = fixture
            .registry
            .dispatch("delete", json!({ "id": entity.id, "hard": true }))
            .await
            .expect_err("selected backend refuses its injected DELETE");
        let shown = error.to_string();
        if fail_core {
            assert!(
                shown.contains("attachment-delete-record-entity failed in storage"),
                "delete must fail at the core attachment cleanup: {shown}"
            );
            assert!(!shown.contains(fault_marker), "{shown}");
        } else {
            assert!(
                shown.contains("entity-delete-hard failed in storage"),
                "delete must fail at the routed entity delete: {shown}"
            );
            assert!(!shown.contains(fault_marker), "{shown}");
        }
        let token = fixture.main.authorize(Namespace::local()).unwrap();
        let remaining = fixture
            .routed
            .entities(&token)
            .unwrap()
            .get_entity_including_deleted(entity.id)
            .await
            .unwrap();
        assert_eq!(
            remaining.is_none(),
            fail_core,
            "only the second-commit fault may leave the record deleted"
        );
        assert_eq!(
            fixture
                .main
                .attachments()
                .unwrap()
                .list_attachments(entity.id)
                .await
                .unwrap()
                .len(),
            1,
            "failed first commit keeps a live root; failed second commit keeps only an orphan root"
        );
        {
            let writer = fault_backend.pool().try_writer().unwrap();
            writer
                .autocommit(|conn| Ok(conn.execute_batch("DROP TRIGGER i3135_delete_fault")?))
                .unwrap();
        }
        let retry = fixture
            .registry
            .dispatch("delete", json!({ "id": entity.id, "hard": true }))
            .await
            .unwrap();
        assert_eq!(retry["deleted"], !fail_core);
        if fail_core {
            assert_eq!(retry["attachment_cleanup"], true);
        }
        assert!(fixture
            .routed
            .entities(&token)
            .unwrap()
            .get_entity_including_deleted(entity.id)
            .await
            .unwrap()
            .is_none());
        assert!(fixture
            .main
            .attachments()
            .unwrap()
            .list_attachments(entity.id)
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn routed_delete_cleanup_retry_keeps_indexes_and_event_consistent() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let entity = fetched_entities(&fixture.routed)
        .await
        .into_iter()
        .find(|entity| entity.entity_type.as_deref() == Some("page"))
        .unwrap();
    let token = fixture.main.authorize(Namespace::local()).unwrap();
    assert!(fixture
        .routed
        .text(&token)
        .unwrap()
        .search(TextSearchRequest {
            query: "routed".to_string(),
            mode: TextQueryMode::Plain,
            filter: Some(TextFilter {
                namespaces: vec!["local".to_string()],
                ..Default::default()
            }),
            top_k: 10,
            snippet_chars: 100,
        })
        .await
        .unwrap()
        .iter()
        .any(|hit| hit.subject_id == entity.id));

    {
        let writer = fixture.main_backend.pool().try_writer().unwrap();
        writer
            .autocommit(|conn| {
                Ok(conn.execute_batch(&format!(
                    "CREATE TRIGGER fail_attachment_cleanup BEFORE DELETE ON attachments \
                 WHEN OLD.record_uuid = '{}' AND OLD.substrate = 'entity' \
                 BEGIN SELECT RAISE(ABORT, 'injected attachment cleanup failure'); END;",
                    entity.id
                ))?)
            })
            .unwrap();
    }
    let first = fixture
        .registry
        .dispatch("delete", json!({ "id": entity.id, "hard": true }))
        .await
        .unwrap_err();
    let shown = first.to_string();
    assert!(shown.contains("attachment-delete-record-entity failed in storage"));
    assert!(!shown.contains("injected attachment cleanup failure"));
    {
        let writer = fixture.main_backend.pool().try_writer().unwrap();
        writer
            .autocommit(|conn| Ok(conn.execute_batch("DROP TRIGGER fail_attachment_cleanup")?))
            .unwrap();
    }

    let retry = fixture
        .registry
        .dispatch("delete", json!({ "id": entity.id, "hard": true }))
        .await
        .unwrap();
    assert_eq!(retry["deleted"], false);
    assert_eq!(retry["attachment_cleanup"], true);
    assert!(fixture
        .main
        .attachments()
        .unwrap()
        .list_attachments(entity.id)
        .await
        .unwrap()
        .is_empty());
    assert!(fixture
        .routed
        .text(&token)
        .unwrap()
        .search(TextSearchRequest {
            query: "routed".to_string(),
            mode: TextQueryMode::Plain,
            filter: Some(TextFilter {
                namespaces: vec!["local".to_string()],
                ..Default::default()
            }),
            top_k: 10,
            snippet_chars: 100,
        })
        .await
        .unwrap()
        .iter()
        .all(|hit| hit.subject_id != entity.id));
    let events = fixture
        .routed
        .events(&token)
        .unwrap()
        .query_events(
            EventFilter {
                target_id: Some(entity.id),
                kinds: vec![EventKind::EntityDeleted],
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap()
        .items;
    assert_eq!(events.len(), 1);
}

async fn entity_is_indexed(
    runtime: &KhiveRuntime,
    token: &khive_runtime::NamespaceToken,
    id: uuid::Uuid,
) -> bool {
    runtime
        .text(token)
        .unwrap()
        .search(TextSearchRequest {
            query: "routed".to_string(),
            mode: TextQueryMode::Plain,
            filter: Some(TextFilter {
                namespaces: vec!["local".to_string()],
                ..Default::default()
            }),
            top_k: 10,
            snippet_chars: 100,
        })
        .await
        .unwrap()
        .iter()
        .any(|hit| hit.subject_id == id)
}

async fn entity_deleted_event_count(
    runtime: &KhiveRuntime,
    token: &khive_runtime::NamespaceToken,
    id: uuid::Uuid,
) -> usize {
    runtime
        .events(token)
        .unwrap()
        .query_events(
            EventFilter {
                target_id: Some(id),
                kinds: vec![EventKind::EntityDeleted],
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap()
        .items
        .len()
}

#[tokio::test]
async fn routed_delete_reports_failed_event_append_without_repeating_committed_delete() {
    for explicit_kind in [false, true] {
        let fixture = Fixture::new().await;
        fixture.ingest().await;
        let entity = fetched_entities(&fixture.routed)
            .await
            .into_iter()
            .find(|entity| entity.entity_type.as_deref() == Some("page"))
            .unwrap();
        let token = fixture.main.authorize(Namespace::local()).unwrap();
        assert!(entity_is_indexed(&fixture.routed, &token, entity.id).await);

        let mut request = json!({ "id": entity.id, "hard": true });
        if explicit_kind {
            request["kind"] = json!("entity");
        }
        {
            let writer = fixture.routed_backend.pool().try_writer().unwrap();
            writer
                .autocommit(|conn| {
                    Ok(conn.execute_batch(&format!(
                        "CREATE TRIGGER fail_entity_deleted_event BEFORE INSERT ON events \
                     WHEN NEW.kind = 'entity_deleted' AND NEW.target_id = '{}' \
                     BEGIN SELECT RAISE(ABORT, 'entity deletion event write failed'); END;",
                        entity.id
                    ))?)
                })
                .unwrap();
        }

        let first = fixture
            .registry
            .dispatch("delete", request.clone())
            .await
            .expect("the committed delete reports the post-commit event failure");
        assert_eq!(first["deleted"], true);
        assert_eq!(first["id"], entity.id.to_string());
        let degradations = first["post_commit_degradations"]
            .as_array()
            .expect("post-commit degradation list");
        assert_eq!(degradations.len(), 1, "{first}");
        assert_eq!(degradations[0]["stage"], "event_append");
        assert!(degradations[0]["error"]
            .as_str()
            .is_some_and(|error| error.contains("entity deletion event write failed")));
        assert!(fixture
            .routed
            .entities(&token)
            .unwrap()
            .get_entity_including_deleted(entity.id)
            .await
            .unwrap()
            .is_none());
        assert!(!entity_is_indexed(&fixture.routed, &token, entity.id).await);
        assert_eq!(
            entity_deleted_event_count(&fixture.routed, &token, entity.id).await,
            0
        );
        assert!(
            fixture
                .main
                .attachments()
                .unwrap()
                .list_attachments(entity.id)
                .await
                .unwrap()
                .is_empty(),
            "routed cleanup still removes the core root after the committed delete"
        );
        {
            let writer = fixture.routed_backend.pool().try_writer().unwrap();
            writer
                .autocommit(
                    |conn| Ok(conn.execute_batch("DROP TRIGGER fail_entity_deleted_event")?),
                )
                .unwrap();
        }

        let retry = fixture
            .registry
            .dispatch("delete", request)
            .await
            .expect_err("retry cannot claim a second deletion of the absent row");
        assert!(matches!(retry, khive_runtime::RuntimeError::NotFound(_)));
        assert!(!entity_is_indexed(&fixture.routed, &token, entity.id).await);
        assert_eq!(
            entity_deleted_event_count(&fixture.routed, &token, entity.id).await,
            0
        );
        assert!(fixture
            .main
            .attachments()
            .unwrap()
            .list_attachments(entity.id)
            .await
            .unwrap()
            .is_empty());
    }
}

// Deletion must retain kind guards and attribute the caller without filtering record ownership.
#[tokio::test]
async fn routed_delete_preserves_kind_guards_and_namespace_agnostic_lookup() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let entity = fetched_entities(&fixture.routed)
        .await
        .into_iter()
        .next()
        .unwrap();
    let error = fixture
        .registry
        .dispatch(
            "delete",
            json!({
                "id": entity.id, "kind": "service", "hard": true,
            }),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("kind mismatch"));
    let token = fixture.main.authorize(Namespace::local()).unwrap();
    assert!(
        !fixture
            .registry
            .cleanup_deleted_entity_attachments(&fixture.main, &token, entity.id)
            .await
            .unwrap(),
        "cleanup retries must refuse to unroot a live routed entity"
    );
    assert_eq!(
        fixture
            .main
            .attachments()
            .unwrap()
            .list_attachments(entity.id)
            .await
            .unwrap()
            .len(),
        1
    );
    let identity = khive_runtime::RequestIdentity {
        namespace: "other".into(),
        ..Default::default()
    };
    // Identity alone changes gate attribution; the explicit argument selects
    // the storage token's namespace. Prove this fixture crosses that boundary.
    let caller = fixture
        .registry
        .dispatch_with_identity(
            "whoami",
            json!({ "namespace": "other" }),
            Some(identity.clone()),
        )
        .await
        .unwrap();
    assert_eq!(caller["namespace"], "other");
    assert_ne!(
        entity.namespace,
        caller["namespace"].as_str().unwrap(),
        "routed deletion fixture must use a different storage namespace"
    );
    let reply = fixture
        .registry
        .dispatch_with_identity(
            "delete",
            json!({ "id": entity.id, "hard": true, "namespace": "other" }),
            Some(identity),
        )
        .await
        .expect("routed by-ID delete must cross the explicit namespace");
    assert_eq!(reply["deleted"], true);
    assert!(fixture
        .main
        .attachments()
        .unwrap()
        .list_attachments(entity.id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn routed_delete_refuses_duplicate_entity_ids_without_removing_body_roots() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let entity = fetched_entities(&fixture.routed)
        .await
        .into_iter()
        .next()
        .unwrap();
    let token = fixture.main.authorize(Namespace::local()).unwrap();
    fixture
        .main
        .entities(&token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();
    let error = fixture
        .registry
        .dispatch("delete", json!({ "id": entity.id, "hard": true }))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("multiple backends"));
    for runtime in [&fixture.main, &fixture.routed] {
        assert!(runtime
            .entities(&token)
            .unwrap()
            .get_entity(entity.id)
            .await
            .unwrap()
            .is_some());
    }
    assert_eq!(
        fixture
            .main
            .attachments()
            .unwrap()
            .list_attachments(entity.id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn routed_delete_refuses_live_entity_with_duplicate_tombstone() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let entity = fetched_entities(&fixture.routed)
        .await
        .into_iter()
        .find(|entity| entity.entity_type.as_deref() == Some("page"))
        .unwrap();
    let token = fixture.main.authorize(Namespace::local()).unwrap();
    fixture
        .main
        .entities(&token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();
    assert!(fixture
        .main
        .delete_entity(&token, entity.id, false)
        .await
        .unwrap());
    assert!(fixture
        .main
        .entities(&token)
        .unwrap()
        .get_entity(entity.id)
        .await
        .unwrap()
        .is_none());
    assert!(fixture
        .main
        .entities(&token)
        .unwrap()
        .get_entity_including_deleted(entity.id)
        .await
        .unwrap()
        .is_some());

    for hard in [false, true] {
        let error = fixture
            .registry
            .dispatch("delete", json!({ "id": entity.id, "hard": hard }))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("multiple backends"));
        assert!(fixture
            .routed
            .entities(&token)
            .unwrap()
            .get_entity(entity.id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            fixture
                .main
                .attachments()
                .unwrap()
                .list_attachments(entity.id)
                .await
                .unwrap()
                .len(),
            1
        );
    }
}

#[tokio::test]
async fn direct_routed_delete_preserves_root_of_other_live_owner() {
    let fixture = Fixture::new().await;
    fixture.ingest().await;
    let entity = fetched_entities(&fixture.routed)
        .await
        .into_iter()
        .find(|entity| entity.entity_type.as_deref() == Some("page"))
        .unwrap();
    let token = fixture.main.authorize(Namespace::local()).unwrap();
    fixture
        .main
        .entities(&token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();

    assert!(fixture
        .routed
        .delete_entity(&token, entity.id, true)
        .await
        .unwrap());
    assert!(fixture
        .main
        .entities(&token)
        .unwrap()
        .get_entity(entity.id)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        fixture
            .main
            .attachments()
            .unwrap()
            .list_attachments(entity.id)
            .await
            .unwrap()
            .len(),
        1
    );
}
