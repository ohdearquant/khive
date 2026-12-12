use super::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use khive_pack_kg::KgPack;
use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    Gate, GateDecision, GateError, GateRequest, KindHook, Namespace, RuntimeConfig, StorageBackend,
    VerbRegistryBuilder,
};
use khive_storage::{EntityFilter, PageRequest};
use khive_types::{EdgeEndpointRule, HandlerDef, Pack};
use serde_json::Value;

const NAMESPACE: &str = "mirror-service-fixture";
const ROOT_ENV: &str = "KHIVE_MIRROR_WORKSPACE_ROOT";
const NAMESPACE_ENV: &str = "KHIVE_MIRROR_WORKSPACE_NAMESPACE";
const POLL_ENV: &str = "KHIVE_MIRROR_WORKSPACE_POLL_SECS";
const CHILD: &str = "KHIVE_WORKSPACE_SERVICE_TEST_CHILD";
const INTERRUPT: &str = "KHIVE_WORKSPACE_SERVICE_TEST_INTERRUPT";

struct Tree(PathBuf);
impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("workspace-service-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).unwrap();
        Self(std::fs::canonicalize(path).unwrap())
    }
    fn configure(&self) -> PathBuf {
        std::env::set_var(ROOT_ENV, &self.0);
        std::env::set_var(NAMESPACE_ENV, NAMESPACE);
        std::env::set_var(POLL_ENV, "1");
        let file = self.0.join(".khive/notes/service.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "first workspace version").unwrap();
        file
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Environment configuration and global tracking observations use a real isolated
// test process. A completion marker prevents a misspelled selector passing zero tests.
fn child(test: &str) -> bool {
    if std::env::var(CHILD).ok().as_deref() == Some(test) {
        return false;
    }
    run_child(test, &Tree::new(), false);
    true
}

fn run_child(test: &str, home: &Tree, interrupt: bool) {
    let marker = home.0.join(if interrupt { "held" } else { "completed" });
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            &format!("service::tests::{test}"),
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, test)
        .env(INTERRUPT, if interrupt { "1" } else { "0" })
        .env("KHIVE_WORKSPACE_SERVICE_TEST_DONE", &marker)
        .env("HOME", &home.0)
        .env("KHIVE_HOME", home.0.join(".khive"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    for key in [
        ROOT_ENV,
        NAMESPACE_ENV,
        POLL_ENV,
        "KHIVE_MIRROR_WORKSPACE_INCLUDE",
        "KHIVE_MIRROR_WORKSPACE_EXCLUDE",
        "KHIVE_MIRROR_WORKSPACE_MAX_FILE_BYTES",
    ] {
        command.env_remove(key);
    }
    let mut process = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = process.try_wait().unwrap() {
            assert!(!interrupt, "child exited before interruption: {status}");
            assert!(status.success(), "service child failed: {status}");
            assert_eq!(std::fs::read_to_string(marker).unwrap(), test);
            return;
        }
        if interrupt && std::fs::read_to_string(&marker).ok().as_deref() == Some(test) {
            process.kill().unwrap();
            assert!(!process.wait().unwrap().success());
            return;
        }
        if Instant::now() >= deadline {
            let _ = process.kill();
            let _ = process.wait();
            panic!("workspace service child exceeded watchdog");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn done(test: &str) {
    std::fs::write(
        std::env::var_os("KHIVE_WORKSPACE_SERVICE_TEST_DONE").unwrap(),
        test,
    )
    .unwrap();
}

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("service fixture deadline")
}

#[derive(Debug, Default)]
struct ObserveGate {
    deny: AtomicBool,
    seen: Mutex<Vec<(String, String)>>,
}
impl Gate for ObserveGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.seen
            .lock()
            .unwrap()
            .push((request.verb.clone(), request.namespace.to_string()));
        Ok(if self.deny.load(Ordering::SeqCst) {
            GateDecision::deny("fixture refuses workspace authorization")
        } else {
            GateDecision::allow()
        })
    }
}

#[derive(Debug)]
struct DocumentHook {
    calls: AtomicUsize,
    block_call: Option<usize>,
    entered: tokio::sync::Notify,
    release: Mutex<mpsc::Receiver<()>>,
}
#[async_trait]
impl KindHook for DocumentHook {
    async fn prepare_create(
        &self,
        _runtime: &KhiveRuntime,
        _args: &mut Value,
    ) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn validate_proposal_entity(&self, _: &khive_types::EntityDraft) -> Result<(), RuntimeError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.block_call == Some(call) {
            self.entered.notify_one();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(15))
                .expect("release the second real canonical document before the watchdog");
        }
        Ok(())
    }
}

// Retain the real KG vocabulary and dispatch. Only its document owner validation
// is held to observe an in-flight pass without adding a production service seam.
struct HookedKg {
    inner: KgPack,
    hook: Arc<DocumentHook>,
}
impl Pack for HookedKg {
    const NAME: &'static str = <KgPack as Pack>::NAME;
    const NOTE_KINDS: &'static [&'static str] = <KgPack as Pack>::NOTE_KINDS;
    const ENTITY_KINDS: &'static [&'static str] = <KgPack as Pack>::ENTITY_KINDS;
    const HANDLERS: &'static [HandlerDef] = <KgPack as Pack>::HANDLERS;
    const EDGE_RULES: &'static [EdgeEndpointRule] = <KgPack as Pack>::EDGE_RULES;
}
#[async_trait]
impl PackRuntime for HookedKg {
    khive_runtime::pack_runtime_metadata!();
    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
        if kind == "document" {
            Some(self.hook.clone())
        } else {
            self.inner.kind_hook(kind)
        }
    }
    async fn dispatch(
        &self,
        verb: &str,
        args: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.inner.dispatch(verb, args, registry, token).await
    }
}

fn fixture(gate: Arc<ObserveGate>, hook: Arc<DocumentHook>) -> (KhiveRuntime, VerbRegistry) {
    fixture_with_backend(StorageBackend::memory().unwrap(), gate, hook)
}

fn fixture_with_backend(
    backend: StorageBackend,
    gate: Arc<ObserveGate>,
    hook: Arc<DocumentHook>,
) -> (KhiveRuntime, VerbRegistry) {
    let runtime = KhiveRuntime::from_backend(
        Arc::new(backend),
        RuntimeConfig {
            gate: gate.clone(),
            ..RuntimeConfig::no_embeddings()
        },
    );
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate);
    builder.register(HookedKg {
        inner: KgPack::new(runtime.clone()),
        hook,
    });
    builder.register(khive_pack_gtd::GtdPack::new(runtime.clone()));
    builder.register(khive_pack_git::GitPack::new(runtime.clone()));
    builder.register(khive_pack_session::SessionPack::new(runtime.clone()));
    builder.register(crate::WorkspacePack::new(runtime.clone()));
    let registry = builder.build().unwrap();
    runtime.backend().prepare_core_schema().unwrap();
    registry
        .apply_schema_plans_with_map(&HashMap::new(), runtime.backend())
        .unwrap();
    runtime.install_edge_rules(registry.all_edge_rules());
    runtime.install_entity_kind_hooks(registry.entity_kind_hooks());
    (runtime, registry)
}

fn hook() -> (Arc<DocumentHook>, mpsc::Sender<()>) {
    hook_at(Some(2))
}

fn hook_at(block_call: Option<usize>) -> (Arc<DocumentHook>, mpsc::Sender<()>) {
    let (sender, receiver) = mpsc::channel();
    (
        Arc::new(DocumentHook {
            calls: AtomicUsize::new(0),
            block_call,
            entered: tokio::sync::Notify::new(),
            release: Mutex::new(receiver),
        }),
        sender,
    )
}

async fn cursors(runtime: &KhiveRuntime) -> Vec<crate::cursor::CursorRow> {
    let mut reader = runtime.sql().reader().await.unwrap();
    crate::cursor::list(&mut *reader).await.unwrap()
}

async fn documents(runtime: &KhiveRuntime, namespace: &str) -> Vec<khive_storage::Entity> {
    let token = runtime
        .authorize(Namespace::parse(namespace).unwrap())
        .unwrap();
    runtime
        .entities(&token)
        .unwrap()
        .query_entities(
            namespace,
            EntityFilter {
                kinds: vec!["document".into()],
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 50,
            },
        )
        .await
        .unwrap()
        .items
}

#[tokio::test]
async fn preparation_is_opt_in_authorized_and_claimed_once() {
    const NAME: &str = "preparation_is_opt_in_authorized_and_claimed_once";
    if child(NAME) {
        return;
    }
    let tree = Tree::new();
    let gate = Arc::new(ObserveGate::default());
    let (hook, _release) = hook();
    let (runtime, _registry) = fixture(gate.clone(), hook);
    let host = WorkspaceMirrorHost::new(runtime.clone());
    let before = khive_runtime::daemon::background_task_count();
    assert!(host.prepare().unwrap().is_none());
    std::env::set_var(ROOT_ENV, &tree.0);
    assert!(matches!(host.prepare(), Err(RuntimeError::InvalidInput(_))));
    tree.configure();
    std::env::set_var(POLL_ENV, u64::MAX.to_string());
    assert!(
        matches!(host.prepare(), Err(RuntimeError::InvalidInput(message)) if message.contains("timer range"))
    );
    std::env::set_var(POLL_ENV, "1");
    gate.deny.store(true, Ordering::SeqCst);
    assert!(
        host.prepare().is_err(),
        "actual runtime Gate refuses preparation"
    );
    gate.deny.store(false, Ordering::SeqCst);
    let service = host
        .prepare()
        .unwrap()
        .expect("refusals leave the claim retryable");
    assert!(host.prepare().unwrap().is_none());
    drop(service);
    assert!(
        host.prepare().unwrap().is_none(),
        "successful claim is not rearmed by drop"
    );
    assert_eq!(khive_runtime::daemon::background_task_count(), before);
    assert!(bounded(cursors(&runtime)).await.is_empty());
    assert!(gate
        .seen
        .lock()
        .unwrap()
        .iter()
        .all(|(_, namespace)| namespace == NAMESPACE));
    done(NAME);
}

#[tokio::test]
async fn timed_pass_preserves_namespace_versions_and_settles_on_shutdown() {
    const NAME: &str = "timed_pass_preserves_namespace_versions_and_settles_on_shutdown";
    if child(NAME) {
        return;
    }
    bounded(async {
        let tree = Tree::new();
        let file = tree.configure();
        let gate = Arc::new(ObserveGate::default());
        let (hook, release) = hook();
        let (runtime, registry) = fixture(gate.clone(), hook.clone());
        let host = WorkspaceMirrorHost::new(runtime.clone());
        let service = host.prepare().unwrap().unwrap();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let stopping = Arc::new(tokio::sync::Notify::new());
        let observed = stopping.clone();
        let mut running = tokio::spawn(service.run(registry, async move {
            let _ = shutdown.await;
            observed.notify_one();
        }));
        loop {
            if !cursors(&runtime).await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(documents(&runtime, NAMESPACE).await.len(), 1);
        std::fs::write(&file, "second workspace version").unwrap();
        hook.entered.notified().await;
        // A real elapsed interval while the second pass is held must not start a third pass.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(hook.calls.load(Ordering::SeqCst), 2);
        stop.send(()).unwrap();
        stopping.notified().await;
        std::future::poll_fn(|cx| {
            assert!(
                std::pin::Pin::new(&mut running).poll(cx).is_pending(),
                "shutdown must await the held pass"
            );
            std::task::Poll::Ready(())
        })
        .await;
        assert!(khive_runtime::daemon::background_task_names()
            .iter()
            .any(|name| name == "workspace.mirror_pass"));
        release.send(()).unwrap();
        running.await.unwrap();
        let docs = documents(&runtime, NAMESPACE).await;
        assert_eq!(docs.len(), 2);
        assert!(documents(&runtime, "local").await.is_empty());
        let token = runtime
            .authorize(Namespace::parse(NAMESPACE).unwrap())
            .unwrap();
        let edges = runtime
            .graph(&token)
            .unwrap()
            .query_edges_in_namespaces(
                &[NAMESPACE.to_owned()],
                khive_storage::EdgeFilter {
                    relations: vec![khive_types::EdgeRelation::Supersedes],
                    ..Default::default()
                },
                vec![],
                PageRequest {
                    offset: 0,
                    limit: 50,
                },
            )
            .await
            .unwrap();
        assert_eq!(edges.items.len(), 1);
        let rows = cursors(&runtime).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].last_hash.as_deref(),
            Some(
                khive_types::Hash32::from_blake3(b"second workspace version")
                    .to_string()
                    .as_str()
            )
        );
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "second workspace version"
        );
        assert_eq!(hook.calls.load(Ordering::SeqCst), 2);
        assert!(!khive_runtime::daemon::background_task_names()
            .iter()
            .any(|name| name == "workspace.mirror_pass"));
        assert!(gate
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|(verb, namespace)| verb == "create" && namespace == NAMESPACE));
    })
    .await;
    done(NAME);
}

#[tokio::test]
async fn shutdown_while_waiting_for_capacity_never_starts_a_pass() {
    const NAME: &str = "shutdown_while_waiting_for_capacity_never_starts_a_pass";
    if child(NAME) {
        return;
    }
    bounded(async {
        let tree = Tree::new();
        tree.configure();
        let (hook, _release) = hook();
        let (runtime, registry) = fixture(Arc::new(ObserveGate::default()), hook.clone());
        let domain = runtime.background_domain();
        let tracking = TrackedJob::register("workspace.service_fixture_capacity");
        let mut held = Vec::new();
        for _ in 0..domain.limits().maintenance() {
            held.push(
                domain
                    .admit(WorkClass::Maintenance, &tracking)
                    .await
                    .unwrap(),
            );
        }
        let service = WorkspaceMirrorHost::new(runtime.clone())
            .prepare()
            .unwrap()
            .unwrap();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let running = service.run(registry, async {
            let _ = shutdown.await;
        });
        tokio::pin!(running);
        std::future::poll_fn(|cx| {
            assert!(running.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);
        assert!(khive_runtime::daemon::background_task_names()
            .iter()
            .any(|name| name == "workspace.mirror_pass"));
        stop.send(()).unwrap();
        running.await;
        drop(held);
        assert!(cursors(&runtime).await.is_empty());
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);
        assert!(!khive_runtime::daemon::background_task_names()
            .iter()
            .any(|name| name == "workspace.mirror_pass"));
    })
    .await;
    done(NAME);
}

#[tokio::test]
async fn unreadable_root_disables_service_before_any_write() {
    const NAME: &str = "unreadable_root_disables_service_before_any_write";
    if child(NAME) {
        return;
    }
    bounded(async {
        let tree = Tree::new();
        tree.configure();
        std::env::set_var(ROOT_ENV, tree.0.join("absent"));
        let (hook, _release) = hook();
        let (runtime, registry) = fixture(Arc::new(ObserveGate::default()), hook.clone());
        let service = WorkspaceMirrorHost::new(runtime.clone())
            .prepare()
            .unwrap()
            .unwrap();
        service.run(registry, std::future::pending()).await;
        assert_eq!(hook.calls.load(Ordering::SeqCst), 0);
        assert!(cursors(&runtime).await.is_empty());
    })
    .await;
    done(NAME);
}

#[tokio::test]
async fn read_only_and_secondary_hosts_never_prepare_a_pass() {
    const NAME: &str = "read_only_and_secondary_hosts_never_prepare_a_pass";
    if child(NAME) {
        return;
    }
    let tree = Tree::new();
    let db = tree.0.join("read-only.db");
    // A live WAL pool can retain writable sidecars after its backend is dropped.
    // The bounded copy settles a separate single-file snapshot before we open it.
    let source = StorageBackend::sqlite(tree.0.join("snapshot-source.db")).unwrap();
    let snapshot = source
        .sql()
        .copy_database(&db, Instant::now() + Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(snapshot.destination, db);
    assert!(snapshot.size_bytes > 0);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!tree.0.join(format!("read-only.db{suffix}")).exists());
    }
    let read_only = KhiveRuntime::from_backend(
        Arc::new(StorageBackend::sqlite_read_only(&db).unwrap()),
        RuntimeConfig::no_embeddings(),
    );
    std::env::set_var(ROOT_ENV, "relative-invalid-root");
    assert!(
        WorkspaceMirrorHost::new(read_only)
            .prepare()
            .unwrap()
            .is_none(),
        "read-only exits before examining even an invalid or half-configured root"
    );
    tree.configure();
    let secondary = KhiveRuntime::from_backend(
        Arc::new(StorageBackend::memory().unwrap()),
        RuntimeConfig {
            backend_id: BackendId::parse("mirror-secondary").unwrap(),
            ..RuntimeConfig::no_embeddings()
        },
    );
    assert!(matches!(WorkspaceMirrorHost::new(secondary).prepare(),
        Err(RuntimeError::InvalidInput(message)) if message.contains("main backend")));
    assert!(!khive_runtime::daemon::background_task_names()
        .iter()
        .any(|name| name == "workspace.mirror_pass"));
    done(NAME);
}

#[tokio::test]
async fn interrupted_pass_restarts_without_replaying_the_committed_file() {
    const NAME: &str = "interrupted_pass_restarts_without_replaying_the_committed_file";
    const FILES: [(&str, &str); 2] = [("one.md", "first document"), ("two.md", "second document")];
    if std::env::var(CHILD).ok().as_deref() != Some(NAME) {
        // The supervisor owns the files and SQLite sidecars across both child lifetimes.
        let home = Tree::new();
        let notes = home.0.join("repo/.khive/notes");
        std::fs::create_dir_all(&notes).unwrap();
        for (name, body) in FILES {
            std::fs::write(notes.join(name), body).unwrap();
        }
        run_child(NAME, &home, true);
        run_child(NAME, &home, false);
        return;
    }
    bounded(async {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let root = home.join("repo");
        std::env::set_var(ROOT_ENV, &root);
        std::env::set_var(NAMESPACE_ENV, NAMESPACE);
        std::env::set_var(POLL_ENV, "1");
        let interrupt = std::env::var(INTERRUPT).unwrap() == "1";
        let (hook, _release) = hook_at(interrupt.then_some(2));
        let (runtime, registry) = fixture_with_backend(
            StorageBackend::sqlite(home.join("mirror.db")).unwrap(),
            Arc::new(ObserveGate::default()),
            hook.clone(),
        );
        let before = cursors(&runtime).await;
        let original = documents(&runtime, NAMESPACE).await;
        if interrupt {
            assert!(before.is_empty());
        } else {
            assert_eq!(
                before.len(),
                1,
                "only the completed file survived the interruption"
            );
        }
        assert_eq!(original.len(), before.len());
        let service = WorkspaceMirrorHost::new(runtime.clone())
            .prepare()
            .unwrap()
            .unwrap();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let running = tokio::spawn(service.run(registry, async {
            let _ = shutdown.await;
        }));
        if interrupt {
            // The second document is inside real owner validation. Leave its writer
            // blocked until the supervisor kills the process without draining it.
            hook.entered.notified().await;
            done(NAME);
            std::future::pending::<()>().await;
        }
        while cursors(&runtime).await.len() < FILES.len() {
            tokio::task::yield_now().await;
        }
        stop.send(()).unwrap();
        running.await.unwrap();
        let rows = cursors(&runtime).await;
        let docs = documents(&runtime, NAMESPACE).await;
        assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
        assert_eq!(rows.len(), FILES.len());
        assert_eq!(docs.len(), FILES.len());
        assert!(rows.contains(&before[0]));
        let saved = serde_json::to_value(&original[0]).unwrap();
        assert!(docs
            .iter()
            .any(|doc| serde_json::to_value(doc).unwrap() == saved));
        for (name, body) in FILES {
            let path = root.join(".khive/notes").join(name);
            let uri = crate::mirror::file_uri(&path).unwrap();
            let key = crate::mirror::cursor_key(NAMESPACE, &uri);
            let hash = khive_types::Hash32::from_blake3(body.as_bytes()).to_string();
            assert!(rows
                .iter()
                .any(|row| row.path.as_deref() == Some(key.as_str())
                    && row.last_hash.as_deref() == Some(hash.as_str())));
            assert!(docs
                .iter()
                .any(|doc| doc.description.as_deref() == Some(body)
                    && doc.properties.as_ref().unwrap()["source_uri"] == uri));
            assert_eq!(std::fs::read_to_string(path).unwrap(), body);
        }
    })
    .await;
    done(NAME);
}

#[tokio::test]
async fn restart_on_same_store_preserves_cursor_and_versions_only_the_new_state() {
    const NAME: &str = "restart_on_same_store_preserves_cursor_and_versions_only_the_new_state";
    if child(NAME) {
        return;
    }
    bounded(async {
        let tree = Tree::new();
        let file = tree.configure();
        let db = tree.0.join("mirror.db");
        let (old_document, old_cursor) = {
            let (hook, _release) = hook_at(None);
            let (runtime, registry) = fixture_with_backend(
                StorageBackend::sqlite(&db).unwrap(),
                Arc::new(ObserveGate::default()),
                hook,
            );
            let host = WorkspaceMirrorHost::new(runtime.clone());
            let service = host.prepare().unwrap().unwrap();
            let (stop, shutdown) = tokio::sync::oneshot::channel();
            let running = tokio::spawn(service.run(registry, async {
                let _ = shutdown.await;
            }));
            loop {
                if cursors(&runtime).await.len() == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
            stop.send(()).unwrap();
            running.await.unwrap();
            let docs = documents(&runtime, NAMESPACE).await;
            let rows = cursors(&runtime).await;
            assert_eq!(docs.len(), 1);
            assert_eq!(rows.len(), 1);
            // Only owned row snapshots escape. The host, runtime, registry and backend
            // are dropped before the second SQLite connection set is constructed.
            (serde_json::to_value(&docs[0]).unwrap(), rows[0].clone())
        };
        assert!(!khive_runtime::daemon::background_task_names()
            .iter()
            .any(|name| name == "workspace.mirror_pass"));
        let marker = tree.0.join(".khive/notes/zz-resumed.md");
        std::fs::write(&marker, "restart traversal marker").unwrap();
        let (hook, _release) = hook_at(None);
        let (runtime, registry) = fixture_with_backend(
            StorageBackend::sqlite(&db).unwrap(),
            Arc::new(ObserveGate::default()),
            hook.clone(),
        );
        let service = WorkspaceMirrorHost::new(runtime.clone())
            .prepare()
            .unwrap()
            .unwrap();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let running = tokio::spawn(service.run(registry, async {
            let _ = shutdown.await;
        }));
        loop {
            if cursors(&runtime).await.len() == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
        let after_restart = documents(&runtime, NAMESPACE).await;
        assert_eq!(
            after_restart.len(),
            2,
            "unchanged original and the new traversal marker only"
        );
        assert!(after_restart
            .iter()
            .any(|doc| serde_json::to_value(doc).unwrap() == old_document));
        assert!(cursors(&runtime).await.contains(&old_cursor));
        assert_eq!(
            hook.calls.load(Ordering::SeqCst),
            1,
            "unchanged old state never enters canonical create"
        );
        std::fs::write(&file, "new state after backend restart").unwrap();
        let new_hash =
            khive_types::Hash32::from_blake3(b"new state after backend restart").to_string();
        loop {
            if cursors(&runtime).await.iter().any(|row| {
                row.path == old_cursor.path && row.last_hash.as_deref() == Some(new_hash.as_str())
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
        stop.send(()).unwrap();
        running.await.unwrap();
        let final_docs = documents(&runtime, NAMESPACE).await;
        assert_eq!(
            final_docs.len(),
            3,
            "exactly one new original-file state after restart"
        );
        assert!(final_docs
            .iter()
            .any(|doc| serde_json::to_value(doc).unwrap() == old_document));
        assert_eq!(hook.calls.load(Ordering::SeqCst), 2);
        let token = runtime
            .authorize(Namespace::parse(NAMESPACE).unwrap())
            .unwrap();
        let edges = runtime
            .graph(&token)
            .unwrap()
            .query_edges_in_namespaces(
                &[NAMESPACE.to_owned()],
                khive_storage::EdgeFilter {
                    relations: vec![khive_types::EdgeRelation::Supersedes],
                    ..Default::default()
                },
                vec![],
                PageRequest {
                    offset: 0,
                    limit: 50,
                },
            )
            .await
            .unwrap();
        assert_eq!(edges.items.len(), 1);
        assert_eq!(
            edges.items[0].target_id.to_string(),
            old_document["id"].as_str().unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "new state after backend restart"
        );
        assert_eq!(
            std::fs::read_to_string(marker).unwrap(),
            "restart traversal marker"
        );
    })
    .await;
    done(NAME);
}
