//! Registrations that declare `network` (ADR-181 Amendments 13 and 14),
//! driven through the verb registry. A seam supplies the host's build and
//! `lo0` addresses and counts each reader's calls, and a probe counts digest
//! reads of the registered file.
//!
//! A run that meets every condition, and whose staged executable matches its
//! stored digest, goes on to the tree; a test with no tree to load sees that
//! as the tree load's refusal (`assert_reaches_tree`). A second seam drives
//! the staging of the executable and holds or fails the spawn
//! (`staging_tests`, `honoured_tests`).

use super::staging::seams as staging_seams;
use super::*;
use crate::network::seams::{self, Seam};
use crate::network::{INVALID, UNHONOURED};
use khive_pack_blob::BlobPack;
use khive_pack_comm::CommPack;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::engine_config::{ExecNetworkConfig, ExecSectionConfig};
use khive_runtime::{RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_storage::types::{SqlStatement, SqlValue};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::SeqCst;

const OWNER: &str = "owner:net";
const AGENT: &str = "agent:net";
const TOOL: &str = "net-tool";
const BUILD: &str = "26B118";

/// The registered file's bytes.
const CONTENT: &[u8] = b"registered tool";

/// The digest of `CONTENT`, the `executable_digest` a matching row stores.
fn file_digest() -> String {
    blake3::hash(CONTENT).to_hex().to_string()
}

fn digest() -> String {
    "0123456789abcdef".repeat(4)
}

fn measured() -> Vec<IpAddr> {
    vec![
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
    ]
}

fn with_extra_loopback() -> Vec<IpAddr> {
    let mut addresses = measured();
    addresses.push(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)));
    addresses
}

fn on() -> ExecNetworkConfig {
    ExecNetworkConfig {
        enabled: true,
        os_builds: vec![BUILD.into()],
    }
}

fn identity(actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(actor.into()),
        ..Default::default()
    }
}

/// The code and the detail a recorded refusal carries.
fn refusal_of(error: &RuntimeError) -> (String, Value) {
    let RuntimeError::RefusedWithReceipt(refusal) = error.refusal_source() else {
        panic!("a recorded refusal carries its receipt: {error:?}");
    };
    (refusal.code.to_string(), refusal.detail.clone())
}

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    _dir: tempfile::TempDir,
    root: PathBuf,
    binary: PathBuf,
    seam: Arc<Seam>,
    staging: Arc<staging_seams::Seam>,
    digests: Arc<AtomicUsize>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        HASH_PROBE
            .lock()
            .unwrap()
            .retain(|(target, _)| *target != self.binary);
    }
}

impl Fixture {
    /// A host with this `[exec.network]`, running build `BUILD` with the
    /// measured `lo0` addresses unless a test changes the seam.
    fn new(network: ExecNetworkConfig) -> Self {
        Self::configured(network, false, false)
    }

    /// The same host with `[exec] keep` as given and, when `cache` is set,
    /// the cache root `<base>/cache`, a directory every run can write.
    fn configured(network: ExecNetworkConfig, keep: bool, cache: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("exec-root");
        let cache_roots = if cache {
            std::fs::create_dir(base.join("cache")).unwrap();
            vec![base.join("cache").to_string_lossy().into_owned()]
        } else {
            Vec::new()
        };
        let binary = base.join("net-tool");
        std::fs::write(&binary, CONTENT).unwrap();
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            exec: ExecSectionConfig {
                root: Some(root.to_string_lossy().into_owned()),
                network,
                keep,
                cache_roots,
                ..Default::default()
            },
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let blobs = khive_db::stores::blob::FsBlobStore::new(base.join("blobs"), 0).unwrap();
        runtime
            .install_blob_store(Arc::new(blobs) as Arc<dyn khive_storage::BlobStore>)
            .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(runtime.clone()));
        builder.register(BlobPack::new(runtime.clone()));
        builder.register(CommPack::new(runtime.clone()));
        builder.register(ToolPack::new(runtime.clone()));
        builder.register(crate::ExecPack::new(runtime.clone()));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(runtime.backend());
        runtime.install_edge_rules(registry.all_edge_rules());
        let seam = seams::install(root.clone());
        *seam.build.lock().unwrap() = Some(Ok(BUILD.into()));
        *seam.loopback.lock().unwrap() = Some(Ok(measured()));
        let staging = staging_seams::install(root.clone());
        let digests = Arc::new(AtomicUsize::new(0));
        HASH_PROBE
            .lock()
            .unwrap()
            .push((binary.clone(), Arc::clone(&digests)));
        Self {
            runtime,
            registry,
            _dir: dir,
            root,
            binary,
            seam,
            staging,
            digests,
        }
    }

    async fn call_as(
        &self,
        actor: Option<&str>,
        verb: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.registry
            .dispatch_with_identity(verb, params, actor.map(identity))
            .await
            .map_err(|error| error.to_string())
    }

    async fn ok_as(&self, actor: Option<&str>, verb: &str, params: Value) -> Value {
        self.call_as(actor, verb, params)
            .await
            .unwrap_or_else(|error| panic!("{verb} failed: {error}"))
    }

    async fn register(&self, side_effect: &str) {
        self.register_path(side_effect, &self.binary).await;
    }

    async fn register_path(&self, side_effect: &str, binary: &Path) {
        self.ok_as(
            Some(OWNER),
            "tool.register",
            json!({
                "name": TOOL, "kind": "tool", "description": "networked tool",
                "source": format!("exec:{}", binary.display()),
                "side_effect": side_effect, "trust": "first_party",
            }),
        )
        .await;
    }

    /// The agent asks for the tool for `actor` and the owner grants it.
    async fn grant(&self, actor: &str) {
        let request = self
            .ok_as(
                Some(AGENT),
                "tool.request",
                json!({ "tool": TOOL, "actor": actor }),
            )
            .await;
        let granted = self
            .ok_as(
                Some(OWNER),
                "tool.grant",
                json!({ "id": request["request_id"] }),
            )
            .await;
        assert_eq!(granted["grant"]["status"], "granted", "{granted}");
    }

    async fn policy(&self, actor: &str, decision: &str) {
        self.ok_as(
            Some(OWNER),
            "tool.policy",
            json!({ "actor": actor, "tool": TOOL, "decision": decision }),
        )
        .await;
    }

    /// Write the row's `network` and `executable_digest` through storage,
    /// the way a restore or a second writer would; `None` leaves a key out.
    async fn declare(&self, network: Option<Value>, executable_digest: Option<Value>) {
        let token = self
            .runtime
            .authorize(khive_types::Namespace::parse("local").unwrap())
            .unwrap();
        let entity = khive_pack_tool::resolve_registered(&self.runtime, &token, TOOL)
            .await
            .unwrap();
        let mut properties = entity.properties.clone().unwrap_or_else(|| json!({}));
        let object = properties.as_object_mut().unwrap();
        object.remove("network");
        object.remove("executable_digest");
        if let Some(network) = network {
            object.insert("network".into(), network);
        }
        if let Some(digest) = executable_digest {
            object.insert("executable_digest".into(), digest);
        }
        let mut writer = self.runtime.sql().writer().await.unwrap();
        let written = writer
            .execute(SqlStatement {
                sql: "UPDATE entities SET properties = ?1, version = version + 1 WHERE id = ?2"
                    .into(),
                params: vec![
                    SqlValue::Text(serde_json::to_string(&properties).unwrap()),
                    SqlValue::Text(entity.id.to_string()),
                ],
                label: Some("test_network_declaration_write".into()),
            })
            .await
            .unwrap();
        assert_eq!(written, 1);
    }

    async fn declare_outbound(&self) {
        self.declare(Some(json!("outbound")), Some(json!(file_digest())))
            .await;
    }

    /// exec.run by `caller` (anonymous when `None`) naming `actor`, the
    /// refusal kept whole.
    async fn refused(&self, caller: Option<&str>, actor: &str) -> RuntimeError {
        self.registry
            .dispatch_with_identity(
                "exec.run",
                json!({ "tree": "not-read-before-the-refusal", "tool": TOOL, "actor": actor }),
                caller.map(identity),
            )
            .await
            .expect_err("every run here is refused before the tree is read")
    }

    /// exec.run by `caller` (anonymous when `None`) naming `actor`.
    async fn run(&self, caller: Option<&str>, actor: &str) -> String {
        self.refused(caller, actor).await.to_string()
    }

    /// The newest receipt naming `actor`.
    async fn receipt(&self, actor: &str) -> Value {
        let runs = self
            .ok_as(Some(OWNER), "exec.runs", json!({ "actor": actor }))
            .await;
        let id = runs["runs"][0]["id"].clone();
        self.ok_as(Some(OWNER), "exec.receipt", json!({ "id": id }))
            .await
    }

    /// A refusal before the binary or the tree is read: the prefix and the
    /// named cause in the error, no digest read, nothing materialized, and a
    /// receipt with no sandbox and no output tree.
    async fn assert_refused(&self, error: &str, actor: &str, prefix: &str, names: &str) {
        assert!(error.contains(prefix), "expected {prefix}: {error}");
        assert!(error.contains(names), "expected {names:?}: {error}");
        assert!(!error.contains("tree:"), "refused before the tree: {error}");
        assert_eq!(self.digests.load(SeqCst), 0, "no digest read: {error}");
        assert!(!self.root.exists(), "nothing materialized: {error}");
        self.assert_denied_receipt(actor, prefix).await;
    }

    /// The newest receipt naming `actor` is denied with `prefix`, with no
    /// sandbox and no output tree.
    async fn assert_denied_receipt(&self, actor: &str, prefix: &str) {
        let receipt = self.receipt(actor).await;
        assert!(
            receipt["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with(prefix)),
            "{receipt}"
        );
        assert_eq!(receipt["denied"], true, "{receipt}");
        assert_eq!(receipt["sandbox"], Value::Null, "{receipt}");
        assert_eq!(receipt["tree_out"], Value::Null, "{receipt}");
    }

    /// A run that met every condition and whose staged copy matched the
    /// stored digest goes on to the tree, and with no tree to load is refused
    /// there: the registered file was read `digests` times in all, one
    /// executable was prepared, and its staging directory, the one thing made
    /// under the exec root, went with that later refusal (ADR-181 Amendment 14
    /// item 1).
    async fn assert_reaches_tree(&self, error: &RuntimeError, actor: &str, digests: usize) {
        let text = error.to_string();
        assert!(text.contains("tree:"), "reached the tree: {text}");
        assert!(
            !text.contains(UNHONOURED) && !text.contains(INVALID),
            "{text}"
        );
        assert_eq!(self.digests.load(SeqCst), digests, "digest reads: {text}");
        assert!(
            !self.staging.branches.lock().unwrap().is_empty(),
            "an executable was prepared: {text}"
        );
        self.assert_root_empty();
        self.assert_denied_receipt(actor, "tree:").await;
    }

    /// Nothing is left under the exec root.
    fn assert_root_empty(&self) {
        let left: Vec<_> = std::fs::read_dir(&self.root)
            .map(|entries| entries.map(|entry| entry.unwrap().file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "left under the exec root: {left:?}");
    }

    fn reads(&self) -> [usize; 3] {
        [
            self.seam.setting_reads.load(SeqCst),
            self.seam.build_reads.load(SeqCst),
            self.seam.loopback_reads.load(SeqCst),
        ]
    }
}

/// A granted, named caller on an enabled host whose row declares network.
/// The declaration is written before the grant: both values are pinned, so a
/// grant made before them no longer answers.
async fn granted(network: ExecNetworkConfig) -> Fixture {
    let f = Fixture::new(network);
    f.register("write").await;
    f.declare_outbound().await;
    f.grant(AGENT).await;
    f
}

/// A granted, named run on a listed build whose staged copy matches the
/// stored digest passes every condition and goes on to the tree, and its
/// staging directory goes with the tree load's refusal.
#[tokio::test]
async fn a_granted_named_run_on_a_listed_build_goes_on_to_the_tree() {
    let f = granted(on()).await;
    let error = f.refused(Some(AGENT), AGENT).await;
    f.assert_reaches_tree(&error, AGENT, 1).await;
    assert_eq!(f.receipt(AGENT).await["decision"]["source"], "grant");
    assert_eq!(f.reads(), [1, 1, 1]);
}

/// Arm 61: a stored `executable_digest` changed through storage from one
/// digest to another, under an active grant, ends that grant. `tool.check`
/// answers the default, and a run is refused as asked from default before
/// the file is read. A grant that outlived the change would let the run go
/// on to compare the file with the new digest.
#[tokio::test]
async fn a_digest_changed_under_an_active_grant_ends_that_grant() {
    let f = granted(on()).await;
    let check = json!({ "tool": TOOL, "actor": AGENT });
    let before = f.ok_as(Some(OWNER), "tool.check", check.clone()).await;
    assert_eq!(before["decision"], "allow", "{before}");
    assert_eq!(before["source"], "grant", "{before}");
    let other = blake3::hash(b"another executable").to_hex().to_string();
    assert_ne!(other, file_digest());
    f.declare(Some(json!("outbound")), Some(json!(other))).await;

    let after = f.ok_as(Some(OWNER), "tool.check", check).await;
    assert_eq!(after["decision"], "ask", "{after}");
    assert_eq!(after["source"], "default", "{after}");
    let error = f.run(Some(AGENT), AGENT).await;
    assert!(error.contains("= ask from default"), "{error}");
    assert!(!error.contains("network_"), "{error}");
    assert_eq!(f.digests.load(SeqCst), 0, "{error}");
    assert!(!f.root.exists(), "{error}");
    let receipt = f.receipt(AGENT).await;
    assert_eq!(receipt["denied"], true, "{receipt}");
    assert_eq!(receipt["decision"]["decision"], "ask", "{receipt}");
    assert_eq!(receipt["decision"]["source"], "default", "{receipt}");
}

/// Arm 60, run half: with the setting off the row is refused naming the
/// setting, before the build is read.
#[tokio::test]
async fn a_networked_row_is_refused_while_the_host_setting_is_off() {
    for network in [
        ExecNetworkConfig::default(),
        ExecNetworkConfig {
            enabled: false,
            os_builds: vec![BUILD.into()],
        },
    ] {
        let f = granted(network).await;
        let error = f.run(Some(AGENT), AGENT).await;
        f.assert_refused(&error, AGENT, UNHONOURED, "[exec.network] enabled is off")
            .await;
        assert_eq!(f.reads(), [1, 0, 0]);
    }
}

/// A row without the key runs as before: it never reads a network condition.
#[tokio::test]
async fn a_row_without_network_reads_no_network_condition() {
    let f = Fixture::new(ExecNetworkConfig::default());
    f.register("write").await;
    f.grant(AGENT).await;
    let error = f.run(Some(AGENT), AGENT).await;
    assert!(error.contains("tree:"), "reached the tree: {error}");
    assert!(!error.contains("network_"), "{error}");
    assert_eq!(f.reads(), [0, 0, 0]);
    assert_eq!(f.digests.load(SeqCst), 1, "the binary was read as before");
}

/// A seam's build reading, its loopback reading, and the text the refusal names.
type ReadCase = (
    Option<Result<String, String>>,
    Option<Result<Vec<IpAddr>, String>>,
    &'static str,
);

/// Arms 65 and 67: an unlisted or unreadable build, and a loopback address
/// outside the measured three or an unreadable list, each refused naming it.
#[tokio::test]
async fn the_build_and_the_loopback_addresses_are_refused_naming_what_was_read() {
    let cases: [ReadCase; 4] = [
        (
            Some(Ok("26C5".into())),
            None,
            "the running macOS build 26C5 is not in [exec.network] os_builds [\"26B118\"]",
        ),
        (
            Some(Err("seam: no build".into())),
            None,
            "the running macOS build could not be read (seam: no build)",
        ),
        (
            None,
            Some(Ok(with_extra_loopback())),
            "lo0 carries 127.0.0.2",
        ),
        (
            None,
            Some(Err("seam: no list".into())),
            "the addresses of lo0 could not be read (seam: no list)",
        ),
    ];
    for (build, loopback, names) in cases {
        let f = granted(on()).await;
        if let Some(build) = build {
            *f.seam.build.lock().unwrap() = Some(build);
        }
        if let Some(loopback) = loopback {
            *f.seam.loopback.lock().unwrap() = Some(loopback);
        }
        let error = f.run(Some(AGENT), AGENT).await;
        f.assert_refused(&error, AGENT, UNHONOURED, names).await;
    }
    // Controls: the three measured addresses, and the three without fe80::1.
    for addresses in [measured(), measured()[..2].to_vec()] {
        let f = granted(on()).await;
        *f.seam.loopback.lock().unwrap() = Some(Ok(addresses));
        let error = f.refused(Some(AGENT), AGENT).await;
        f.assert_reaches_tree(&error, AGENT, 1).await;
    }
}

/// Arms 65 and 67: exec.identity reports the build, whether it is listed,
/// the loopback addresses and whether they are the measured ones.
#[tokio::test]
async fn identity_reports_the_build_and_the_loopback_addresses() {
    let f = Fixture::new(on());
    let identity = f.ok_as(None, "exec.identity", json!({})).await;
    assert_eq!(identity["network_enabled"], true, "{identity}");
    assert_eq!(identity["network_os_builds"], json!([BUILD]));
    assert_eq!(identity["os_build"], BUILD);
    assert_eq!(identity["network_os_build_listed"], true);
    assert_eq!(identity["network_loopback_measured"], true);
    *f.seam.build.lock().unwrap() = Some(Ok("26C5".into()));
    *f.seam.loopback.lock().unwrap() = Some(Ok(with_extra_loopback()));
    let identity = f.ok_as(None, "exec.identity", json!({})).await;
    assert_eq!(identity["os_build"], "26C5", "{identity}");
    assert_eq!(identity["network_os_build_listed"], false);
    assert!(identity["network_loopback_addresses"]
        .as_array()
        .unwrap()
        .contains(&json!("127.0.0.2")));
    assert_eq!(identity["network_loopback_measured"], false);
    *f.seam.build.lock().unwrap() = Some(Err("seam: no build".into()));
    let identity = f.ok_as(None, "exec.identity", json!({})).await;
    assert_eq!(identity["os_build"], Value::Null, "{identity}");
    assert_eq!(identity["network_os_build_listed"], false);
}

/// Arms 49 and 62, storage half: a stored declaration that is not well
/// formed is refused `network_invalid:` naming the key.
#[tokio::test]
async fn a_malformed_stored_declaration_is_refused_naming_its_key() {
    let upper = digest().to_uppercase();
    let cases: Vec<(Value, Option<Value>, &str)> = vec![
        (
            json!("OUTBOUND"),
            Some(json!(digest())),
            "the stored network is \"OUTBOUND\"",
        ),
        (
            json!("inbound"),
            Some(json!(digest())),
            "the stored network is \"inbound\"",
        ),
        (
            Value::Null,
            Some(json!(digest())),
            "the stored network is null",
        ),
        (
            json!(true),
            Some(json!(digest())),
            "the stored network is true",
        ),
        (
            json!("outbound"),
            None,
            "the stored executable_digest is absent",
        ),
        (
            json!("outbound"),
            Some(Value::Null),
            "the stored executable_digest is null",
        ),
        (
            json!("outbound"),
            Some(json!(7)),
            "the stored executable_digest is 7",
        ),
        (
            json!("outbound"),
            Some(json!(upper)),
            "the stored executable_digest is",
        ),
        (
            json!("outbound"),
            Some(json!(digest()[..63])),
            "the stored executable_digest is",
        ),
        (
            json!("outbound"),
            Some(json!(format!("{}0", digest()))),
            "the stored executable_digest is",
        ),
        (
            json!("outbound"),
            Some(json!(format!("{}g", &digest()[..63]))),
            "the stored executable_digest is",
        ),
    ];
    for (network, executable_digest, names) in cases {
        let f = Fixture::new(on());
        f.register("write").await;
        f.declare(Some(network), executable_digest).await;
        f.grant(AGENT).await;
        let error = f.run(Some(AGENT), AGENT).await;
        f.assert_refused(&error, AGENT, INVALID, names).await;
    }
}

/// Arms 46 and 47: a `policy` or `default` allow never opens network.
#[tokio::test]
async fn a_policy_or_default_allow_is_refused_naming_the_source() {
    let f = Fixture::new(on());
    f.register("write").await;
    f.policy(AGENT, "allow").await;
    f.declare_outbound().await;
    let error = f.run(Some(AGENT), AGENT).await;
    f.assert_refused(&error, AGENT, UNHONOURED, "allowed from policy")
        .await;

    let f = Fixture::new(on());
    f.register("read").await;
    f.declare_outbound().await;
    let error = f.run(Some(AGENT), AGENT).await;
    f.assert_refused(&error, AGENT, UNHONOURED, "allowed from default")
        .await;
}

/// Arm 58: a row carrying `network`, allowed from `policy` and then from
/// `default`, is refused by exec, and `tool.request` for it, by name and by
/// id, still creates a request: a request id, the decision unchanged and the
/// notice sent. A different actor grants it and the run is honoured.
#[tokio::test]
async fn an_allow_not_from_a_grant_asks_for_the_grant_that_honours_the_run() {
    for (side_effect, source) in [("write", "policy"), ("read", "default")] {
        let f = Fixture::new(on());
        f.register(side_effect).await;
        if source == "policy" {
            f.policy(AGENT, "allow").await;
        }
        f.declare_outbound().await;
        let error = f.run(Some(AGENT), AGENT).await;
        let allowed = format!("allowed from {source}");
        f.assert_refused(&error, AGENT, UNHONOURED, &allowed).await;

        let token = f
            .runtime
            .authorize(khive_types::Namespace::parse("local").unwrap())
            .unwrap();
        let row = khive_pack_tool::resolve_registered(&f.runtime, &token, TOOL)
            .await
            .unwrap();
        let mut requests = Vec::new();
        for reference in [TOOL.to_string(), row.id.to_string()] {
            let reply = f
                .ok_as(
                    Some(AGENT),
                    "tool.request",
                    json!({ "tool": reference, "actor": AGENT, "notify": OWNER }),
                )
                .await;
            assert_eq!(reply["decision"], "allow", "{source}: {reply}");
            assert_eq!(reply["source"], source, "{reply}");
            assert_eq!(reply["status"], "requested", "{reply}");
            assert_eq!(reply["notified"], true, "{reply}");
            let id = reply["request_id"].as_str();
            requests.push(
                id.unwrap_or_else(|| panic!("a request id: {reply}"))
                    .to_owned(),
            );
        }
        assert_ne!(requests[0], requests[1], "each call inserts its own row");

        let check = json!({ "tool": TOOL, "actor": AGENT });
        let decided = f.ok_as(Some(OWNER), "tool.check", check).await;
        assert_eq!(decided["decision"], "allow", "{decided}");
        assert_eq!(
            decided["source"], source,
            "the open request decides nothing: {decided}"
        );
        let inbox = f.ok_as(Some(OWNER), "comm.inbox", json!({})).await;
        let subject = format!("tool.request: {AGENT} asks for {TOOL}");
        let notices = inbox["messages"]
            .as_array()
            .unwrap_or_else(|| panic!("an inbox: {inbox}"))
            .iter()
            .filter(|message| message["subject"] == subject.as_str())
            .count();
        assert_eq!(notices, 2, "one notice per request: {inbox}");

        let granted = f
            .ok_as(Some(OWNER), "tool.grant", json!({ "id": requests[0] }))
            .await;
        assert_eq!(granted["grant"]["status"], "granted", "{granted}");
        let error = f.refused(Some(AGENT), AGENT).await;
        f.assert_reaches_tree(&error, AGENT, 1).await;
        assert_eq!(f.receipt(AGENT).await["decision"]["source"], "grant");
    }
}

/// Arm 48, second half: an anonymous caller naming itself, by its label or
/// its bare id, under a grant for `anonymous:local`, is refused naming
/// anonymity.
#[tokio::test]
async fn an_anonymous_caller_naming_itself_is_refused_naming_anonymity() {
    for named in ["anonymous:local", "local"] {
        let f = Fixture::new(on());
        f.register("write").await;
        f.declare_outbound().await;
        f.grant("anonymous:local").await;
        let error = f.run(None, named).await;
        f.assert_refused(&error, named, UNHONOURED, "the caller is anonymous")
            .await;
    }
}

/// Arms 48 (first half) and 57: a request naming another actor is refused
/// by the identity check, with neither prefix, before the row is read.
#[tokio::test]
async fn a_caller_naming_another_actor_is_refused_by_the_identity_check() {
    for caller in [None, Some("agent:other")] {
        let f = granted(on()).await;
        let error = f.run(caller, AGENT).await;
        assert!(
            error.contains("does not match the authenticated caller"),
            "{error}"
        );
        assert!(
            !error.contains(UNHONOURED) && !error.contains(INVALID),
            "{error}"
        );
        assert_eq!(f.reads(), [0, 0, 0]);
        assert_eq!(f.digests.load(SeqCst), 0);
        assert!(!f.root.exists());
    }
}

/// Arm 65: a deny or an ask, from a policy or by default, is the existing
/// policy refusal, and no network condition is read, whatever the host's
/// state.
#[tokio::test]
async fn a_denied_or_asked_networked_row_reads_no_network_condition() {
    let hosts = [
        (ExecNetworkConfig::default(), BUILD),
        (on(), "26C5"),
        (on(), BUILD),
    ];
    for (network, build) in hosts {
        for (side_effect, policy, expected) in [
            ("read", Some("deny"), "= deny from policy"),
            ("read", Some("ask"), "= ask from policy"),
            ("write", None, "= ask from default"),
        ] {
            let f = Fixture::new(network.clone());
            *f.seam.build.lock().unwrap() = Some(Ok(build.into()));
            f.register(side_effect).await;
            if let Some(policy) = policy {
                f.policy(AGENT, policy).await;
            }
            f.declare_outbound().await;
            let error = f.run(Some(AGENT), AGENT).await;
            assert!(error.contains(expected), "{expected}: {error}");
            assert!(!error.contains("network_"), "{error}");
            assert_eq!(f.reads(), [0, 0, 0], "{error}");
            assert_eq!(f.digests.load(SeqCst), 0);
            assert!(!f.root.exists());
            let receipt = f.receipt(AGENT).await;
            assert_eq!(
                receipt["decision"]["decision"],
                if expected.contains("deny") {
                    "deny"
                } else {
                    "ask"
                },
                "{receipt}"
            );
        }
    }
}

/// Arm 65: each fixture fails two conditions with every other met, and is
/// refused naming the earlier one.
#[tokio::test]
async fn of_two_failed_conditions_the_earlier_is_named() {
    struct Case {
        network: ExecNetworkConfig,
        build: &'static str,
        loopback: Vec<IpAddr>,
        declared: Value,
        executable_digest: String,
        via_policy: bool,
        anonymous: bool,
        expected: (&'static str, &'static str),
    }
    let base = || Case {
        network: on(),
        build: BUILD,
        loopback: measured(),
        declared: json!("outbound"),
        executable_digest: file_digest(),
        via_policy: false,
        anonymous: false,
        // Every case names its own refusal.
        expected: ("", ""),
    };
    let cases = [
        Case {
            network: ExecNetworkConfig::default(),
            build: "26C5",
            expected: (UNHONOURED, "enabled is off"),
            ..base()
        },
        Case {
            build: "26C5",
            loopback: with_extra_loopback(),
            expected: (UNHONOURED, "build 26C5"),
            ..base()
        },
        Case {
            loopback: with_extra_loopback(),
            declared: json!("OUTBOUND"),
            expected: (UNHONOURED, "lo0 carries 127.0.0.2"),
            ..base()
        },
        Case {
            declared: json!("OUTBOUND"),
            executable_digest: digest().to_uppercase(),
            expected: (INVALID, "the stored network"),
            ..base()
        },
        Case {
            executable_digest: digest().to_uppercase(),
            via_policy: true,
            expected: (INVALID, "the stored executable_digest"),
            ..base()
        },
        Case {
            via_policy: true,
            anonymous: true,
            expected: (UNHONOURED, "allowed from policy"),
            ..base()
        },
        // The stored digest names other bytes than the file's: the anonymous
        // caller is refused first and the file is not read.
        Case {
            anonymous: true,
            executable_digest: "f".repeat(64),
            expected: (UNHONOURED, "the caller is anonymous"),
            ..base()
        },
        // A malformed declaration under a fresh grant pinned to it is still
        // refused for the host first.
        Case {
            network: ExecNetworkConfig::default(),
            declared: json!("OUTBOUND"),
            expected: (UNHONOURED, "enabled is off"),
            ..base()
        },
        Case {
            build: "26C5",
            declared: json!("OUTBOUND"),
            expected: (UNHONOURED, "build 26C5"),
            ..base()
        },
    ];
    for case in cases {
        let f = Fixture::new(case.network);
        *f.seam.build.lock().unwrap() = Some(Ok(case.build.into()));
        *f.seam.loopback.lock().unwrap() = Some(Ok(case.loopback));
        f.register("write").await;
        let actor = if case.anonymous {
            "anonymous:local"
        } else {
            AGENT
        };
        f.declare(Some(case.declared), Some(json!(case.executable_digest)))
            .await;
        if case.via_policy {
            f.policy("*", "allow").await;
        } else {
            f.grant(actor).await;
        }
        let caller = if case.anonymous { None } else { Some(AGENT) };
        let error = f.run(caller, actor).await;
        let (prefix, names) = case.expected;
        f.assert_refused(&error, actor, prefix, names).await;
    }
}

#[path = "staging_tests.rs"]
mod staging_tests;

#[path = "honoured_tests.rs"]
mod honoured_tests;
