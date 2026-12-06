use super::{KhiveMcpServer, McpError, RequestParams};
use crate::args::CatalogVerbosity;
use khive_runtime::{
    mount_config::MountEffect, mounted_verb::MountedVerb, KhiveRuntime, Namespace, NamespaceToken,
    PackRuntime, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::{HandlerDef, Pack, VerbCategory, Visibility};
use rmcp::{model::ErrorCode, ClientHandler, ServiceExt};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const ACTOR: &str = "bridge-reader";
const NAMESPACE: &str = "bridge-fixture";
const STANDALONE: &str = "--read-only requires verbs() as a standalone operation";
const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Calls {
    native: Mutex<Vec<String>>,
    mounted: Mutex<Vec<&'static str>>,
}

struct NativeFixture(Arc<Calls>);

impl Pack for NativeFixture {
    const NAME: &'static str = "kg";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[
        HandlerDef {
            name: "stats",
            description: "Inspect the fixture.\nFull fixture explanation.",
            visibility: Visibility::Verb,
            category: VerbCategory::Assertive,
            params: &[],
        },
        HandlerDef {
            name: "verbs",
            description: "List available verbs.",
            visibility: Visibility::Verb,
            category: VerbCategory::Assertive,
            params: &[],
        },
        HandlerDef {
            name: "create",
            description: "Count a labeled write invocation.",
            visibility: Visibility::Verb,
            category: VerbCategory::Commissive,
            params: &[],
        },
        HandlerDef {
            name: "search",
            description: "Count a labeled effectful assertive invocation.",
            visibility: Visibility::Verb,
            category: VerbCategory::Assertive,
            params: &[],
        },
        HandlerDef {
            name: "stream.fixture_unclassified",
            description: "Count a labeled unclassified invocation.",
            visibility: Visibility::Verb,
            category: VerbCategory::Assertive,
            params: &[],
        },
    ];
}

#[async_trait::async_trait]
impl PackRuntime for NativeFixture {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn note_kinds(&self) -> &'static [&'static str] {
        Self::NOTE_KINDS
    }

    fn entity_kinds(&self) -> &'static [&'static str] {
        Self::ENTITY_KINDS
    }

    fn handlers(&self) -> &'static [HandlerDef] {
        Self::HANDLERS
    }

    async fn dispatch(
        &self,
        verb: &str,
        _params: Value,
        _registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.0.native.lock().unwrap().push(verb.to_owned());
        Ok(json!({
            "actor": token.actor().id,
            "namespace": token.namespace().as_str(),
            "gate_namespace": token.gate_namespace().as_str(),
        }))
    }
}

struct MountedFixture(Arc<Calls>, &'static str);

#[async_trait::async_trait]
impl PackRuntime for MountedFixture {
    fn name(&self) -> &str {
        self.1
    }

    fn note_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    fn entity_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    fn handlers(&self) -> &'static [HandlerDef] {
        &[]
    }

    fn mounted_namespace(&self) -> Option<&str> {
        Some(self.name())
    }

    fn mounted_catalog_snapshot(&self) -> Vec<MountedVerb> {
        vec![MountedVerb {
            name: "next".into(),
            description: Some("Mounted fixture read.".into()),
            input_schema: json!({"type": "object"}),
            output_schema: None,
            effect: MountEffect::Read,
            digest: "fixture-catalog".into(),
            generation: 1,
        }]
    }

    async fn mounted_catalog(&self) -> Result<Vec<MountedVerb>, RuntimeError> {
        self.0.mounted.lock().unwrap().push("catalog");
        Ok(self.mounted_catalog_snapshot())
    }

    async fn dispatch(
        &self,
        _verb: &str,
        _params: Value,
        _registry: &VerbRegistry,
        _token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.0.mounted.lock().unwrap().push("dispatch");
        Ok(json!({"from": "mounted fixture"}))
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Local,
    #[cfg(unix)]
    Forwarding,
}

const MODES: &[Mode] = &[
    Mode::Local,
    #[cfg(unix)]
    Mode::Forwarding,
];

fn fixture(mode: Mode) -> (KhiveMcpServer, Arc<Calls>) {
    fixture_with_gate(mode, Arc::new(khive_runtime::AllowAllGate), "gtd")
}

fn fixture_with_gate(
    mode: Mode,
    gate: khive_runtime::GateRef,
    mount_name: &'static str,
) -> (KhiveMcpServer, Arc<Calls>) {
    let calls = Arc::new(Calls::default());
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate);
    builder.with_actor_id(Some(ACTOR.into()));
    builder.with_default_namespace(NAMESPACE);
    builder.with_visible_namespaces(vec![Namespace::parse("bridge-visible").unwrap()]);
    builder.register_trusted(NativeFixture(Arc::clone(&calls)));
    builder
        .register_mounted(Box::new(MountedFixture(Arc::clone(&calls), mount_name)))
        .unwrap();
    let mut server = KhiveMcpServer::from_registry_with_meta(
        builder.build().unwrap(),
        NAMESPACE,
        "read-only-fixture",
    )
    .with_bridge_read_only(true);
    server.stdio_bridge = true;
    if matches!(mode, Mode::Local) {
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into()],
            default_namespace: Namespace::parse(NAMESPACE).unwrap(),
            actor_id: Some(ACTOR.into()),
            brain_profile: None,
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        server = server.with_runtime(runtime);
    }
    (server, calls)
}

// The forwarding seam uses a function pointer. All cases using this capture
// share the configuration ledger test lock, and drain it at each observation.
#[cfg(unix)]
static FORWARDS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

#[cfg(unix)]
fn fake_forward(
    frame: khive_runtime::DaemonRequestFrame,
    config: Option<crate::args::DaemonConfigSelection>,
    db: Option<String>,
    packs: Option<Vec<String>>,
    replay_read_only: bool,
) -> super::ForwardFuture {
    FORWARDS.lock().unwrap().push(json!({
        "frame": frame,
        "config": config.as_ref().map(crate::args::DaemonConfigSelection::path),
        "db": db,
        "packs": packs,
        "replay_read_only": replay_read_only,
    }));
    Box::pin(async { Some(Ok("fixture forwarded read".into())) })
}

fn take_forwards() -> Vec<Value> {
    #[cfg(unix)]
    return std::mem::take(&mut *FORWARDS.lock().unwrap());
    #[cfg(not(unix))]
    Vec::new()
}

async fn invoke(server: &KhiveMcpServer, params: RequestParams) -> Result<String, McpError> {
    #[cfg(unix)]
    let response = server.request_with_forward(params, fake_forward);
    #[cfg(not(unix))]
    let response = server.request_with_forward(params);
    tokio::time::timeout(WAIT, response)
        .await
        .expect("bounded fixture invocation")
}

fn request(ops: &str) -> RequestParams {
    RequestParams {
        ops: ops.into(),
        ..Default::default()
    }
}

fn response(json_text: &str) -> Value {
    serde_json::from_str(json_text).expect("JSON response")
}

fn refused_name(verb: &str) -> String {
    format!("--read-only refuses operation {verb:?}: it is not an allowed reviewed read operation")
}

fn assert_refusal(error: McpError, message: &str) {
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message.as_ref(), message);
    let details = error.data.expect("typed read-only failure");
    assert_eq!(details["kind"], "invalid_input");
    assert_eq!(details["domain_disposition"], "not_committed");
}

fn assert_no_calls(calls: &Calls) {
    assert!(calls.native.lock().unwrap().is_empty());
    assert!(calls.mounted.lock().unwrap().is_empty());
    assert!(take_forwards().is_empty());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_admits_ordinary_local_read_with_configured_identity() {
    let (server, calls) = fixture(Mode::Local);
    let ordinary = server.clone().with_bridge_read_only(false);
    let _ = take_forwards();

    let scoped_stats = format!("stats(namespace={NAMESPACE:?})");
    for (ops, storage_namespace) in [("stats()", "local"), (scoped_stats.as_str(), NAMESPACE)] {
        let params = || RequestParams {
            format: Some("json".into()),
            presentation: Some("verbose".into()),
            request_id: Some(6_708),
            ..request(ops)
        };
        let expected = tokio::time::timeout(WAIT, ordinary.request_with_cancellation(params()))
            .await
            .unwrap()
            .unwrap();
        let actual = tokio::time::timeout(WAIT, server.request_with_cancellation(params()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(actual, expected, "{ops}");
        let actual = response(&actual);
        assert_eq!(actual["summary"]["succeeded"], 1, "{ops}");
        assert_eq!(
            actual["results"][0]["result"],
            json!({"actor": ACTOR, "namespace": storage_namespace, "gate_namespace": NAMESPACE}),
            "{ops}"
        );
    }
    assert_eq!(*calls.native.lock().unwrap(), ["stats"; 4]);
    assert!(calls.mounted.lock().unwrap().is_empty());
    assert!(take_forwards().is_empty());
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_forwarded_read_matches_unrestricted_frame_and_identity() {
    use khive_runtime::{
        daemon::config_ids_compatible,
        mount_config::{MountConfig, MountToolConfig},
    };

    const MOUNT: &str = "fixture-remote";
    let (mut server, calls) = fixture_with_gate(
        Mode::Forwarding,
        Arc::new(khive_runtime::AllowAllGate),
        MOUNT,
    );
    let mut config = RuntimeConfig {
        packs: vec!["kg".into()],
        mounts: vec![MountConfig {
            name: MOUNT.into(),
            transport: "stdio".into(),
            command: "fixture-remote-mcp".into(),
            args: Vec::new(),
            env: Vec::new(),
            credential: None,
            tools: vec![MountToolConfig {
                name: "next".into(),
                effect: MountEffect::Read,
            }],
            timeout_ms: 1_000,
        }],
        ..RuntimeConfig::no_embeddings()
    };
    server.config_id = crate::server::compute_config_id(&config, None);
    let ordinary = server.clone().with_bridge_read_only(false);
    let _ = take_forwards();
    let params = || RequestParams {
        format: Some("json".into()),
        presentation: Some("verbose".into()),
        request_id: Some(6_708),
        ..request("stats()")
    };
    for candidate in [&ordinary, &server] {
        assert_eq!(
            invoke(candidate, params()).await.unwrap(),
            "fixture forwarded read"
        );
    }
    let captured = take_forwards();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0], captured[1]);
    assert_eq!(captured[0]["packs"], json!(["kg", MOUNT]));
    let frame = &captured[0]["frame"];
    assert_eq!(frame["actor_id"], ACTOR);
    assert_eq!(frame["namespace"], NAMESPACE);
    assert_eq!(frame["config_id"], ordinary.config_id());
    assert_eq!(frame["ops"], "stats()");
    assert_eq!(frame["request_id"], 6_708);
    assert_eq!(frame["from_wire"], true);
    assert_eq!(captured[0]["replay_read_only"], true);

    let forwarded_config_id = frame["config_id"].as_str().unwrap();
    assert!(config_ids_compatible(
        forwarded_config_id,
        &crate::server::compute_config_id(&config, None)
    ));
    config.packs.push("blob".into());
    assert!(!config_ids_compatible(
        forwarded_config_id,
        &crate::server::compute_config_id(&config, None)
    ));
    config.packs.truncate(1);
    config.mounts[0].command = "other-fixture-remote-mcp".into();
    assert!(!config_ids_compatible(
        forwarded_config_id,
        &crate::server::compute_config_id(&config, None)
    ));
    assert_no_calls(&calls);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_refuses_whole_invocation_before_dispatch_or_forwarding() {
    let _ = take_forwards();
    for &mode in MODES {
        let (server, calls) = fixture(mode);
        for (ops, message) in [
            ("create(help=true)", refused_name("create")),
            ("search()", refused_name("search")),
            (
                r#"{"tool":"stream.fixture_unclassified"}"#,
                refused_name("stream.fixture_unclassified"),
            ),
            ("stats() | create() | search()", refused_name("create")),
            ("[stats(), search(), create()]", refused_name("search")),
            ("[stats() | create(), search()]", refused_name("create")),
            (
                r#"[{"tool":"stats"},{"tool":"create"}]"#,
                refused_name("create"),
            ),
            ("stats() | verbs() | create()", STANDALONE.into()),
            ("[stats(), verbs()]", STANDALONE.into()),
            ("bridge.diagnostics()", refused_name("bridge.diagnostics")),
            ("bridge.share()", refused_name("bridge.share")),
            ("gtd.next()", refused_name("gtd.next")),
        ] {
            let error = invoke(&server, request(ops)).await.expect_err(ops);
            assert_refusal(error, &message);
            assert_no_calls(&calls);
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_plan_preserves_structure_and_matches_live_refusal() {
    let _ = take_forwards();
    for &mode in MODES {
        let (server, calls) = fixture(mode);
        let ordinary = server.clone().with_bridge_read_only(false);
        for (ops, refusal) in [
            ("stats() | stats()", None),
            (
                "stats() | create() | search()",
                Some(refused_name("create")),
            ),
            ("[stats(), verbs()]", Some(STANDALONE.into())),
            (
                "[stats(), bridge.diagnostics()]",
                Some(refused_name("bridge.diagnostics")),
            ),
            ("stats(", None),
        ] {
            let plan_params = || RequestParams {
                plan: Some(true),
                ..request(ops)
            };
            let baseline = response(&invoke(&ordinary, plan_params()).await.unwrap());
            let mut actual = response(&invoke(&server, plan_params()).await.unwrap());
            assert_eq!(actual["parsed"], ops != "stats(");
            if let Some(refusal) = refusal {
                let as_map = actual.as_object_mut().unwrap();
                assert_eq!(as_map.remove("admitted"), Some(Value::Bool(false)));
                assert_eq!(as_map.remove("refusal_reason"), Some(json!(refusal)));
                let error = invoke(&server, request(ops)).await.expect_err(ops);
                assert_refusal(error, &refusal);
            }
            assert_eq!(actual, baseline, "{ops}");
            assert_no_calls(&calls);
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_save_to_refuses_before_sink_or_execution() {
    let _ = take_forwards();
    let temp = tempfile::tempdir().unwrap();
    let destination = temp.path().join("sink").join("read.jsonl");
    for &mode in MODES {
        let (server, calls) = fixture(mode);
        let params = || RequestParams {
            save_to: Some(destination.to_str().unwrap().into()),
            ..request("stats()")
        };
        assert_refusal(
            invoke(&server, params()).await.unwrap_err(),
            "--read-only refuses save_to",
        );
        let error = invoke(
            &server,
            RequestParams {
                plan: Some(true),
                ..params()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(
            error.message.as_ref(),
            "plan=true cannot be combined with save_to"
        );
        assert!(!destination.parent().unwrap().exists());
        assert_no_calls(&calls);
    }
}

struct TestClient;
impl ClientHandler for TestClient {}

async fn listed_catalog(server: KhiveMcpServer) -> String {
    tokio::time::timeout(WAIT, async {
        let (server_io, client_io) = tokio::io::duplex(65_536);
        let serving = tokio::spawn(async move {
            server
                .serve(server_io)
                .await
                .unwrap()
                .waiting()
                .await
                .unwrap();
        });
        let client = TestClient.serve(client_io).await.unwrap();
        let listing = client.list_tools(None).await.unwrap();
        client.cancel().await.unwrap();
        serving.await.unwrap();
        assert_eq!(listing.tools.len(), 1);
        assert_eq!(listing.tools[0].name.as_ref(), "request");
        let description = listing.tools[0].description.as_ref().unwrap();
        description
            .split_once("\n\nVerbs registered on this server:\n")
            .expect("native verb catalog in tool description")
            .1
            .to_owned()
    })
    .await
    .expect("bounded in-process catalog exchange")
}

fn native_catalog_names(result: &Value) -> Vec<&str> {
    let mut names: Vec<_> = result["verbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["verb"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_standalone_verbs_and_tools_list_use_only_native_catalog() {
    let _ = take_forwards();
    for (verbosity, presentation, full) in [
        (CatalogVerbosity::Full, "verbose", true),
        (CatalogVerbosity::Compact, "agent", false),
    ] {
        let mut observed = Vec::new();
        for &mode in MODES {
            let (server, calls) = fixture(mode);
            let server = server.with_catalog_verbosity(verbosity);
            let mut replies = Vec::new();
            for (ops, expected) in [
                ("verbs()", vec!["stats", "verbs"]),
                (r#"verbs(pack="kg")"#, vec!["stats", "verbs"]),
                (r#"verbs(pack="gtd")"#, vec![]),
                (r#"verbs(category="Commissive")"#, vec![]),
            ] {
                let params = RequestParams {
                    format: Some("json".into()),
                    presentation: Some(presentation.into()),
                    ..request(ops)
                };
                let reply = response(&invoke(&server, params).await.unwrap());
                assert_eq!(reply["summary"]["succeeded"], 1, "{ops}: {reply}");
                let result = &reply["results"][0]["result"];
                if expected.is_empty() && presentation == "agent" {
                    // The registered catalog keeps its structural verbs array in Agent mode.
                    assert_eq!(result["verbs"], json!([]), "{ops}: {reply}");
                } else {
                    assert_eq!(native_catalog_names(result), expected, "{ops}: {reply}");
                }
                assert_eq!(result["total"], expected.len(), "{ops}");
                if ops == "verbs()" {
                    assert_eq!(result["pack_counts"]["kg"], 2);
                    assert_eq!(result["pack_counts"]["gtd"].as_u64().unwrap_or(0), 0);
                }
                replies.push(reply);
            }
            let help = invoke(
                &server,
                RequestParams {
                    presentation: Some("verbose".into()),
                    ..request("verbs(help=true)")
                },
            )
            .await
            .unwrap();
            let expected = server.registry.describe_verb("verbs").unwrap();
            assert_eq!(response(&help)["results"][0]["result"], expected);
            let catalog = listed_catalog(server).await;
            assert!(catalog.contains("stats"), "{catalog}");
            assert!(catalog.contains("verbs"), "{catalog}");
            assert_eq!(catalog.contains("Full fixture explanation."), full);
            for omit in [
                "gtd.next",
                "gtd.*",
                "stream.fixture_unclassified",
                "create —",
                "search —",
            ] {
                assert!(!catalog.contains(omit), "{omit}: {catalog}");
            }
            assert_no_calls(&calls);
            observed.push((replies, catalog));
        }
        assert!(observed.windows(2).all(|pair| pair[0] == pair[1]));
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_native_catalog_uses_the_configured_caller_gate() {
    let _ = take_forwards();
    for &mode in MODES {
        for (actors, admitted) in [(vec![ACTOR.to_owned()], true), (vec![], false)] {
            let (server, calls) = fixture_with_gate(
                mode,
                Arc::new(khive_runtime::CallerEnrollmentGate::new(actors, false)),
                "gtd",
            );
            let answer = invoke(
                &server,
                RequestParams {
                    request_id: Some(6_708),
                    ..request("verbs()")
                },
            )
            .await
            .unwrap();
            let value = response(&answer);
            let result = &value["results"][0];
            assert_eq!(result["ok"], admitted, "{value}");
            if admitted {
                assert_eq!(result["result"]["total"], 2);
            } else {
                assert_eq!(result["error"]["code"], "permission_denied", "{value}");
            }
            assert_no_calls(&calls);
        }
    }
}

#[tokio::test]
async fn read_only_refusal_annotates_an_object_plan_and_refuses_any_other_plan() {
    let (server, _calls) = fixture(Mode::Local);
    let reason = "refused by this fixture".to_string();
    let annotated: Value = serde_json::from_str(
        &server
            .annotate_read_only_refusal(r#"{"parsed":true,"stages":[]}"#, reason.clone())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(annotated["parsed"], json!(true));
    assert_eq!(annotated["admitted"], json!(false));
    assert_eq!(annotated["refusal_reason"], json!(reason));
    for plan in ["not json", "[1, 2]", "null", "\"text\""] {
        let error = server
            .annotate_read_only_refusal(plan, reason.clone())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{plan}");
        assert!(error.message.contains(&reason), "{plan}: {}", error.message);
    }
}
