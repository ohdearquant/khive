//! ADR-007: a daemon frame never produces a call under a request scope, and a frame whose
//! visible namespaces hold an entry that does not parse is refused for that call alone.
use super::*;

const READ_SET: &str = "frame.read_set";
const CONFIG: &str = "frame-scope-test";

const HANDLERS: &[crate::HandlerDef] = &[crate::HandlerDef {
    name: READ_SET,
    description: "frame scope probe",
    visibility: khive_types::Visibility::Verb,
    category: crate::VerbCategory::Assertive,
    params: &[],
}];

struct ReadSetPack;

#[async_trait]
impl crate::PackRuntime for ReadSetPack {
    fn name(&self) -> &str {
        "frame"
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn handlers(&self) -> &'static [crate::HandlerDef] {
        HANDLERS
    }
    async fn dispatch(
        &self,
        _verb: &str,
        _params: serde_json::Value,
        _registry: &crate::VerbRegistry,
        token: &crate::NamespaceToken,
    ) -> Result<serde_json::Value, crate::RuntimeError> {
        let mut read: Vec<String> = token
            .visible_namespaces()
            .iter()
            .map(|namespace| namespace.as_str().to_owned())
            .collect();
        read.sort();
        Ok(serde_json::json!({
            "read": read,
            "scoped": token.request_scope().is_some(),
        }))
    }
}

/// Serves every frame as one call of the probe through a real registry, with the identity
/// the connection handler built from the frame.
#[derive(Clone)]
struct RegistryDispatch {
    registry: Arc<crate::VerbRegistry>,
}

fn dispatcher() -> RegistryDispatch {
    let mut builder = crate::VerbRegistryBuilder::new();
    builder.register_boxed(Box::new(ReadSetPack));
    RegistryDispatch {
        registry: Arc::new(builder.build().expect("registry")),
    }
}

#[async_trait]
impl DaemonDispatch for RegistryDispatch {
    fn plan(&self, ops: &str) -> String {
        khive_request::plan_request(ops, &Default::default()).to_string()
    }

    async fn dispatch(
        &self,
        _ops: String,
        _presentation: Option<String>,
        _presentation_per_op: Option<Vec<Option<String>>>,
        _format: Option<String>,
        _format_per_op: Option<Vec<Option<String>>>,
        _from_wire: bool,
        identity: Option<RequestIdentity>,
    ) -> Result<String, String> {
        self.registry
            .dispatch_with_identity(READ_SET, serde_json::json!({}), identity)
            .await
            .map(|result| result.to_string())
            .map_err(|error| error.to_string())
    }

    async fn warm_all(&self) {}

    fn namespace(&self) -> &str {
        "local"
    }

    fn config_id(&self) -> &str {
        CONFIG
    }
}

fn frame(visible: &[&str]) -> DaemonRequestFrame {
    let mut frame = base_request_frame(CONFIG);
    frame.ops = format!("{READ_SET}()");
    frame.actor_id = Some("frame-actor".to_owned());
    frame.visible_namespaces = visible.iter().map(|name| (*name).to_owned()).collect();
    frame
}

fn result_of(response: &DaemonResponseFrame) -> serde_json::Value {
    assert!(response.ok, "{:?}", response.error);
    serde_json::from_str(response.result.as_deref().expect("result")).expect("json result")
}

#[tokio::test]
async fn ordinary_request_returns_one_response_frame() {
    let request = frame(&["frame-shared"]);
    assert!(!request.save_response);
    let (mut client, server) = UnixStream::pair().expect("unix stream pair");
    let handle = tokio::spawn(handle_conn(server, dispatcher()));
    write_frame(&mut client, &serde_json::to_vec(&request).unwrap())
        .await
        .unwrap();
    let bytes = read_frame(&mut client).await.expect("read response frame");
    let response: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        response,
        serde_json::json!({
            "ok": true,
            "result": serde_json::json!({
                "read": ["frame-actor", "frame-shared", "local"],
                "scoped": false,
            }).to_string(),
            "error": null,
            "namespace_mismatch": false,
            "config_mismatch": false,
            "served_config_id": CONFIG,
            "version_mismatch": false,
            "daemon_protocol_version": PROTOCOL_VERSION,
            "request_id": null,
        })
    );
    handle.await.expect("connection task");
    let error = read_frame(&mut client)
        .await
        .expect_err("no further frames");
    assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
}

#[tokio::test]
async fn a_frame_with_an_unparseable_visible_namespace_is_refused_and_the_next_frame_passes() {
    let dispatcher = dispatcher();
    let refused = round_trip(dispatcher.clone(), &frame(&["frame-shared", "not valid"])).await;
    assert!(!refused.ok, "refused frame answered ok");
    let error = refused.error.unwrap_or_default();
    assert!(error.contains("not valid"), "{error}");

    // Control: the next frame, the same identity without the entry, is served.
    let served = result_of(&round_trip(dispatcher, &frame(&["frame-shared"])).await);
    assert_eq!(
        served["read"],
        serde_json::json!(["frame-actor", "frame-shared", "local"])
    );
}

/// The guarantee is structural, not this one key: the connection handler builds each call's
/// `RequestIdentity` with `scope: None` whatever the frame holds, `DaemonRequestFrame` has no
/// scope field, and `CallScope` has no serialized form, so no frame key of any name produces a
/// scope. This test sends one such key (`scope`) end to end through the handler as an example,
/// not as coverage of every key name.
#[tokio::test]
async fn a_frame_cannot_produce_a_scoped_call() {
    let mut raw = serde_json::to_value(frame(&["frame-shared"])).expect("encode frame");
    raw["scope"] = serde_json::json!({
        "write": "frame-only",
        "read": ["frame-only"],
        "owned": [],
    });
    let (mut client, server) = UnixStream::pair().expect("unix stream pair");
    let handle = tokio::spawn(handle_conn(server, dispatcher()));
    write_frame(
        &mut client,
        &serde_json::to_vec(&raw).expect("encode raw frame"),
    )
    .await
    .expect("write request frame");
    let response = read_frame(&mut client).await.expect("read response frame");
    handle.await.expect("handle_conn task panicked");
    let response: DaemonResponseFrame =
        serde_json::from_slice(&response).expect("decode response frame");
    let served = result_of(&response);
    assert_eq!(served["scoped"], false);
    assert_eq!(
        served["read"],
        serde_json::json!(["frame-actor", "frame-shared", "local"]),
        "the frame's own fields decide the read set, and a scope key is not one of them"
    );
}
