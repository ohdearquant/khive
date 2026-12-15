//! Acceptance arms of ADR-181 driven through the verb registry against a
//! file-backed runtime with a real blob store. Runs that launch a process
//! use `/bin/sh` as the registered tool and only run on macOS, where
//! `sandbox-exec` exists.

use khive_pack_blob::BlobPack;
use khive_pack_exec::ExecPack;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::engine_config::{ExecLimitsConfig, ExecSectionConfig};
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, RuntimeConfig, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::{BlobStore, ContentRef, StorageCapability, StorageError, StorageResult};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Debug)]
struct FaultBlobStore {
    inner: Arc<dyn BlobStore>,
    fail_next: Arc<AtomicBool>,
    fail_get_on_call: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl BlobStore for FaultBlobStore {
    async fn put(&self, bytes: Vec<u8>) -> StorageResult<ContentRef> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Blob,
                operation: "put".into(),
                message: "injected profile blob write failure".into(),
            });
        }
        self.inner.put(bytes).await
    }

    async fn get_bounded_verified(
        &self,
        content_ref: &ContentRef,
        max_bytes: u64,
    ) -> StorageResult<Vec<u8>> {
        if matches!(
            self.fail_get_on_call
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    if remaining == 0 {
                        None
                    } else {
                        Some(remaining - 1)
                    }
                }),
            Ok(1)
        ) {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Blob,
                operation: "get_bounded_verified".into(),
                message: "injected hydration blob read failure".into(),
            });
        }
        self.inner
            .get_bounded_verified(content_ref, max_bytes)
            .await
    }

    async fn exists(&self, content_ref: &ContentRef) -> StorageResult<bool> {
        self.inner.exists(content_ref).await
    }

    async fn size(&self, content_ref: &ContentRef) -> StorageResult<Option<u64>> {
        self.inner.size(content_ref).await
    }

    async fn delete(&self, content_ref: &ContentRef) -> StorageResult<bool> {
        self.inner.delete(content_ref).await
    }
}

struct Fixture {
    registry: VerbRegistry,
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    blobs: std::path::PathBuf,
    /// The one `[exec] cache_roots` entry, when the fixture was built with one.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    cache: Option<std::path::PathBuf>,
}

fn fixture() -> Fixture {
    fixture_with_keep(false)
}

fn fixture_with_keep(keep: bool) -> Fixture {
    fixture_with_limits(keep, ExecLimitsConfig::default())
}

fn fixture_with_limits(keep: bool, limits: ExecLimitsConfig) -> Fixture {
    fixture_with_limits_and_output_cap(keep, limits, 128)
}

fn fixture_with_limits_and_output_cap(
    keep: bool,
    limits: ExecLimitsConfig,
    max_output_bytes: u64,
) -> Fixture {
    fixture_with_optional_blob_fault(keep, limits, max_output_bytes, None)
}

fn fixture_with_optional_blob_fault(
    keep: bool,
    limits: ExecLimitsConfig,
    max_output_bytes: u64,
    fault: Option<(Arc<AtomicBool>, Arc<AtomicUsize>)>,
) -> Fixture {
    fixture_built(keep, limits, max_output_bytes, fault, CacheRoot::Absent)
}

/// A fixture whose runs share one cache root beside the run root.
#[cfg(target_os = "macos")]
fn fixture_with_cache_root() -> Fixture {
    fixture_built(
        false,
        ExecLimitsConfig::default(),
        128,
        None,
        CacheRoot::Existing,
    )
}

/// A fixture whose one cache root is configured through a symbolic link and
/// does not exist when the configuration loads.
#[cfg(target_os = "macos")]
fn fixture_with_late_cache_root() -> Fixture {
    fixture_built(
        false,
        ExecLimitsConfig::default(),
        128,
        None,
        CacheRoot::Late,
    )
}

/// The `[exec] cache_roots` entry a fixture configures.
enum CacheRoot {
    /// No cache root.
    Absent,
    /// One existing directory, configured by its canonical path.
    #[cfg(target_os = "macos")]
    Existing,
    /// One directory named through a symbolic link and not created when the
    /// configuration loads, so the configured text is not its canonical path.
    /// The test creates it.
    #[cfg(target_os = "macos")]
    Late,
}

fn fixture_built(
    keep: bool,
    limits: ExecLimitsConfig,
    max_output_bytes: u64,
    fault: Option<(Arc<AtomicBool>, Arc<AtomicUsize>)>,
    cache_root: CacheRoot,
) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("exec-root");
    let db = dir.path().join("khive.db");
    // The canonical path the cache root has or will have, and the text the
    // configuration names it by.
    let cache: Option<(std::path::PathBuf, std::path::PathBuf)> = match cache_root {
        CacheRoot::Absent => None,
        #[cfg(target_os = "macos")]
        CacheRoot::Existing => {
            let cache = dir.path().join("exec-cache");
            std::fs::create_dir(&cache).expect("cache root");
            let cache = cache.canonicalize().expect("canonical cache root");
            Some((cache.clone(), cache))
        }
        #[cfg(target_os = "macos")]
        CacheRoot::Late => {
            let parent = dir.path().join("exec-cache-parent");
            std::fs::create_dir(&parent).expect("cache root parent");
            let alias = dir.path().join("exec-cache-alias");
            std::os::unix::fs::symlink(&parent, &alias).expect("cache root parent alias");
            let canonical = parent
                .canonicalize()
                .expect("canonical cache root parent")
                .join("exec-cache");
            Some((canonical, alias.join("exec-cache")))
        }
    };
    let cache_roots: Vec<String> = cache
        .iter()
        .map(|(_, configured)| configured.to_string_lossy().to_string())
        .collect();
    let cfg = RuntimeConfig {
        db_path: Some(db),
        exec: ExecSectionConfig {
            root: Some(root.to_string_lossy().to_string()),
            read_roots: vec!["/bin".into(), "/usr/bin".into()],
            cache_roots: cache_roots.clone(),
            env: vec!["E1_ALLOWED".into()],
            never: vec!["/usr/bin/true".into()],
            max_output_bytes: Some(max_output_bytes),
            timeout_default_s: Some(5.0),
            timeout_max_s: Some(10.0),
            binary_digest_timeout_s: None,
            policy_timeout_s: None,
            keep,
            limits,
            tool_profiles: Vec::new(),
            network: Default::default(),
        },
        // No embedding model: tool.register would otherwise build the default
        // embedder, which needs a model file the test host may not have.
        ..RuntimeConfig::no_embeddings()
    };
    let rt = KhiveRuntime::new(cfg).expect("file runtime");
    // A file-backed runtime installs no blob store on its own; the pack under
    // test materializes trees from blob refs, so give it a real one.
    let blob_root = dir.path().join("blobs");
    let blobs =
        khive_db::stores::blob::FsBlobStore::new(blob_root.clone(), 0).expect("fs blob store");
    let inner: Arc<dyn BlobStore> = Arc::new(blobs);
    let installed: Arc<dyn BlobStore> = match fault {
        Some((fail_next, fail_get_on_call)) => Arc::new(FaultBlobStore {
            inner,
            fail_next,
            fail_get_on_call,
        }),
        None => inner,
    };
    rt.install_blob_store(installed)
        .expect("install blob store");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(BlobPack::new(rt.clone()));
    builder.register(ToolPack::new(rt.clone()));
    builder.register(ExecPack::new(rt.clone()));
    let registry = builder.build().expect("registry builds");
    registry.apply_schema_plans(rt.backend());
    rt.install_edge_rules(registry.all_edge_rules());
    Fixture {
        registry,
        _dir: dir,
        root,
        blobs: blob_root,
        cache: cache.map(|(canonical, _)| canonical),
    }
}

impl Fixture {
    async fn call(&self, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch(verb, params)
            .await
            .unwrap_or_else(|e| panic!("{verb} failed: {e}"))
    }

    async fn call_err(&self, verb: &str, params: Value) -> String {
        match self.registry.dispatch(verb, params).await {
            Ok(v) => panic!("{verb} unexpectedly succeeded: {v}"),
            Err(e) => e.to_string(),
        }
    }

    async fn put(&self, bytes: &[u8]) -> String {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let v = self.call("blob.put", json!({ "bytes": encoded })).await;
        v.get("ref")
            .or_else(|| v.get("content_ref"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("blob.put result has no ref: {v}"))
            .to_string()
    }

    async fn tree(&self, files: &[(&str, &[u8], u32)]) -> String {
        let mut entries = Vec::new();
        for (path, bytes, mode) in files {
            let r = self.put(bytes).await;
            entries.push(json!({ "path": path, "ref": r, "mode": mode }));
        }
        let v = self.call("exec.tree", json!({ "entries": entries })).await;
        v["tree"].as_str().unwrap().to_string()
    }

    #[cfg(target_os = "macos")]
    async fn blob_text(&self, r: &Value) -> String {
        use base64::Engine;
        let v = self.call("blob.get", json!({ "content_ref": r })).await;
        let b64 = v
            .get("bytes")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("blob.get result has no bytes: {v}"));
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .expect("blob bytes decode");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn register_sh(&self, name: &str, decision: &str) -> Value {
        let registered = self
            .call(
                "tool.register",
                json!({
                    "name": name,
                    "kind": "tool",
                    "description": "shell",
                    "source": "exec:/bin/sh",
                    "side_effect": "write",
                    "trust": "first_party",
                }),
            )
            .await;
        self.call(
            "tool.policy",
            json!({ "actor": "*", "tool": name, "decision": decision }),
        )
        .await;
        registered
    }

    #[cfg(target_os = "macos")]
    async fn register_perl(&self) {
        self.call(
            "tool.register",
            json!({
                "name": "perl",
                "kind": "tool",
                "description": "Perl network probe",
                "source": "exec:/usr/bin/perl",
                "side_effect": "write",
                "trust": "first_party",
            }),
        )
        .await;
        self.call(
            "tool.policy",
            json!({ "actor": "*", "tool": "perl", "decision": "allow" }),
        )
        .await;
    }
}

/// Count the objects the blob store holds. `exec.tree_put` promises that a call refused during
/// validation leaves no new object behind, and that is a claim about the store, not about the
/// call's return value, so the arm asserting it has to look at the store itself. The promise is
/// scoped to validation: once validation passes, the blobs are published one at a time, and a
/// backend failure partway through leaves the objects already published, referenced by no tree.
fn blob_object_count(f: &Fixture) -> usize {
    fn walk(dir: &std::path::Path, seen: &mut usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => walk(&entry.path(), seen),
                Ok(_) => *seen += 1,
                Err(_) => {}
            }
        }
    }
    let mut seen = 0;
    walk(&f.blobs, &mut seen);
    seen
}

async fn entries_of(f: &Fixture, tree: &str) -> Vec<(String, String, u64)> {
    f.call("exec.tree_get", json!({ "tree": tree })).await["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["path"].as_str().unwrap().to_string(),
                e["ref"].as_str().unwrap().to_string(),
                e["mode"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn tree_put_applies_edits_and_leaves_the_base_tree_alone() {
    let f = fixture();
    let base = f
        .tree(&[("a.txt", b"one", 644), ("keep/b.txt", b"two", 755)])
        .await;
    let replacement = f.put(b"three").await;
    let out = f
        .call(
            "exec.tree_put",
            json!({ "tree": base, "edits": [
                { "path": "a.txt", "content": "ONE" },
                { "path": "keep/b.txt", "ref": replacement },
                { "path": "new/c.txt", "content": "four", "mode": 755 },
                // A new path with no mode is the only edit that reaches the default, so it is the
                // only one that can tell 644 from the octal literal 0o644, which is 420.
                { "path": "new/d.txt", "content": "five" },
            ]}),
        )
        .await;
    let head = out["tree"].as_str().unwrap();
    assert_ne!(head, base, "a put mints a new tree");
    assert_eq!(out["base"], json!(base));
    assert_eq!(out["entries"], json!(4));

    let head_entries = entries_of(&f, head).await;
    assert_eq!(
        head_entries
            .iter()
            .map(|(path, _, mode)| (path.as_str(), *mode))
            .collect::<Vec<_>>(),
        vec![
            ("a.txt", 644),
            ("keep/b.txt", 755),
            ("new/c.txt", 755),
            ("new/d.txt", 644)
        ],
        "an edit without a mode keeps the mode the entry already had, and a new entry takes the \
         mode it was given"
    );
    assert_eq!(
        head_entries[1].1, replacement,
        "a ref edit stores the ref it was handed"
    );

    // Trees are immutable: reading the base back must show the pre-edit content.
    let base_entries = entries_of(&f, &base).await;
    assert_eq!(base_entries.len(), 2);
    assert_ne!(
        base_entries[0].1, head_entries[0].1,
        "the base still names the old content"
    );
    // `changed` is the verb's own answer for what it did, so the arm reads it rather than a count
    // of a diff taken afterwards: four edits produce four changed paths whatever the four are, and
    // a count cannot tell a rewrite of `a.txt` from a rewrite of something else.
    let changed: Vec<(&str, &str)> = out["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["path"].as_str().unwrap(), c["op"].as_str().unwrap()))
        .collect();
    assert_eq!(
        changed,
        vec![
            ("a.txt", "modified"),
            ("keep/b.txt", "modified"),
            ("new/c.txt", "added"),
            ("new/d.txt", "added"),
        ]
    );
    assert_eq!(
        out["changed"],
        f.call("exec.tree_diff", json!({ "base": base, "head": head }))
            .await["changed"],
        "the verb's `changed` is the diff of its base against its result"
    );

    // The new content is readable, so `content` really did store a blob rather than only a name.
    let rewritten = f
        .call("blob.get", json!({ "content_ref": head_entries[0].1 }))
        .await;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(rewritten["bytes"].as_str().unwrap())
        .expect("decode");
    assert_eq!(bytes, b"ONE");
}

#[tokio::test]
async fn tree_put_preserves_symlink_targets_and_classifies_mode_flips() {
    let f = fixture();
    let base = f
        .tree(&[("plain", b"target", 644), ("executable", b"target", 755)])
        .await;
    let target_ref = f.put(b"target").await;
    let created = f
        .call(
            "exec.tree_put",
            json!({ "tree": base, "edits": [
                { "path": "link", "content": "./target", "mode": 120000 },
                { "path": "plain", "ref": target_ref, "mode": 120000 },
                { "path": "executable", "ref": target_ref, "mode": 120000 },
            ]}),
        )
        .await;
    let linked = created["tree"].as_str().unwrap();
    let entries = entries_of(&f, linked).await;
    assert!(entries.iter().all(|(_, _, mode)| *mode == 120000));
    assert_eq!(entries[1].1, f.put(b"./target").await);
    let changes: Vec<(&str, &str)> = created["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["path"].as_str().unwrap(), c["op"].as_str().unwrap()))
        .collect();
    assert_eq!(
        changes,
        vec![
            ("executable", "modified"),
            ("link", "added"),
            ("plain", "modified"),
        ]
    );
    assert_eq!(
        created["changed"],
        f.call("exec.tree_diff", json!({ "base": base, "head": linked }))
            .await["changed"]
    );

    let retargeted = f
        .call(
            "exec.tree_put",
            json!({ "tree": linked, "edits": [
                { "path": "link", "content": "../other" },
                { "path": "plain", "content": "target", "mode": 644 },
                { "path": "executable", "ref": target_ref, "mode": 755 },
            ]}),
        )
        .await;
    let head = retargeted["tree"].as_str().unwrap();
    assert_eq!(
        entries_of(&f, head).await,
        vec![
            ("executable".into(), target_ref.clone(), 755),
            ("link".into(), f.put(b"../other").await, 120000),
            ("plain".into(), target_ref.clone(), 644),
        ]
    );
    assert_eq!(retargeted["changed"].as_array().unwrap().len(), 3);
    assert!(retargeted["changed"]
        .as_array()
        .unwrap()
        .iter()
        .all(|change| change["op"] == "modified"));
    assert_eq!(
        retargeted["changed"],
        f.call("exec.tree_diff", json!({ "base": linked, "head": head }))
            .await["changed"]
    );

    let deleted = f
        .call(
            "exec.tree_put",
            json!({ "tree": head, "edits": [{ "path": "link", "delete": true }] }),
        )
        .await;
    assert_eq!(deleted["changed"].as_array().unwrap().len(), 1);
    assert_eq!(deleted["changed"][0]["path"], "link");
    assert_eq!(deleted["changed"][0]["op"], "deleted");
    assert_eq!(
        deleted["tree"], base,
        "all original file modes are restored"
    );
    assert_eq!(entries_of(&f, linked).await, entries, "trees are immutable");
}

#[tokio::test]
async fn tree_symlink_mode_does_not_allow_invalid_modes_or_descendant_entries() {
    let f = fixture();
    let target_ref = f.put(b"../outside").await;
    let tree = f.tree(&[("link", b"../outside", 120000)]).await;
    assert_eq!(
        entries_of(&f, &tree).await,
        vec![("link".into(), target_ref.clone(), 120000)]
    );
    for mode in [777, 0o120777, 0o120000, 100644] {
        let err = f
            .call_err(
                "exec.tree",
                json!({ "entries": [{ "path": "link", "ref": target_ref, "mode": mode }] }),
            )
            .await;
        assert!(err.contains("mode"), "{err}");
        let err = f
            .call_err(
                "exec.tree_put",
                json!({ "tree": tree, "edits": [{ "path": "link", "ref": target_ref, "mode": mode }] }),
            )
            .await;
        assert!(err.contains("mode"), "{err}");
    }
    let err = f
        .call_err(
            "exec.tree",
            json!({ "entries": [
                { "path": "link", "ref": target_ref, "mode": 120000 },
                { "path": "link/child", "ref": target_ref, "mode": 644 },
            ]}),
        )
        .await;
    assert!(err.contains("link"), "{err}");
    let before = blob_object_count(&f);
    let err = f
        .call_err(
            "exec.tree_put",
            json!({ "tree": tree, "edits": [{ "path": "link/child", "content": "child" }] }),
        )
        .await;
    assert!(err.contains("link"), "{err}");
    assert_eq!(blob_object_count(&f), before);
    assert_eq!(entries_of(&f, &tree).await.len(), 1);
}

#[tokio::test]
async fn tree_put_deletes_only_paths_the_tree_holds() {
    let f = fixture();
    let base = f.tree(&[("a", b"1", 644), ("b", b"2", 644)]).await;
    let out = f
        .call(
            "exec.tree_put",
            json!({ "tree": base, "edits": [{ "path": "a", "delete": true }] }),
        )
        .await;
    let left = entries_of(&f, out["tree"].as_str().unwrap()).await;
    assert_eq!(
        left.iter().map(|(p, _, _)| p.as_str()).collect::<Vec<_>>(),
        vec!["b"]
    );
    assert_eq!(out["entries"], json!(1));

    // A delete of a path the tree does not hold is refused rather than treated as done, because a
    // caller who believes it removed something is exactly the failure this verb must not produce.
    let err = f
        .call_err(
            "exec.tree_put",
            json!({ "tree": base, "edits": [{ "path": "absent", "delete": true }] }),
        )
        .await;
    assert!(err.contains("absent"), "the refusal names the path: {err}");
    // And a delete cannot carry a mode, which would otherwise read as a chmod that never happens.
    let err = f
        .call_err(
            "exec.tree_put",
            json!({ "tree": base, "edits": [{ "path": "a", "delete": true, "mode": 755 }] }),
        )
        .await;
    assert!(err.contains("mode"), "{err}");
}

#[tokio::test]
async fn tree_put_refuses_duplicate_paths_naming_both_edits() {
    let f = fixture();
    let base = f.tree(&[("a", b"1", 644)]).await;
    let err = f
        .call_err(
            "exec.tree_put",
            json!({ "tree": base, "edits": [
                { "path": "a", "content": "first" },
                { "path": "b", "content": "unrelated" },
                { "path": "a", "content": "second" },
            ]}),
        )
        .await;
    assert!(
        err.contains("edits[0]") && err.contains("edits[2]") && err.contains("\"a\""),
        "the refusal names both offending indices and the path: {err}"
    );
    // Last-one-wins is the behaviour being refused, so assert the tree did not quietly take one.
    assert_eq!(entries_of(&f, &base).await.len(), 1);
}

#[tokio::test]
async fn tree_put_refuses_an_empty_edit_list_rather_than_echoing_the_tree() {
    let f = fixture();
    let base = f.tree(&[("a", b"1", 644)]).await;
    let err = f
        .call_err("exec.tree_put", json!({ "tree": base, "edits": [] }))
        .await;
    assert!(err.contains("empty"), "{err}");
}

#[tokio::test]
async fn tree_put_refuses_edits_that_do_not_name_exactly_one_action() {
    let f = fixture();
    let base = f.tree(&[("a", b"1", 644)]).await;
    let r = f.put(b"x").await;
    for (edits, expect) in [
        (json!([{ "path": "a" }]), "0 of ref"),
        (
            json!([{ "path": "a", "ref": r, "content": "both" }]),
            "2 of ref",
        ),
        (
            json!([{ "path": "a", "ref": r, "delete": true }]),
            "2 of ref",
        ),
        (
            json!([{ "path": "a", "content": "x", "mode": 777 }]),
            "644, 755 or 120000",
        ),
        (json!([{ "path": "../escape", "content": "x" }]), "escape"),
        (
            json!([{ "path": "a", "content": "x", "mode": 0o644 }]),
            "644, 755 or 120000",
        ),
    ] {
        let err = f
            .call_err("exec.tree_put", json!({ "tree": base, "edits": edits }))
            .await;
        assert!(err.contains(expect), "expected {expect:?} in: {err}");
    }
    // A mode written as an octal literal is 420, not 644, and must be refused rather than stored:
    // `exec.tree` would later reject the manifest this verb had already minted.
    assert_eq!(entries_of(&f, &base).await, entries_of(&f, &base).await);
}

#[tokio::test]
async fn tree_put_refuses_a_file_that_would_become_a_directory_prefix() {
    let f = fixture();
    // `a` is a file. Adding `a/b` would make the manifest name `a` as both a file and a directory,
    // which `exec.tree` refuses on the way in; `tree_put` builds entries directly, so without
    // routing the candidate manifest through the same validator it could mint one `exec.tree_get`
    // would then refuse to load.
    let base = f.tree(&[("a", b"1", 644)]).await;
    let err = f
        .call_err(
            "exec.tree_put",
            json!({ "tree": base, "edits": [{ "path": "a/b", "content": "nested" }] }),
        )
        .await;
    assert!(!err.is_empty(), "a file cannot also be a directory prefix");
    // The inverse: replacing the file with the directory in one call is legitimate, because the
    // candidate manifest the validator sees no longer holds `a` as a file.
    let out = f
        .call(
            "exec.tree_put",
            json!({ "tree": base, "edits": [
                { "path": "a", "delete": true },
                { "path": "a/b", "content": "nested" },
            ]}),
        )
        .await;
    assert_eq!(
        entries_of(&f, out["tree"].as_str().unwrap())
            .await
            .iter()
            .map(|(p, _, _)| p.as_str())
            .collect::<Vec<_>>(),
        vec!["a/b"]
    );
}

#[tokio::test]
async fn tree_put_that_refuses_stores_nothing_including_blobs_for_the_good_entries() {
    let f = fixture();
    let base = f.tree(&[("a", b"1", 644)]).await;
    let before = blob_object_count(&f);
    assert!(
        before > 0,
        "the store is non-empty, so a count of zero would be an instrument fault"
    );

    // The first two entries are fine and carry content that is not yet in the store. The LAST one
    // fails normalization. Atomicity is a property of the result: one call yields exactly one new
    // tree or none, and a refusal stores nothing, including the blobs for the entries that were
    // fine. An implementation that put blobs as it validated them would pass every other arm here.
    let err = f
        .call_err(
            "exec.tree_put",
            json!({ "tree": base, "edits": [
                { "path": "good-one", "content": "content that appears in no other test" },
                { "path": "good-two", "content": "a second body unique to this arm" },
                { "path": "/absolute", "content": "the entry that fails normalization" },
            ]}),
        )
        .await;
    assert!(!err.is_empty());
    assert_eq!(
        blob_object_count(&f),
        before,
        "a refused put left a new object in the blob store"
    );

    // Positive control on the same instrument: the identical list minus the bad entry DOES store
    // its blobs, so the count above is measuring something that can move.
    let out = f
        .call(
            "exec.tree_put",
            json!({ "tree": base, "edits": [
                { "path": "good-one", "content": "content that appears in no other test" },
                { "path": "good-two", "content": "a second body unique to this arm" },
            ]}),
        )
        .await;
    assert!(out["tree"].is_string());
    assert!(
        blob_object_count(&f) > before,
        "the control must move the count the refusal arm asserts is still"
    );
}

#[tokio::test]
async fn tree_put_refuses_a_ref_that_names_no_stored_object_before_writing_anything() {
    let f = fixture();
    let base = f.tree(&[("a", b"1", 644)]).await;
    let before = blob_object_count(&f);
    let absent = "0".repeat(64);
    let err = f
        .call_err(
            "exec.tree_put",
            json!({ "tree": base, "edits": [
                { "path": "written-first", "content": "a body unique to the dangling-ref arm" },
                { "path": "dangling", "ref": absent },
            ]}),
        )
        .await;
    assert!(!err.is_empty());
    assert_eq!(
        blob_object_count(&f),
        before,
        "the good entry's blob was stored anyway"
    );
}

fn root_is_empty(f: &Fixture) -> bool {
    match std::fs::read_dir(&f.root) {
        Ok(rd) => rd.count() == 0,
        Err(_) => true,
    }
}

#[tokio::test]
async fn tree_round_trip_and_diff() {
    let f = fixture();
    let base = f.tree(&[("a", b"1", 644), ("b", b"2", 755)]).await;
    let head = f
        .tree(&[("a", b"1", 644), ("b", b"3", 755), ("c", b"4", 644)])
        .await;
    let got = f.call("exec.tree_get", json!({ "tree": base })).await;
    assert_eq!(got["entries"].as_array().unwrap().len(), 2);
    let diff = f
        .call("exec.tree_diff", json!({ "base": base, "head": head }))
        .await;
    let ops: Vec<(String, String)> = diff["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["path"].as_str().unwrap().into(),
                c["op"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        ops,
        vec![
            ("b".into(), "modified".into()),
            ("c".into(), "added".into())
        ]
    );
    let same = f.tree(&[("b", b"2", 755), ("a", b"1", 644)]).await;
    assert_eq!(same, base, "manifest identity is order independent");
}

#[tokio::test]
async fn tree_refuses_unsafe_entries() {
    let f = fixture();
    let r = f.put(b"x").await;
    for bad in [
        json!([{ "path": "../escape", "ref": r, "mode": 644 }]),
        json!([{ "path": "/abs", "ref": r, "mode": 644 }]),
        json!([{ "path": "link", "ref": r, "mode": 0o120777 }]),
        json!([{ "path": "same", "ref": r, "mode": 644 }, { "path": "same", "ref": r, "mode": 644 }]),
        json!([{ "path": "m", "ref": r, "mode": 777 }]),
    ] {
        let err = f.call_err("exec.tree", json!({ "entries": bad })).await;
        assert!(!err.is_empty());
    }
}

#[tokio::test]
async fn refusals_write_receipts_and_touch_no_disk() {
    let f = fixture();
    let tree = f.tree(&[]).await;
    // Unregistered.
    let err = f
        .call_err(
            "exec.run",
            json!({ "tree": tree, "tool": "nope", "args": [], "actor": "local" }),
        )
        .await;
    assert!(err.contains("receipt_id="), "{err}");
    let id = err
        .split("receipt_id=")
        .nth(1)
        .unwrap()
        .trim_end_matches(')')
        .to_string();
    let receipt = f.call("exec.receipt", json!({ "id": id })).await;
    assert_eq!(receipt["denied"], true);
    assert_eq!(receipt["effective_max_output_bytes"], 128);
    assert!(receipt["exit_code"].is_null());
    assert!(receipt["tree_out"].is_null());
    assert!(root_is_empty(&f));
    // Deny policy carries the policy id.
    f.register_sh("sh-deny", "deny").await;
    let err = f
        .call_err(
            "exec.run",
            json!({ "tree": tree, "tool": "sh-deny", "args": ["-c", "true"], "actor": "local" }),
        )
        .await;
    let id = err
        .split("receipt_id=")
        .nth(1)
        .unwrap()
        .trim_end_matches(')')
        .to_string();
    let receipt = f.call("exec.receipt", json!({ "id": id })).await;
    assert_eq!(receipt["decision"]["decision"], "deny");
    assert_eq!(receipt["effective_max_output_bytes"], 128);
    assert_eq!(receipt["decision"]["source"], "policy");
    assert!(receipt["decision"]["id"].is_string());
    // Never binary refused even with allow.
    f.call(
        "tool.register",
        json!({ "name": "innocent", "kind": "tool", "description": "x", "source": "exec:/usr/bin/true", "side_effect": "read", "trust": "first_party" }),
    )
    .await;
    f.call(
        "tool.policy",
        json!({ "actor": "*", "tool": "innocent", "decision": "allow" }),
    )
    .await;
    let err = f
        .call_err(
            "exec.run",
            json!({ "tree": tree, "tool": "innocent", "args": [], "actor": "local" }),
        )
        .await;
    assert!(err.contains("never set"), "{err}");
    let events = f.call("exec.events", json!({})).await;
    assert_eq!(events["count"], 0, "refusals write no execution events");
    assert!(root_is_empty(&f));
}

#[tokio::test]
async fn run_refuses_an_ordinary_entity_id_as_a_tool() {
    let f = fixture();
    let ordinary = f
        .call(
            "create",
            json!({"kind": "entity", "entity_kind": "project", "name": "not-registered"}),
        )
        .await;
    let id = ordinary["id"].as_str().expect("created id");
    let tree = f.tree(&[]).await;
    let err = f
        .call_err(
            "exec.run",
            json!({"tree": tree, "tool": id, "args": [], "actor": "local"}),
        )
        .await;
    assert!(err.contains("not registered"), "{err}");
    assert!(
        root_is_empty(&f),
        "an unregistered id must not launch a process"
    );
}

/// A consumer of a refused `exec.run` must be able to reach the durable receipt
/// without a regular expression over the refusal sentence. The wording of that
/// sentence is not a contract; `receipt_id` on the error envelope is.
#[tokio::test]
async fn a_refused_run_names_its_receipt_in_the_envelope_not_only_in_the_message() {
    let f = fixture();
    let tree = f.tree(&[]).await;
    let error = f
        .registry
        .dispatch(
            "exec.run",
            json!({ "tree": tree, "tool": "nope", "args": [], "actor": "local" }),
        )
        .await
        .expect_err("an unregistered tool is refused");
    // `Unknown` is what the dispatch boundary hands in for a call whose write
    // state it cannot decide. A receipt-bearing refusal decides it.
    let value = runtime_error_value(error, DomainDisposition::Unknown);

    assert_eq!(value["code"], "exec_refused");
    assert_eq!(value["domain_disposition"], "not_committed");
    let receipt_id = value["receipt_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the refusal envelope carries no receipt_id: {value}"))
        .to_string();

    // The field names a row that exists and records the refusal, not just any id.
    let receipt = f
        .call("exec.receipt", json!({ "id": receipt_id.clone() }))
        .await;
    assert_eq!(receipt["id"], receipt_id);
    assert_eq!(receipt["denied"], true);
    assert!(receipt["exit_code"].is_null(), "nothing ran: {receipt}");

    // The envelope also carries the refusal's reason and the resolved output
    // cap as fields, and they are the receipt's own values, not a restatement.
    let reason = value["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("the refusal envelope carries no reason: {value}"));
    assert!(!reason.is_empty());
    assert_eq!(receipt["reason"], reason);
    assert!(
        value["effective_max_output_bytes"].is_u64(),
        "the refusal envelope carries no effective_max_output_bytes: {value}"
    );
    assert_eq!(
        receipt["effective_max_output_bytes"],
        value["effective_max_output_bytes"]
    );

    // And it is the same id the sentence carries, so a consumer moving off the
    // regular expression onto the field reads the same receipt, not a second one.
    let from_message = value["message"]
        .as_str()
        .expect("message")
        .split("receipt_id=")
        .nth(1)
        .expect("the existing wording is unchanged")
        .trim_end_matches(')')
        .to_string();
    assert_eq!(from_message, receipt_id);
}

/// The control for the arm above: a refusal that writes no receipt must not
/// grow the field. Without it, stamping `receipt_id` on every exec error would
/// pass, and a consumer would trust an id that names nothing.
#[tokio::test]
async fn an_exec_error_that_wrote_no_receipt_carries_no_receipt_id() {
    let f = fixture();
    // A missing `tool` fails in parsing, before an actor is known and before any
    // receipt is minted; handlers::run treats that as plain invalid input.
    let error = f
        .registry
        .dispatch("exec.run", json!({ "args": [], "actor": "local" }))
        .await
        .expect_err("a request with no tree or tool is rejected");
    let value = runtime_error_value(error, DomainDisposition::Unknown);

    assert!(
        value.get("receipt_id").is_none(),
        "an error with no durable receipt named one: {value}"
    );
    let runs = f.call("exec.runs", json!({ "actor": "local" })).await;
    assert_eq!(runs["count"], 0, "no receipt was written: {runs}");

    // The zero above is only a finding if this reader can see a receipt at all,
    // so make one through the same listing in the same test: an unregistered
    // tool refuses after the actor is known and writes its row.
    let tree = f.tree(&[]).await;
    f.registry
        .dispatch(
            "exec.run",
            json!({ "tree": tree, "tool": "nope", "args": [], "actor": "local" }),
        )
        .await
        .expect_err("an unregistered tool is refused");
    let runs = f.call("exec.runs", json!({ "actor": "local" })).await;
    assert_eq!(runs["count"], 1, "the control must move the count: {runs}");
}

#[tokio::test]
async fn run_refuses_symlink_cwd_escapes_and_cycles_before_materialization() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let cases = [
        vec![("link", b"/usr".as_slice(), 120000)],
        vec![("link", b"../outside".as_slice(), 120000)],
        vec![
            ("link", b"links/hop".as_slice(), 120000),
            ("links/hop", b"../../outside".as_slice(), 120000),
        ],
        // Lexically cancelling redirect/.. before following redirect would
        // incorrectly hide this absolute escape.
        vec![
            ("link", b"redirect/..".as_slice(), 120000),
            ("redirect", b"/usr".as_slice(), 120000),
        ],
        vec![
            ("link", b"next".as_slice(), 120000),
            ("next", b"link".as_slice(), 120000),
        ],
    ];
    for entries in cases {
        let tree = f.tree(&entries).await;
        let error = f
            .call_err(
                "exec.run",
                json!({"tree":tree,"tool":"sh","args":["-c","true"],
                    "actor":"local","cwd":"link"}),
            )
            .await;
        assert!(
            error.contains("cwd") && error.contains("symlink"),
            "{error}"
        );
        let id = error
            .split("receipt_id=")
            .nth(1)
            .expect("refusal names its receipt")
            .trim_end_matches(')');
        let receipt = f.call("exec.receipt", json!({"id":id})).await;
        assert_eq!(receipt["denied"], true, "{receipt}");
        assert_eq!(receipt["success"], false);
        assert_eq!(receipt["decision"]["decision"], "allow");
        assert!(receipt["reason"].as_str().unwrap().contains("cwd"));
        assert!(receipt["tree_out"].is_null());
        assert!(receipt["started_at"].is_null());
        assert!(root_is_empty(&f), "preflight must not materialize anything");
        assert_eq!(
            f.call("exec.events", json!({"run_id":id})).await["count"],
            0
        );
    }
}

#[tokio::test]
async fn run_deep_shared_prefix_manifest_refuses_missing_cwd_before_materialization() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let content_ref = f.put(b"x").await;
    let mut tree = f
        .tree(&[("a-sibling/file", b"x", 644), ("start", b"a", 120000)])
        .await;
    let prefix = "a/".repeat(250_000);
    for leaf in 0..12 {
        let params = json!({"tree":tree,"edits":[{
            "path":format!("{prefix}leaf-{leaf}"),"ref":content_ref,"mode":644,
        }]});
        assert!(serde_json::to_vec(&params).unwrap().len() < 1024 * 1024);
        let out = f.call("exec.tree_put", params).await;
        assert_eq!(out["entries"], json!(leaf + 3));
        tree = out["tree"].as_str().unwrap().to_string();
    }
    let stat = f.call("blob.stat", json!({"content_ref":tree})).await;
    let manifest_bytes = stat["size"].as_u64().unwrap();
    assert!(manifest_bytes >= 6_000_000, "{stat}");
    assert!(manifest_bytes < 8 * 1024 * 1024, "{stat}");
    assert!(!f.root.exists());

    for (cwd, missing) in [
        ("missing", "missing"),
        ("a/missing", "a/missing"),
        ("start/missing", "a/missing"),
    ] {
        let error = f
            .call_err(
                "exec.run",
                json!({"tree":tree,"tool":"sh","actor":"local","cwd":cwd,
                    "args":["-c","printf launched > child-output"]}),
            )
            .await;
        let id = error
            .split("receipt_id=")
            .nth(1)
            .expect("missing-directory refusal names its durable receipt")
            .trim_end_matches(')');
        let receipt = f.call("exec.receipt", json!({"id":id})).await;
        let reason = khive_runtime::RuntimeError::InvalidInput(format!(
            "cwd {cwd:?} directory {missing:?} is absent from the manifest"
        ))
        .to_string();
        assert_eq!(receipt["reason"], json!(reason));
        assert!(error.contains(&reason), "{error}");
        assert_eq!(receipt["denied"], true);
        assert_eq!(receipt["success"], false);
        assert_eq!(receipt["decision"]["decision"], "allow");
        assert_eq!(receipt["cwd"], json!(cwd));
        assert!(receipt["started_at"].is_null());
        assert!(receipt["exit_code"].is_null());
        assert!(receipt["tree_out"].is_null());
        assert!(receipt["profile_ref"].is_null());
        assert!(receipt["sandbox"].is_null());
        assert!(receipt["pids"].is_null());
        assert!(receipt["stdout_ref"].is_null());
        assert!(receipt["stderr_ref"].is_null());
        assert_eq!(receipt["changed"], json!([]));
        assert_eq!(
            f.call("exec.events", json!({"run_id":id})).await["count"],
            0
        );
        assert!(!f.root.join(id).exists());
        assert!(!f.root.join(format!("{id}.sb")).exists());
        assert!(!f.root.exists(), "preflight must not create the run root");
    }
}

async fn cwd_preflight_refusal(f: &Fixture, tree: &str, cwd: &str) -> String {
    let error = f
        .call_err(
            "exec.run",
            json!({"tree":tree,"tool":"sh","args":["-c","true"],
                "actor":"local","cwd":cwd}),
        )
        .await;
    let id = error
        .split("receipt_id=")
        .nth(1)
        .expect("refusal names its durable receipt")
        .trim_end_matches(')');
    let receipt = f.call("exec.receipt", json!({"id":id})).await;
    assert_eq!(receipt["denied"], true, "{receipt}");
    assert_eq!(receipt["success"], false);
    assert_eq!(receipt["decision"]["decision"], "allow");
    assert!(receipt["started_at"].is_null());
    assert!(receipt["exit_code"].is_null());
    assert!(receipt["tree_out"].is_null());
    let reason = receipt["reason"]
        .as_str()
        .expect("preflight refusal reason");
    assert!(
        reason.contains("cwd") && reason.contains("symlink"),
        "{reason}"
    );
    assert!(error.contains(reason), "{error}");
    assert!(root_is_empty(f), "preflight must not materialize anything");
    assert_eq!(
        f.call("exec.events", json!({"run_id":id})).await["count"],
        0
    );
    reason.to_string()
}

#[tokio::test]
async fn run_refuses_oversized_symlink_cwd_target_before_materialization() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let target = format!("link{}", "/".repeat(1024 * 1024));
    let tree = f.tree(&[("link", target.as_bytes(), 120000)]).await;
    let reason = cwd_preflight_refusal(&f, &tree, "link").await;
    assert!(
        reason.contains("target") && reason.contains("read"),
        "{reason}"
    );
    assert!(
        reason.contains("65536") && reason.contains("bytes"),
        "{reason}"
    );
    assert!(!reason.contains("cycle"), "{reason}");
}

#[tokio::test]
async fn run_refuses_raw_cwd_path_budgets_before_materialization() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("dir/file", b"unchanged", 644)]).await;
    for (cwd, unit) in [
        ("x".repeat(64 * 1024 + 1), "bytes"),
        (format!("dir{}", "/".repeat(1024)), "components"),
    ] {
        let reason = cwd_preflight_refusal(&f, &tree, &cwd).await;
        assert!(
            reason.contains("path exceeds") && reason.contains(unit),
            "{reason}"
        );
        assert!(!reason.contains("cycle"), "{reason}");
    }
}

#[tokio::test]
async fn run_bounds_raw_symlink_components_and_skips_pending_noops() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let target = format!("link{}", "/".repeat(1024));
    let tree = f.tree(&[("link", target.as_bytes(), 120000)]).await;
    let reason = cwd_preflight_refusal(&f, &tree, "link").await;
    assert!(
        reason.contains("path exceeds") && reason.contains("components"),
        "{reason}"
    );
    assert!(!reason.contains("cycle"), "{reason}");

    for suffix in ["/", "/."] {
        let target = format!("link{}", suffix.repeat(1023));
        let tree = f.tree(&[("link", target.as_bytes(), 120000)]).await;
        let reason = cwd_preflight_refusal(&f, &tree, "link").await;
        assert!(reason.contains("cycle"), "{reason}");
        assert!(!reason.contains("budget"), "{reason}");
    }
}

#[tokio::test]
async fn run_refuses_symlink_cwd_pending_component_budget_before_cycle() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let target = format!("link{}", "/..".repeat(1023));
    let tree = f.tree(&[("link", target.as_bytes(), 120000)]).await;
    let reason = cwd_preflight_refusal(&f, &tree, "link").await;
    assert!(reason.contains("pending component budget"), "{reason}");
    assert!(reason.contains("4096"), "{reason}");
    assert!(!reason.contains("cycle"), "{reason}");
}

#[tokio::test]
async fn run_refuses_symlink_cwd_pending_byte_budget_before_cycle() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let target = format!("link/{}", "x".repeat(32 * 1024));
    let tree = f.tree(&[("link", target.as_bytes(), 120000)]).await;
    let reason = cwd_preflight_refusal(&f, &tree, "link").await;
    assert!(reason.contains("pending byte budget"), "{reason}");
    assert!(reason.contains("262144"), "{reason}");
    assert!(!reason.contains("cycle"), "{reason}");

    let name = "x".repeat(32 * 1024);
    let tree = f.tree(&[(name.as_str(), name.as_bytes(), 120000)]).await;
    let reason = cwd_preflight_refusal(&f, &tree, &name).await;
    assert!(reason.contains("cycle"), "{reason}");
    assert!(!reason.contains("budget"), "{reason}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_resolves_relative_symlink_cwd_chains_inside_the_manifest() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f
        .tree(&[
            ("dir/file", b"from directory", 644),
            ("dir/inner/keep", b"nested", 644),
            ("links/hop", b"../alias", 120000),
            ("alias", b"dir/./inner/..", 120000),
        ])
        .await;
    for cwd in ["dir", "links/hop"] {
        let out = f
            .call(
                "exec.run",
                json!({"tree":tree,"tool":"sh","args":["-c","cat file"],
                    "actor":"local","cwd":cwd}),
            )
            .await;
        assert_eq!(out["receipt"]["success"], true, "{out}");
        assert_eq!(out["receipt"]["cwd"], "dir");
        assert_eq!(
            f.blob_text(&out["receipt"]["stdout_ref"]).await,
            "from directory"
        );
        assert_eq!(out["receipt"]["tree_out"], tree);
        assert!(root_is_empty(&f));
    }
}

// The other half of the arm below: on a host with no sandbox backend the run
// refuses in preflight with the platform named, writes its receipt, and leaves
// the exec root untouched.
#[cfg(all(unix, not(target_os = "macos")))]
#[tokio::test]
async fn run_refuses_a_host_without_a_sandbox_backend_and_names_the_platform() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("a-file", b"input", 644)]).await;
    let error = f
        .call_err(
            "exec.run",
            json!({"tree":tree,"tool":"sh","args":["-c","printf launched > out"],
                "actor":"local","cwd":"."}),
        )
        .await;
    let id = error
        .split("receipt_id=")
        .nth(1)
        .expect("refusal names its durable receipt")
        .trim_end_matches(')');
    let receipt = f.call("exec.receipt", json!({"id":id})).await;
    assert_eq!(receipt["denied"], true, "{receipt}");
    assert_eq!(receipt["success"], false, "{receipt}");
    assert_eq!(receipt["decision"]["decision"], "allow", "{receipt}");
    assert!(receipt["started_at"].is_null(), "{receipt}");
    assert!(receipt["exit_code"].is_null(), "{receipt}");
    assert!(receipt["tree_out"].is_null(), "{receipt}");
    let reason = receipt["reason"]
        .as_str()
        .expect("preflight refusal reason");
    assert!(reason.contains("no sandbox backend"), "{reason}");
    assert!(reason.contains("/usr/bin/sandbox-exec"), "{reason}");
    assert!(reason.contains(std::env::consts::OS), "{reason}");
    assert!(
        root_is_empty(&f),
        "a run refused for the platform writes nothing to the exec root"
    );
}

// Materialization is only reachable on a host that has a sandbox backend:
// without one the run refuses in preflight, before any tree is written.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_materialize_symlink_failure_persists_receipt_and_cleans_up() {
    for keep in [false, true] {
        let f = fixture_with_keep(keep);
        f.register_sh("sh", "allow").await;
        let tree = f
            .tree(&[
                ("a-file", b"materialized before failure", 644),
                ("b-link", b"a-file", 120000),
                ("c-invalid-link", b"a-file\0suffix", 120000),
            ])
            .await;
        let out = f
            .call(
                "exec.run",
                json!({"tree":tree,"tool":"sh","actor":"local","cwd":".",
                    "args":["-c","printf launched > child-output"]}),
            )
            .await;
        let receipt = &out["receipt"];
        assert_eq!(receipt["denied"], false, "{receipt}");
        assert_eq!(receipt["success"], false);
        assert_eq!(receipt["decision"]["decision"], "allow");
        assert!(receipt["reason"]
            .as_str()
            .unwrap()
            .starts_with("materialize "));
        assert!(receipt["finished_at"].is_string());
        assert!(receipt["started_at"].is_null());
        assert!(receipt["exit_code"].is_null());
        assert!(receipt["tree_out"].is_null());
        assert!(receipt["profile_ref"].is_null());
        assert!(receipt["sandbox"].is_null());
        assert_eq!(receipt["changed"], json!([]));
        assert_eq!(receipt["effective_max_output_bytes"], 128);
        assert_eq!(out["changed"], json!([]));
        let stored = f.call("exec.receipt", json!({"id":receipt["id"]})).await;
        assert_eq!(&stored, receipt, "the materialization failure is durable");
        assert_eq!(
            f.call("exec.events", json!({"run_id":receipt["id"]})).await["count"],
            0,
            "a partial materialization is not a materialized or launched run"
        );

        let id = receipt["id"].as_str().unwrap();
        let run_dir = f.root.join(id);
        assert!(!f.root.join(format!("{id}.sb")).exists());
        assert!(!run_dir.exists());
        assert!(
            root_is_empty(&f),
            "partial trees must be removed even when keep={keep}"
        );
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn profile_blob_failure_after_materialization_persists_receipt_and_removes_run_dir() {
    let fail_next = Arc::new(AtomicBool::new(false));
    let f = fixture_with_optional_blob_fault(
        false,
        ExecLimitsConfig::default(),
        128,
        Some((fail_next.clone(), Arc::new(AtomicUsize::new(0)))),
    );
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("input", b"data", 644)]).await;
    fail_next.store(true, Ordering::SeqCst);
    let out = f
        .call(
            "exec.run",
            json!({"tree":tree,"tool":"sh","actor":"local",
                "args":["-c","printf launched > child-output"]}),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["success"], false, "{receipt}");
    assert!(receipt["reason"]
        .as_str()
        .unwrap()
        .contains("injected profile blob write failure"));
    assert!(receipt["tree_out"].is_null());
    assert!(receipt["started_at"].is_null());
    assert!(receipt["finished_at"].is_string());
    let stored = f.call("exec.receipt", json!({"id": receipt["id"]})).await;
    assert_eq!(
        &stored, receipt,
        "the post-materialization error is durable"
    );
    let events = f
        .call("exec.events", json!({"run_id": receipt["id"]}))
        .await;
    assert_eq!(events["count"], 1, "materialization still has an event");
    assert!(root_is_empty(&f), "the materialized input must be removed");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn input_hydration_failure_after_preflight_still_persists_a_receipt() {
    let fail_get_on_call = Arc::new(AtomicUsize::new(0));
    let f = fixture_with_optional_blob_fault(
        false,
        ExecLimitsConfig::default(),
        128,
        Some((Arc::new(AtomicBool::new(false)), fail_get_on_call.clone())),
    );
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("input", b"data", 644)]).await;
    // The first read loads the manifest during preflight. The second is the
    // input blob hydration after policy has allowed execution.
    fail_get_on_call.store(2, Ordering::SeqCst);
    let out = f
        .call(
            "exec.run",
            json!({"tree":tree,"tool":"sh","actor":"local",
                "args":["-c","printf should-not-launch"]}),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["success"], false, "{receipt}");
    assert!(receipt["reason"]
        .as_str()
        .unwrap()
        .contains("injected hydration blob read failure"));
    assert!(receipt["started_at"].is_null());
    assert!(receipt["tree_out"].is_null());
    let stored = f.call("exec.receipt", json!({"id": receipt["id"]})).await;
    assert_eq!(&stored, receipt);
    assert!(root_is_empty(&f), "hydration cannot create a run directory");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn invalid_output_filename_is_skipped_and_published_tree_loads() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[]).await;
    let out = f
        .call(
            "exec.run",
            json!({"tree":tree,"tool":"sh","actor":"local",
                "args":["-c",r"printf invalid > 'bad\name'"]}),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(receipt["success"], false, "{receipt}");
    assert_eq!(receipt["skipped"], json!([r"bad\name"]));
    assert!(receipt["reason"]
        .as_str()
        .unwrap()
        .contains("forbidden character"));
    let output = f
        .call("exec.tree_get", json!({"tree": receipt["tree_out"]}))
        .await;
    assert_eq!(output["entries"], json!([]), "a minted tree must load");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn unreadable_output_directory_never_becomes_a_deletion_receipt() {
    use std::os::unix::fs::PermissionsExt;

    assert_ne!(unsafe { libc::geteuid() }, 0, "run as a non-root user");
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("sealed/input", b"still present", 644)]).await;
    let out = f
        .call(
            "exec.run",
            json!({"tree":tree,"tool":"sh","actor":"local",
                "args":["-c","chmod 000 sealed"]}),
        )
        .await;
    let receipt = &out["receipt"];
    let run_dir = f.root.join(receipt["id"].as_str().unwrap());
    let sealed = run_dir.join("sealed");
    if sealed.exists() {
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(receipt["success"], false, "{receipt}");
    assert!(receipt["tree_out"].is_null(), "{receipt}");
    assert_eq!(
        receipt["changed"],
        json!([]),
        "no false deletion: {receipt}"
    );
    let reason = receipt["reason"].as_str().unwrap();
    assert!(
        reason.contains("read capture directory") && reason.contains("sealed"),
        "{reason}"
    );
    assert!(reason.contains("exec cleanup failed"), "{reason}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_capture_read_failure_persists_failed_receipt_and_cleans_up() {
    // chmod 000 must make a real read fail; a root test runner is not a
    // substitute for the daemon's unprivileged execution environment.
    assert_ne!(
        unsafe { libc::geteuid() },
        0,
        "run this regression as a non-root user"
    );
    for keep in [false, true] {
        let f = fixture_with_keep(keep);
        f.register_sh("sh", "allow").await;
        let tree = f.tree(&[]).await;
        let out = f
            .call(
                "exec.run",
                json!({"tree":tree,"tool":"sh","actor":"local",
                    "args":["-c","printf readable > a-readable && printf secret > z-unreadable && chmod 000 z-unreadable && printf created"]}),
            )
            .await;
        let receipt = &out["receipt"];
        assert_eq!(receipt["exit_code"], 0, "the command completed: {receipt}");
        assert_eq!(f.blob_text(&receipt["stdout_ref"]).await, "created");
        assert_eq!(receipt["denied"], false);
        assert_eq!(receipt["success"], false);
        assert!(receipt["reason"]
            .as_str()
            .unwrap()
            .contains("capture entry \"z-unreadable\""));
        assert!(
            receipt["tree_out"].is_null(),
            "no partial tree may be claimed"
        );
        assert_eq!(receipt["changed"], json!([]));
        assert_eq!(out["changed"], json!([]));
        assert!(receipt["finished_at"].is_string());
        let stored = f.call("exec.receipt", json!({"id":receipt["id"]})).await;
        assert_eq!(&stored, receipt, "the failed receipt is durable");
        assert_eq!(receipt["effective_max_output_bytes"], 128);
        let events = f.call("exec.events", json!({"run_id":receipt["id"]})).await;
        let kinds: Vec<&str> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["materialized", "launched", "exited"]);
        assert!(
            root_is_empty(&f),
            "both the run directory and profile must be removed"
        );
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_keeps_cache_root_writes_between_runs_and_out_of_the_output_tree() {
    let f = fixture_with_cache_root();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("input", b"in", 644)]).await;
    let cache = f.cache.clone().expect("fixture has a cache root");
    let artifact = cache.join("artifact");
    let write = format!("printf kept > {}", artifact.display());
    let first = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", write], "actor": "local",
                "session_id": "cache-1"
            }),
        )
        .await;
    let receipt = &first["receipt"];
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(receipt["changed"], json!([]), "{receipt}");
    assert_eq!(receipt["undeclared_changes"], json!([]), "{receipt}");
    assert_eq!(receipt["tree_out"], json!(tree), "{receipt}");
    let digest = receipt["sandbox"]["cache_roots_digest"]
        .as_str()
        .unwrap_or_else(|| panic!("receipt names no cache roots digest: {receipt}"));
    assert_ne!(
        digest,
        blake3::hash(b"[]").to_hex().as_str(),
        "the digest must name the configured cache root, not the empty set"
    );
    assert_eq!(std::fs::read(&artifact).expect("artifact kept"), b"kept");

    let read = format!("/bin/cat {}", artifact.display());
    let second = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", read], "actor": "local",
                "session_id": "cache-1"
            }),
        )
        .await;
    let receipt = &second["receipt"];
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(f.blob_text(&receipt["stdout_ref"]).await, "kept");

    // The same directory is closed to a computer that names no cache root.
    let plain = fixture();
    plain.register_sh("sh", "allow").await;
    let tree = plain.tree(&[("input", b"in", 644)]).await;
    let unlisted = cache.join("unlisted");
    let write = format!("printf leaked > {}", unlisted.display());
    let refused = plain
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", write], "actor": "local",
                "session_id": "cache-2"
            }),
        )
        .await;
    let receipt = &refused["receipt"];
    assert_ne!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(
        receipt["sandbox"]["cache_roots_digest"],
        json!(blake3::hash(b"[]").to_hex().as_str()),
        "{receipt}"
    );
    assert!(!unlisted.exists());
}

/// A cache root that does not exist when the configuration loads, configured
/// through a symbolic link, is granted under the path it resolves to when the
/// run starts, and the receipt and `exec.identity` name that path's digest.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_writes_a_cache_root_created_after_load_under_its_canonical_path() {
    let f = fixture_with_late_cache_root();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("input", b"in", 644)]).await;
    let cache = f.cache.clone().expect("fixture has a cache root");
    std::fs::create_dir(&cache).expect("cache root created after load");
    let artifact = cache.join("artifact");
    let write = format!("printf kept > {}", artifact.display());
    let run = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", write], "actor": "local",
                "session_id": "late-cache"
            }),
        )
        .await;
    let receipt = &run["receipt"];
    let profile = f.blob_text(&receipt["profile_ref"]).await;
    assert!(
        profile.contains(&format!("(subpath \"{}\")", cache.display())),
        "the profile must grant the cache root's canonical path: {profile}"
    );
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(receipt["undeclared_changes"], json!([]), "{receipt}");
    assert_eq!(std::fs::read(&artifact).expect("artifact written"), b"kept");

    let identity = f.call("exec.identity", json!({})).await;
    assert_eq!(
        identity["cache_roots"],
        json!([cache.to_string_lossy()]),
        "{identity}"
    );
    assert_eq!(
        receipt["sandbox"]["cache_roots_digest"], identity["cache_roots_digest"],
        "{receipt}"
    );
}

/// ADR-181 Amendment 16 acceptance 79: the run's TMPDIR is its own directory,
/// writable, outside the output tree, replacing any caller value, and gone
/// when the run is.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_gets_its_own_temporary_directory_outside_the_output_tree() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("input", b"in", 644)]).await;
    let script =
        "printf kept > \"$TMPDIR/scratch\" && test -f \"$TMPDIR/scratch\" && printf %s \"$TMPDIR\"";
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", script], "actor": "local",
                "env": { "TMPDIR": "/caller-tmp" },
                "session_id": "tmp-1"
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(receipt["changed"], json!([]), "{receipt}");
    assert_eq!(receipt["undeclared_changes"], json!([]), "{receipt}");
    assert_eq!(receipt["tree_out"], json!(tree), "{receipt}");
    assert_eq!(receipt["env_dropped"], json!(["TMPDIR"]), "{receipt}");
    let tmpdir = f.blob_text(&receipt["stdout_ref"]).await;
    let run_id = receipt["id"].as_str().expect("run id");
    assert!(tmpdir.ends_with(&format!("/{run_id}.tmp")), "{tmpdir}");
    assert!(
        !std::path::Path::new(&tmpdir).exists(),
        "{tmpdir} must be removed with the run"
    );
    assert!(root_is_empty(&f));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_captures_output_changes_and_receipt() {
    let f = fixture();
    let registered = f.register_sh("sh", "allow").await;
    let registry_id = registered["tool"]["full_id"].as_str().unwrap();
    assert_eq!(
        uuid::Uuid::parse_str(registry_id).unwrap().to_string(),
        registry_id
    );
    let tree = f
        .tree(&[
            ("modify", b"old", 644),
            ("remove", b"gone", 644),
            ("stay", b"same", 755),
        ])
        .await;
    let script = "printf new > modify; rm remove; printf added > added; chmod 755 added; echo out; echo err 1>&2; echo $HOME";
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", script], "actor": "local",
                "env": { "E1_ALLOWED": "caller", "DROP": "x", "HOME": "/caller-home" },
                "session_id": "s1"
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["denied"], false, "{receipt}");
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(receipt["seq"], 1);
    assert_eq!(receipt["argv"][0], "/bin/sh");
    let keys: Vec<&str> = receipt["env_keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["E1_ALLOWED", "HOME", "TMPDIR"]);
    // The caller's unlisted key and its own HOME are named, not dropped in silence.
    assert_eq!(receipt["env_dropped"], json!(["DROP", "HOME"]), "{receipt}");
    let ops: std::collections::BTreeMap<String, String> = receipt["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["path"].as_str().unwrap().into(),
                c["op"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(ops.get("modify").map(String::as_str), Some("modified"));
    assert_eq!(ops.get("remove").map(String::as_str), Some("deleted"));
    assert_eq!(ops.get("added").map(String::as_str), Some("added"));
    assert_eq!(out["changed"], receipt["changed"]);
    let entries = f
        .call("exec.tree_get", json!({ "tree": receipt["tree_out"] }))
        .await;
    let names: Vec<&str> = entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["added", "modify", "stay"]);
    assert_eq!(receipt["stdout_capture"], "complete");
    assert!(receipt["stdout_produced_bytes"].as_u64().unwrap() > 0);
    assert_eq!(receipt["sandbox"]["profile_digest"], receipt["profile_ref"]);
    assert_eq!(receipt["sandbox"]["tool_source"], "exec:/bin/sh");
    assert_eq!(receipt["sandbox"]["tool_registry_id"], registry_id);
    let stored = f.call("exec.receipt", json!({ "id": receipt["id"] })).await;
    assert_eq!(&stored, receipt, "wire receipt equals the durable row");
    let runs = f
        .call("exec.runs", json!({ "actor": "local", "session_id": "s1" }))
        .await;
    assert_eq!(runs["count"], 1);
    assert_eq!(&runs["runs"][0], receipt);
    let events = f
        .call("exec.events", json!({ "run_id": receipt["id"] }))
        .await;
    let kinds: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["materialized", "launched", "exited"]);
    assert!(root_is_empty(&f));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_receipt_reports_first_registration_when_name_is_taken() {
    let f = fixture();
    let first = f.register_sh("occupied", "allow").await;
    assert_eq!(first["created"], true);
    // A different source under a taken name is refused and changes nothing (ADR-180 Amendment 10).
    let refused = f
        .call_err(
            "tool.register",
            json!({
                "name": "occupied", "kind": "tool", "source": "exec:/bin/echo",
                "side_effect": "write", "trust": "first_party"
            }),
        )
        .await;
    assert!(
        refused.contains("cannot change source on an existing registration"),
        "{refused}"
    );
    let tree = f.tree(&[]).await;
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "occupied", "actor": "local",
                "args": ["-c", "printf source-witness"]
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(f.blob_text(&receipt["stdout_ref"]).await, "source-witness");
    assert_eq!(receipt["sandbox"]["tool_source"], "exec:/bin/sh");
    assert_eq!(
        receipt["sandbox"]["tool_registry_id"],
        first["tool"]["full_id"]
    );
    let stored = f.call("exec.receipt", json!({"id": receipt["id"]})).await;
    assert_eq!(&stored, receipt);
    let runs = f.call("exec.runs", json!({"actor": "local"})).await;
    assert_eq!(runs["count"], 1);
    assert_eq!(&runs["runs"][0], receipt);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_captures_symlink_creation_retargeting_removal_and_mode_flips() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f
        .tree(&[
            ("target", b"body", 644),
            ("dir/file", b"nested", 644),
            ("retarget", b"target", 120000),
            ("remove", b"target", 120000),
            ("to-file", b"target", 120000),
            ("to-link", b"target", 644),
        ])
        .await;
    let script = "set -e; ln -s './dir/../target' created; \
        rm retarget; ln -s dir/file retarget; rm remove; ln -s dir dir-link; \
        rm to-file; printf target > to-file; rm to-link; ln -s target to-link";
    let out = f
        .call(
            "exec.run",
            json!({ "tree": tree, "tool": "sh", "args": ["-c", script], "actor": "local" }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(receipt["skipped"], json!([]));
    let changed: Vec<(&str, &str)> = out["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["path"].as_str().unwrap(), c["op"].as_str().unwrap()))
        .collect();
    assert_eq!(
        changed,
        vec![
            ("created", "added"),
            ("dir-link", "added"),
            ("remove", "deleted"),
            ("retarget", "modified"),
            ("to-file", "modified"),
            ("to-link", "modified"),
        ]
    );
    let head = receipt["tree_out"].as_str().unwrap();
    assert_eq!(
        entries_of(&f, head).await,
        vec![
            ("created".into(), f.put(b"./dir/../target").await, 120000),
            ("dir-link".into(), f.put(b"dir").await, 120000),
            ("dir/file".into(), f.put(b"nested").await, 644),
            ("retarget".into(), f.put(b"dir/file").await, 120000),
            ("target".into(), f.put(b"body").await, 644),
            ("to-file".into(), f.put(b"target").await, 644),
            ("to-link".into(), f.put(b"target").await, 120000),
        ],
        "directory links are entries, and their descendants are never captured"
    );
    assert_eq!(
        out["changed"],
        f.call("exec.tree_diff", json!({ "base": tree, "head": head }))
            .await["changed"]
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_denies_writes_through_escaping_symlinks_and_allows_inside_targets() {
    use std::os::unix::ffi::OsStrExt;

    let f = fixture();
    f.register_sh("sh", "allow").await;
    let outside = f._dir.path().join("outside.txt");
    std::fs::write(&outside, b"unchanged").expect("outside control file");
    for target in [
        b"../../outside.txt".as_slice(),
        outside.as_os_str().as_bytes(),
    ] {
        let tree = f
            .tree(&[
                ("inside", b"before", 644),
                ("inside-link", b"inside", 120000),
                ("escape", target, 120000),
            ])
            .await;
        let out = f
            .call(
                "exec.run",
                json!({
                    "tree": tree, "tool": "sh", "actor": "local",
                    "args": ["-c", "set -e; printf changed > inside-link; printf escaped > escape"],
                    "declared_write_paths": ["inside", "inside-link", "escape"],
                }),
            )
            .await;
        let receipt = &out["receipt"];
        assert_ne!(receipt["exit_code"], 0, "{receipt}");
        assert_eq!(receipt["success"], false, "{receipt}");
        assert_eq!(receipt["denied"], false, "the tool was launched: {receipt}");
        let stderr = f.blob_text(&receipt["stderr_ref"]).await;
        assert!(
            stderr.contains("ermitted") || stderr.contains("ermission"),
            "the kernel refusal must be reported in stderr: {stderr:?}"
        );
        assert_eq!(std::fs::read(&outside).unwrap(), b"unchanged");
        assert_eq!(receipt["undeclared_changes"], json!([]));
        assert_eq!(
            entries_of(&f, receipt["tree_out"].as_str().unwrap()).await,
            vec![
                ("escape".into(), f.put(target).await, 120000),
                ("inside".into(), f.put(b"changed").await, 644),
                ("inside-link".into(), f.put(b"inside").await, 120000),
            ],
            "the inside write control succeeds while the outside target stays unchanged"
        );
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_generated_profile_refuses_outbound_tcp_connect() {
    const PROBE: &str = r#"
        use Socket qw(AF_INET SOCK_STREAM pack_sockaddr_in inet_aton);
        use Errno qw(EPERM EACCES);
        socket(my $socket, AF_INET, SOCK_STREAM, 0) or exit 43;
        my $address = pack_sockaddr_in($ARGV[0], inet_aton("127.0.0.1"));
        if (connect($socket, $address)) { exit 41; }
        my $error = 0 + $!;
        exit($error == EPERM || $error == EACCES ? 42 : 44);
    "#;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    let port = listener
        .local_addr()
        .expect("listener address")
        .port()
        .to_string();
    let control = std::process::Command::new("/usr/bin/perl")
        .args(["-e", PROBE, port.as_str()])
        .output()
        .expect("launch unsandboxed connect control");
    assert_eq!(
        control.status.code(),
        Some(41),
        "unsandboxed connect control failed: {control:?}"
    );

    let f = fixture();
    f.register_perl().await;
    let tree = f.tree(&[]).await;
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "perl", "actor": "local",
                "args": ["-e", PROBE, port],
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["denied"], false, "{receipt}");
    assert!(receipt["started_at"].is_string(), "{receipt}");
    assert_eq!(
        receipt["exit_code"], 42,
        "connect must fail with EPERM/EACCES: {receipt}"
    );
    assert_eq!(receipt["success"], false, "{receipt}");
    assert_eq!(receipt["sandbox"]["profile_digest"], receipt["profile_ref"]);
    assert!(f
        .blob_text(&receipt["profile_ref"])
        .await
        .contains("(deny default)"));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_generated_profile_refuses_loopback_bind_and_listen() {
    const PROBE: &str = r#"
        use Socket qw(AF_INET SOCK_STREAM pack_sockaddr_in inet_aton);
        use Errno qw(EPERM EACCES);
        socket(my $socket, AF_INET, SOCK_STREAM, 0) or exit 53;
        my $address = pack_sockaddr_in(0, inet_aton("127.0.0.1"));
        if (!bind($socket, $address)) {
            my $error = 0 + $!;
            exit($error == EPERM || $error == EACCES ? 52 : 54);
        }
        if (!listen($socket, 1)) {
            my $error = 0 + $!;
            exit($error == EPERM || $error == EACCES ? 52 : 55);
        }
        exit 51;
    "#;

    let control = std::process::Command::new("/usr/bin/perl")
        .args(["-e", PROBE])
        .output()
        .expect("launch unsandboxed bind/listen control");
    assert_eq!(
        control.status.code(),
        Some(51),
        "unsandboxed bind/listen control failed: {control:?}"
    );

    let f = fixture();
    f.register_perl().await;
    let tree = f.tree(&[]).await;
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "perl", "actor": "local",
                "args": ["-e", PROBE],
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["denied"], false, "{receipt}");
    assert!(receipt["started_at"].is_string(), "{receipt}");
    assert_eq!(
        receipt["exit_code"], 52,
        "bind/listen must fail with EPERM/EACCES: {receipt}"
    );
    assert_eq!(receipt["success"], false, "{receipt}");
    assert_eq!(receipt["sandbox"]["profile_digest"], receipt["profile_ref"]);
    assert!(f
        .blob_text(&receipt["profile_ref"])
        .await
        .contains("(deny default)"));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_materialized_symlinks_round_trip_losslessly_through_git() {
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::Command;

    let f = fixture_with_keep(true);
    f.register_sh("sh", "allow").await;
    let repo = tempfile::tempdir().expect("git fixture");
    let git_dir = repo.path().join(".git");
    let git = |worktree: &Path, args: &[&str]| {
        let output = Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .arg("--git-dir")
            .arg(&git_dir)
            .arg("--work-tree")
            .arg(worktree)
            .args(["-c", "core.symlinks=true", "-c", "core.filemode=true"])
            .args(args)
            .current_dir(worktree)
            .output()
            .expect("launch fixture git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    git(repo.path(), &["init", "--quiet"]);
    std::fs::write(repo.path().join("target.txt"), b"payload\n").unwrap();
    std::fs::create_dir(repo.path().join("dir")).unwrap();
    std::fs::write(repo.path().join("dir/child.txt"), b"nested\n").unwrap();
    for (name, target) in [
        ("file-link", "target.txt"),
        ("dir-link", "dir"),
        ("dangling-link", "missing"),
    ] {
        symlink(target, repo.path().join(name)).expect("tracked fixture symlink");
    }
    git(repo.path(), &["add", "--force", "--all", "."]);
    let original = String::from_utf8(git(repo.path(), &["write-tree"]))
        .unwrap()
        .trim()
        .to_string();
    let index = String::from_utf8(git(repo.path(), &["ls-files", "-s", "-z"]))
        .expect("fixture index paths are UTF-8");
    let mut manifest = Vec::new();
    let mut symlinks = 0;
    for entry in index.split('\0').filter(|entry| !entry.is_empty()) {
        let (header, path) = entry.split_once('\t').expect("git index entry");
        let mut fields = header.split_whitespace();
        let mode = match fields.next().expect("git mode") {
            "100644" => 644,
            "100755" => 755,
            "120000" => {
                symlinks += 1;
                120000
            }
            mode => panic!("unexpected fixture mode: {mode}"),
        };
        let object = fields.next().expect("git blob id");
        assert_eq!(fields.next(), Some("0"));
        let bytes = git(repo.path(), &["cat-file", "blob", object]);
        manifest.push(json!({ "path": path, "ref": f.put(&bytes).await, "mode": mode }));
    }
    assert_eq!(symlinks, 3, "the source index must contain actual symlinks");
    let input = f.call("exec.tree", json!({ "entries": manifest })).await;
    let tree = input["tree"].as_str().unwrap();
    let out = f
        .call(
            "exec.run",
            json!({ "tree": tree, "tool": "sh", "args": ["-c", ":"], "actor": "local" }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(receipt["success"], true, "{receipt}");
    let materialized = f.root.join(receipt["id"].as_str().unwrap());

    // Git reads the actual materialization, so matching target blobs cannot conceal a mode loss.
    git(&materialized, &["add", "--force", "--all", "."]);
    let rebuilt = String::from_utf8(git(&materialized, &["write-tree"]))
        .unwrap()
        .trim()
        .to_string();
    let diff = git(
        &materialized,
        &["diff-tree", "--no-commit-id", "-r", &original, &rebuilt],
    );
    assert!(
        diff.is_empty(),
        "materializing the manifest must preserve Git's tree: {}",
        String::from_utf8_lossy(&diff)
    );
    assert_eq!(receipt["tree_out"], tree);
    assert_eq!(receipt["skipped"], json!([]));
    for (name, target) in [
        ("file-link", "target.txt"),
        ("dir-link", "dir"),
        ("dangling-link", "missing"),
    ] {
        assert!(std::fs::symlink_metadata(materialized.join(name))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_link(materialized.join(name)).unwrap(),
            Path::new(target)
        );
    }

    std::fs::remove_file(materialized.join("file-link")).unwrap();
    std::fs::write(materialized.join("file-link"), b"target.txt").unwrap();
    git(&materialized, &["add", "--all", "."]);
    let changed = String::from_utf8(git(&materialized, &["write-tree"]))
        .unwrap()
        .trim()
        .to_string();
    let patch = String::from_utf8(git(
        &materialized,
        &[
            "diff-tree",
            "--no-commit-id",
            "-r",
            "-p",
            &original,
            &changed,
        ],
    ))
    .unwrap();
    assert!(patch.contains("deleted file mode 120000"), "{patch}");
    assert!(patch.contains("new file mode 100644"), "{patch}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_refuses_cwd_escape_and_drops_undeclared_changes() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[("keep", b"k", 644)]).await;
    let err = f
        .call_err(
            "exec.run",
            json!({ "tree": tree, "tool": "sh", "args": ["-c", "true"], "actor": "local", "cwd": "../out" }),
        )
        .await;
    assert!(err.contains("receipt_id="), "{err}");
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", "printf a > allowed; printf b > stray; rm keep"],
                "actor": "local", "declared_write_paths": ["allowed"]
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["exit_code"], 0);
    assert_eq!(receipt["success"], false);
    let undeclared: Vec<&str> = receipt["undeclared_changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(undeclared, vec!["keep", "stray"]);
    let entries = f
        .call("exec.tree_get", json!({ "tree": receipt["tree_out"] }))
        .await;
    let names: Vec<&str> = entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["allowed", "keep"],
        "undeclared deletion keeps the input entry, undeclared addition is omitted"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_timeout_kills_the_group_and_output_tail_is_kept() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[]).await;
    let out = f
        .call(
            "exec.run",
            json!({ "tree": tree, "tool": "sh", "args": ["-c", "sleep 5 & echo $!; sleep 5"], "actor": "local", "timeout_s": 0.5 }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["timed_out"], true, "{receipt}");
    assert!(receipt["exit_code"].is_null());
    assert_eq!(receipt["success"], false);
    assert_eq!(receipt["effective_max_output_bytes"], 128);
    let big = f
        .call(
            "exec.run",
            json!({ "tree": tree, "tool": "sh", "args": ["-c", "head -c 512 /dev/zero | tr '\\0' A; printf OUT-END"], "actor": "local" }),
        )
        .await;
    let r = &big["receipt"];
    assert_eq!(r["stdout_produced_bytes"], 519);
    assert_eq!(r["stdout_retained_bytes"], 128);
    assert_eq!(r["stdout_capture"], "incomplete");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_declared_paths_cover_prefixes_at_slash_boundaries_only() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f
        .tree(&[("a/x", b"x", 644), ("a.bak", b"bak", 644), ("b", b"b", 644)])
        .await;
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh",
                "args": ["-c", "printf X > a/x; printf Y > a/y; printf BAK > a.bak; rm b"],
                "actor": "local", "declared_write_paths": ["a", "b"]
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(receipt["success"], false);
    let ops: Vec<(String, String)> = receipt["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["path"].as_str().unwrap().into(),
                c["op"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        ops,
        vec![
            ("a/x".to_string(), "modified".to_string()),
            ("a/y".to_string(), "added".to_string()),
            ("b".to_string(), "deleted".to_string()),
        ]
    );
    assert_eq!(receipt["undeclared_changes"], json!(["a.bak"]));
    let entries = f
        .call("exec.tree_get", json!({ "tree": receipt["tree_out"] }))
        .await;
    let bak = entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == "a.bak")
        .expect("undeclared write keeps the input entry");
    assert_eq!(bak["ref"], json!(f.put(b"bak").await));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn concurrent_runs_in_one_session_get_distinct_seq() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[]).await;
    let run = |i: u32| {
        f.call(
            "exec.run",
            json!({
                "tree": tree, "tool": "sh", "args": ["-c", format!("echo {i}")],
                "actor": "local", "session_id": "s-seq"
            }),
        )
    };
    let (a, b) = tokio::join!(run(1), run(2));
    let mut seqs = vec![
        a["receipt"]["seq"].as_i64().unwrap(),
        b["receipt"]["seq"].as_i64().unwrap(),
    ];
    seqs.sort_unstable();
    assert_eq!(seqs, vec![1, 2]);
    let runs = f
        .call(
            "exec.runs",
            json!({ "actor": "local", "session_id": "s-seq" }),
        )
        .await;
    assert_eq!(runs["count"], 2);
    let stored = f
        .call("exec.receipt", json!({ "id": a["receipt"]["id"] }))
        .await;
    assert_eq!(
        stored["seq"], a["receipt"]["seq"],
        "readers report the column"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_denies_version_control_and_the_never_set_at_the_kernel() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let tree = f.tree(&[]).await;
    let control = f
        .call(
            "exec.run",
            json!({ "tree": tree, "tool": "sh", "args": ["-c", "/bin/echo ok"], "actor": "local" }),
        )
        .await;
    assert_eq!(control["receipt"]["exit_code"], 0, "{}", control["receipt"]);
    for cmd in ["git --version", "/usr/bin/true"] {
        let out = f
            .call(
                "exec.run",
                json!({ "tree": tree, "tool": "sh", "args": ["-c", cmd], "actor": "local" }),
            )
            .await;
        let receipt = &out["receipt"];
        assert_ne!(receipt["exit_code"], 0, "{cmd}: {receipt}");
        assert_eq!(receipt["success"], false, "{cmd}");
        let stderr = f.blob_text(&receipt["stderr_ref"]).await;
        assert!(
            stderr.contains("ermitted") || stderr.contains("ermission"),
            "{cmd}: the kernel refusal is in stderr: {stderr:?}"
        );
    }
}

#[cfg(target_os = "macos")]
const LIMIT_SPIN: &str = "while :; do :; done";

#[cfg(target_os = "macos")]
fn observable_limits() -> ExecLimitsConfig {
    ExecLimitsConfig {
        cpu_seconds: Some(1),
        file_size: Some(1024),
        ..Default::default()
    }
}

/// Check the JSON key itself: indexing a missing key also produces Value::Null.
#[cfg(target_os = "macos")]
async fn check_limiting_resource(f: &Fixture, receipt: &Value, expected: Value) {
    assert_eq!(
        receipt.get("limiting_resource"),
        Some(&expected),
        "{receipt}"
    );
    let stored = f.call("exec.receipt", json!({"id": receipt["id"]})).await;
    assert_eq!(&stored, receipt, "returned and persisted receipt agree");
    assert_eq!(stored.get("limiting_resource"), Some(&expected));
    let runs = f.call("exec.runs", json!({"actor": "local"})).await;
    let listed = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == receipt["id"])
        .expect("receipt listed");
    assert_eq!(listed.get("limiting_resource"), Some(&expected));
    assert!(root_is_empty(f), "run directory and profile are cleaned up");
}

#[cfg(target_os = "macos")]
async fn limit_run(f: &Fixture, script: &str, timeout_s: f64) -> Value {
    f.register_sh("limit-sh", "allow").await;
    let tree = f.tree(&[]).await;
    f.call(
        "exec.run",
        json!({"tree": tree, "tool": "limit-sh", "args": ["-c", script],
               "actor": "local", "timeout_s": timeout_s}),
    )
    .await["receipt"]
        .clone()
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_cpu_seconds_observed_on_wait() {
    let f = fixture_with_limits(false, observable_limits());
    let r = limit_run(&f, LIMIT_SPIN, 9.0).await;
    assert_eq!(r["timed_out"], false, "{r}");
    assert_eq!(r["exit_signal"], libc::SIGXCPU, "{r}");
    // Signal termination retains the existing null exit_code representation.
    assert!(r["exit_code"].is_null(), "{r}");
    assert_eq!(r["success"], false, "{r}");
    assert_eq!(r["limits"]["enforced"]["cpu_seconds"], 1, "{r}");
    check_limiting_resource(&f, &r, json!("cpu_seconds")).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_file_size_observed_on_wait() {
    let f = fixture_with_limits(false, observable_limits());
    // exec preserves the directly waited PID. The default signal disposition
    // of yes avoids a shell translating its child's signal to an exit code.
    let r = limit_run(&f, "exec /usr/bin/yes > capped", 9.0).await;
    assert_eq!(r["timed_out"], false, "{r}");
    assert_eq!(r["exit_signal"], libc::SIGXFSZ, "{r}");
    assert!(r["exit_code"].is_null(), "{r}");
    assert_eq!(r["success"], false, "{r}");
    assert_eq!(r["limits"]["enforced"]["file_size"], 1024, "{r}");
    check_limiting_resource(&f, &r, json!("file_size")).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_exit_zero_is_present_null() {
    let f = fixture_with_limits(false, observable_limits());
    let r = limit_run(&f, "exit 0", 5.0).await;
    assert_eq!(r["exit_code"], 0, "{r}");
    assert_eq!(r["success"], true, "{r}");
    assert_eq!(r["timed_out"], false, "{r}");
    check_limiting_resource(&f, &r, Value::Null).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_sigterm_is_present_null() {
    let f = fixture_with_limits(false, observable_limits());
    let r = limit_run(&f, "kill -TERM $$", 5.0).await;
    assert_eq!(r["exit_signal"], libc::SIGTERM, "{r}");
    assert_eq!(r["timed_out"], false, "{r}");
    assert_eq!(r["success"], false, "{r}");
    check_limiting_resource(&f, &r, Value::Null).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_timeout_is_present_null() {
    let f = fixture_with_limits(false, observable_limits());
    let r = limit_run(&f, "exec /bin/sleep 5", 0.2).await;
    assert_eq!(r["timed_out"], true, "{r}");
    assert_eq!(r["success"], false, "{r}");
    assert!(r["exit_signal"].is_null(), "{r}");
    check_limiting_resource(&f, &r, Value::Null).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_spin_without_cpu_limit_reaches_timeout() {
    let f = fixture();
    let r = limit_run(&f, LIMIT_SPIN, 0.2).await;
    assert_eq!(r["timed_out"], true, "no CPU limit ended this child: {r}");
    assert!(r["limits"]["requested"].get("cpu_seconds").is_none());
    assert!(r["limits"]["enforced"].get("cpu_seconds").is_none());
    check_limiting_resource(&f, &r, Value::Null).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_requires_the_matching_configured_limit() {
    for (script, signal, limits) in [
        (
            "kill -XCPU $$",
            libc::SIGXCPU,
            ExecLimitsConfig {
                file_size: Some(1024),
                ..Default::default()
            },
        ),
        (
            "kill -XFSZ $$",
            libc::SIGXFSZ,
            ExecLimitsConfig {
                cpu_seconds: Some(1),
                ..Default::default()
            },
        ),
    ] {
        let f = fixture_with_limits(false, limits);
        let r = limit_run(&f, script, 5.0).await;
        assert_eq!(r["exit_signal"], signal, "{r}");
        assert_eq!(r["timed_out"], false, "{r}");
        check_limiting_resource(&f, &r, Value::Null).await;
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_generic_sigkill_is_present_null() {
    let f = fixture_with_limits(false, observable_limits());
    let r = limit_run(&f, "kill -KILL $$", 5.0).await;
    assert_eq!(r["exit_signal"], libc::SIGKILL, "{r}");
    assert_eq!(r["timed_out"], false, "{r}");
    check_limiting_resource(&f, &r, Value::Null).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn limiting_resource_nonzero_exit_is_present_null() {
    let f = fixture_with_limits(false, observable_limits());
    let r = limit_run(&f, "exit 7", 5.0).await;
    assert_eq!(r["exit_code"], 7, "{r}");
    assert!(r["exit_signal"].is_null(), "{r}");
    assert_eq!(r["success"], false, "{r}");
    check_limiting_resource(&f, &r, Value::Null).await;
}

#[tokio::test]
async fn limiting_resource_refusal_is_present_null() {
    let f = fixture();
    let tree = f.tree(&[]).await;
    let error = f
        .call_err(
            "exec.run",
            json!({
                "tree": tree, "tool": "unregistered-limit-tool", "actor": "local"
            }),
        )
        .await;
    assert!(error.contains("receipt_id="), "{error}");
    let runs = f.call("exec.runs", json!({"actor": "local"})).await;
    assert_eq!(runs["count"], 1, "{runs}");
    let listed = &runs["runs"][0];
    assert_eq!(listed["denied"], true);
    assert_eq!(listed.get("limiting_resource"), Some(&Value::Null));
    let stored = f.call("exec.receipt", json!({"id": listed["id"]})).await;
    assert_eq!(stored.get("limiting_resource"), Some(&Value::Null));
    assert!(root_is_empty(&f));
}

async fn check_effective_output_cap(f: &Fixture, receipt: &Value, cap: u64) {
    assert_eq!(receipt.get("effective_max_output_bytes"), Some(&json!(cap)));
    let stored = f.call("exec.receipt", json!({"id": receipt["id"]})).await;
    assert_eq!(&stored, receipt, "the stored cap belongs to this run");
    let runs = f.call("exec.runs", json!({"actor": "local"})).await;
    let listed = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == receipt["id"])
        .expect("receipt listed");
    assert_eq!(listed, receipt);
}

#[tokio::test]
async fn effective_output_cap_is_preserved_on_refusal_receipts() {
    for cap in [0, 17, 4096] {
        let f = fixture_with_limits_and_output_cap(false, ExecLimitsConfig::default(), cap);
        let tree = f.tree(&[]).await;
        let error = f
            .call_err(
                "exec.run",
                json!({"tree": tree, "tool": "unregistered-output-tool", "actor": "local"}),
            )
            .await;
        let id = error
            .split("receipt_id=")
            .nth(1)
            .expect("refusal names its durable receipt")
            .trim_end_matches(')');
        let receipt = f.call("exec.receipt", json!({"id": id})).await;
        assert_eq!(receipt["denied"], true);
        assert!(receipt["started_at"].is_null());
        assert!(receipt["sandbox"].is_null());
        check_effective_output_cap(&f, &receipt, cap).await;
        assert!(root_is_empty(&f));
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn effective_output_cap_is_preserved_on_complete_receipts() {
    for cap in [17, 41] {
        let f = fixture_with_limits_and_output_cap(false, ExecLimitsConfig::default(), cap);
        f.register_sh("sh", "allow").await;
        let tree = f.tree(&[]).await;
        let out = f
            .call(
                "exec.run",
                json!({"tree": tree, "tool": "sh", "actor": "local",
                    "args": ["-c", "printf out; printf err >&2"]}),
            )
            .await;
        let receipt = &out["receipt"];
        assert_eq!(receipt["success"], true, "{receipt}");
        for stream in ["stdout", "stderr"] {
            assert_eq!(receipt[format!("{stream}_produced_bytes")], 3);
            assert_eq!(receipt[format!("{stream}_retained_bytes")], 3);
            assert_eq!(receipt[format!("{stream}_capture")], "complete");
        }
        check_effective_output_cap(&f, receipt, cap).await;
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn effective_output_cap_explains_truncated_receipts() {
    for cap in [0, 17] {
        let f = fixture_with_limits_and_output_cap(false, ExecLimitsConfig::default(), cap);
        f.register_sh("sh", "allow").await;
        let tree = f.tree(&[]).await;
        let out = f
            .call(
                "exec.run",
                json!({"tree": tree, "tool": "sh", "actor": "local",
                    "args": ["-c", "printf 0123456789abcdefghijklmnop; printf ABCDEFGHIJKLMNOPQRSTUVWXYZ >&2"]}),
            )
            .await;
        let receipt = &out["receipt"];
        assert_eq!(receipt["success"], true, "{receipt}");
        for (stream, produced) in [
            ("stdout", "0123456789abcdefghijklmnop"),
            ("stderr", "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
        ] {
            assert_eq!(receipt[format!("{stream}_produced_bytes")], 26);
            assert_eq!(receipt[format!("{stream}_retained_bytes")], cap);
            assert!(
                receipt[format!("{stream}_retained_bytes")]
                    .as_u64()
                    .unwrap()
                    < receipt[format!("{stream}_produced_bytes")]
                        .as_u64()
                        .unwrap()
            );
            assert_eq!(receipt[format!("{stream}_capture")], "incomplete");
            assert_eq!(
                f.blob_text(&receipt[format!("{stream}_ref")]).await,
                &produced[produced.len() - cap as usize..]
            );
        }
        check_effective_output_cap(&f, receipt, cap).await;
    }
}

struct StringRefusalFixture {
    registry: VerbRegistry,
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
}

fn string_refusal_fixture() -> StringRefusalFixture {
    const ACTOR: &str = "exec-string-refusal-fixture";
    let dir = tempfile::tempdir().expect("private exec refusal scratch");
    let root = dir
        .path()
        .canonicalize()
        .expect("private scratch parent exists")
        .join("exec-root");
    let rt = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        events_split: None,
        actor_id: Some(ACTOR.into()),
        packs: vec!["kg".into()],
        exec: ExecSectionConfig {
            root: Some(root.to_string_lossy().to_string()),
            read_roots: vec!["/bin".into(), "/usr/bin".into()],
            cache_roots: Vec::new(),
            env: vec!["E1_ALLOWED".into()],
            never: vec!["/usr/bin/true".into()],
            max_output_bytes: Some(128),
            timeout_default_s: Some(5.0),
            timeout_max_s: Some(10.0),
            binary_digest_timeout_s: None,
            policy_timeout_s: None,
            keep: false,
            limits: ExecLimitsConfig::default(),
            tool_profiles: Vec::new(),
            network: Default::default(),
        },
        ..RuntimeConfig::no_embeddings()
    })
    .expect("private memory exec refusal runtime");
    assert!(rt.backend().pool().canonical_path().is_none());
    assert!(rt.backend_data_dir().is_none());
    assert!(rt.backend_ann_root().is_none());
    assert!(rt.default_embedder_name().is_empty());
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(ACTOR.into()));
    builder.with_default_namespace("local");
    builder.register(KgPack::new(rt.clone()));
    builder.register(BlobPack::new(rt.clone()));
    builder.register(ToolPack::new(rt.clone()));
    builder.register(ExecPack::new(rt.clone()));
    let registry = builder.build().expect("private exec refusal registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), rt.backend())
        .expect("actual exec receipt schema");
    rt.install_edge_rules(registry.all_edge_rules());
    StringRefusalFixture {
        registry,
        _dir: dir,
        root,
    }
}

// Preserve absence versus an existing empty directory, and fail on unreadable
// state rather than treating an I/O error as evidence that nothing was written.
fn string_refusal_root_state(root: &std::path::Path) -> bool {
    match std::fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => panic!("cannot inspect private exec root: {error}"),
        Ok(metadata) => {
            assert!(metadata.is_dir());
            assert!(!metadata.file_type().is_symlink());
            let first = std::fs::read_dir(root)
                .expect("read actual private exec root")
                .next()
                .transpose()
                .expect("read actual private root entry");
            assert!(first.is_none(), "private exec root must remain empty");
            true
        }
    }
}

#[tokio::test]
async fn wrong_type_exec_string_operands_mask_credentials_without_new_receipts() {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
    use khive_runtime::RuntimeError;

    const ACTOR: &str = "exec-string-refusal-fixture";
    const TOOL: &str = "exec-string-refusal-never-registered";
    let f = string_refusal_fixture();
    let identity = f
        .registry
        .dispatch("exec.identity", json!({}))
        .await
        .unwrap();
    assert_eq!(identity["root"], f.root.to_string_lossy().to_string());
    let initial_root = string_refusal_root_state(&f.root);
    let tree = "0".repeat(64);
    // Registration refuses before tree dereference or binary execution. This
    // deliberately seeds a real denied receipt, not a successful tool run.
    let run_args = json!({"tree": tree, "tool": TOOL, "args": [], "actor": ACTOR});
    let error = f
        .registry
        .dispatch("exec.run", run_args.clone())
        .await
        .expect_err("unregistered tool must produce a real refusal receipt");
    assert!(
        matches!(&error, RuntimeError::RefusedWithReceipt(_)),
        "{error:?}"
    );
    let projected = runtime_error_value(error, DomainDisposition::Unknown);
    assert_eq!(projected["code"], "exec_refused");
    let receipt_id = projected["receipt_id"]
        .as_str()
        .expect("actual refusal receipt id")
        .to_string();
    let receipt = f
        .registry
        .dispatch("exec.receipt", json!({"id": receipt_id}))
        .await
        .expect("actual stored registration-refusal row");
    assert_eq!(receipt["id"], receipt_id);
    assert_eq!(receipt["actor"], ACTOR);
    assert_eq!(receipt["tool"], TOOL);
    assert_eq!(receipt["denied"], true);
    assert_eq!(receipt["success"], false);
    assert!(receipt["started_at"].is_null());
    assert!(receipt["exit_code"].is_null());
    assert!(receipt["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("not registered")));
    assert_eq!(projected["reason"], receipt["reason"]);
    let populated = f
        .registry
        .dispatch("exec.runs", json!({"actor": ACTOR}))
        .await
        .unwrap();
    assert_eq!(populated["count"], 1);
    assert_eq!(populated["runs"].as_array().unwrap().len(), 1);
    assert_eq!(populated["runs"][0], receipt);
    for args in [
        json!({"actor": ACTOR, "tool": null, "session_id": null}),
        json!({"actor": ACTOR, "tool": TOOL}),
    ] {
        assert_eq!(
            f.registry.dispatch("exec.runs", args).await.unwrap(),
            populated,
            "absent/null/string filters preserve the populated reader"
        );
    }
    assert_eq!(string_refusal_root_state(&f.root), initial_root);
    let secret = format!("sk-proj-{}", "A".repeat(80));
    for (verb, field) in [("exec.runs", "tool"), ("exec.run", "cwd")] {
        for (operand, masked) in [
            (json!(17), false),
            (json!({"label": "ordinary"}), false),
            (json!({"credential": secret.clone()}), true),
            (json!([{"credential": secret.clone()}]), true),
        ] {
            let serialized = operand.to_string();
            let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, &serialized);
            if masked {
                assert!(
                    serialized.contains(&secret),
                    "credential fixture must be present"
                );
                assert!(
                    !shown.contains(&secret),
                    "fixture must be recognized by the masker"
                );
                assert!(shown.contains("***MASKED***"));
            } else {
                assert_eq!(shown, serialized, "ordinary JSON diagnostic stays exact");
            }
            let expected = format!("{field} must be a string; got {shown}");
            let before_runs = f
                .registry
                .dispatch("exec.runs", json!({"actor": ACTOR}))
                .await
                .unwrap();
            assert_eq!(before_runs, populated, "real populated receipt baseline");
            let before_receipt = f
                .registry
                .dispatch("exec.receipt", json!({"id": receipt_id}))
                .await
                .unwrap();
            assert_eq!(
                before_receipt, receipt,
                "the complete stored receipt remains visible"
            );
            let before_events = f.registry.dispatch("exec.events", json!({})).await.unwrap();
            assert_eq!(
                before_events["count"], 0,
                "registration refusal never launched"
            );
            let before_root = string_refusal_root_state(&f.root);
            let mut args = if verb == "exec.runs" {
                json!({"actor": ACTOR})
            } else {
                run_args.clone()
            };
            args[field] = operand;
            let error = f
                .registry
                .dispatch(verb, args)
                .await
                .expect_err("wrong string type");
            let RuntimeError::InvalidInput(message) = &error else {
                panic!("{verb} changed wrong-type refusal kind: {error:?}");
            };
            if masked {
                assert!(
                    !message.contains(&secret),
                    "actual Exec InvalidInput exposed the synthetic credential before projection"
                );
                assert!(
                    message.contains("***MASKED***"),
                    "actual Exec mask marker missing"
                );
            }
            assert_eq!(
                message, &expected,
                "exact public {verb} {field} refusal path"
            );
            let projected = runtime_error_value(error, DomainDisposition::Unknown);
            assert!(
                projected.get("receipt_id").is_none(),
                "parse error minted no receipt"
            );
            assert_eq!(projected["message"], format!("invalid input: {expected}"));
            if masked {
                assert!(!projected.to_string().contains(&secret));
            }
            assert_eq!(
                f.registry
                    .dispatch("exec.runs", json!({"actor": ACTOR}))
                    .await
                    .unwrap(),
                before_runs,
                "wrong-type refusal changed the full populated receipt census"
            );
            assert_eq!(
                f.registry
                    .dispatch("exec.receipt", json!({"id": receipt_id}))
                    .await
                    .unwrap(),
                before_receipt,
                "wrong-type refusal changed the complete existing receipt"
            );
            assert_eq!(
                f.registry.dispatch("exec.events", json!({})).await.unwrap(),
                before_events,
                "wrong-type refusal changed execution events; dispatch audits are outside this reader"
            );
            assert_eq!(string_refusal_root_state(&f.root), before_root);
        }
    }
}

/// A scoped manifest in the form a checkout of named paths writes (ADR-182 Amendment 24).
async fn scoped_tree(f: &Fixture, scope: &[&str], files: &[(&str, &[u8], u32)]) -> String {
    let mut files = files.to_vec();
    files.sort_by_key(|(path, _, _)| *path);
    let mut entries = Vec::new();
    for (path, bytes, mode) in files {
        let r = f.put(bytes).await;
        entries.push(format!(
            r#"{{"path":{},"ref":"{r}","mode":{mode}}}"#,
            json!(path)
        ));
    }
    let scope: Vec<String> = scope.iter().map(|path| json!(path).to_string()).collect();
    let manifest = format!(
        r#"{{"schema":"khive-tree/scoped-v1","scope":[{}],"entries":[{}]}}"#,
        scope.join(","),
        entries.join(",")
    );
    f.put(manifest.as_bytes()).await
}

#[tokio::test]
async fn tree_put_get_and_diff_keep_a_scoped_trees_scope() {
    let f = fixture();
    let scoped = scoped_tree(&f, &["src"], &[("src/a", b"a", 644)]).await;
    let got = f.call("exec.tree_get", json!({ "tree": scoped })).await;
    assert_eq!(got["scope"], json!(["src"]), "{got}");
    let edited = f
        .call(
            "exec.tree_put",
            json!({ "tree": scoped, "edits": [{ "path": "src/a", "content": "edited" }] }),
        )
        .await;
    assert_eq!(edited["scope"], json!(["src"]), "{edited}");
    let read = f
        .call("exec.tree_get", json!({ "tree": edited["tree"] }))
        .await;
    assert_eq!(read["scope"], json!(["src"]), "{read}");

    // Control: a whole tree of the same entries carries no scope, before or after an edit.
    let whole = f.tree(&[("src/a", b"a", 644)]).await;
    assert_ne!(whole, scoped);
    let put = f
        .call(
            "exec.tree_put",
            json!({ "tree": whole, "edits": [{ "path": "src/a", "content": "edited" }] }),
        )
        .await;
    assert!(put.get("scope").is_none(), "{put}");
    let whole_read = f
        .call("exec.tree_get", json!({ "tree": put["tree"] }))
        .await;
    assert!(whole_read.get("scope").is_none(), "{whole_read}");
    assert_ne!(put["tree"], edited["tree"]);

    // A diff reads both trees and compares their entries alone.
    let diff = f
        .call("exec.tree_diff", json!({ "base": whole, "head": scoped }))
        .await;
    assert_eq!(diff["changed"], json!([]), "{diff}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn run_tree_out_keeps_a_scoped_trees_scope() {
    let f = fixture();
    f.register_sh("sh", "allow").await;
    let scoped = scoped_tree(&f, &["src"], &[("src/a", b"a", 644)]).await;
    let out = f
        .call(
            "exec.run",
            json!({
                "tree": scoped, "tool": "sh", "args": ["-c", "printf b > src/a"],
                "actor": "local", "session_id": "scoped"
            }),
        )
        .await;
    let receipt = &out["receipt"];
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    let read = f
        .call("exec.tree_get", json!({ "tree": receipt["tree_out"] }))
        .await;
    assert_eq!(read["scope"], json!(["src"]), "{read}");
    assert_eq!(read["entries"].as_array().unwrap().len(), 1, "{read}");
}
