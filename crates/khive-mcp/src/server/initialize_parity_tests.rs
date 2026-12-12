//! The override adds only project admission to rmcp's default initialize contract.
//! An admitted call must preserve the complete reply and peer-info side effect.
//! A rejected call intentionally returns projects_not_prepared before either.

use std::borrow::Cow;

use khive_runtime::VerbRegistryBuilder;
use rmcp::model::{InitializeRequestParams, ProtocolVersion, RequestId, ServerConfig};
use rmcp::service::{serve_directly, RequestContext, RunningService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{json, Value};
use tokio::io::DuplexStream;

use super::KhiveMcpServer;

struct SdkDefault {
    info: ServerConfig,
    versions: Cow<'static, [ProtocolVersion]>,
}

impl SdkDefault {
    fn equivalent(server: &KhiveMcpServer) -> Self {
        Self {
            info: server.get_info(),
            versions: server.supported_protocol_versions(),
        }
    }
}

// Deliberately do not implement initialize or negotiate_initialize: the oracle is
// the pinned SDK implementation, with the same complete advertised server info.
impl ServerHandler for SdkDefault {
    fn get_info(&self) -> ServerConfig {
        self.info.clone()
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        self.versions.clone()
    }
}

struct Session<H: ServerHandler> {
    running: RunningService<RoleServer, H>,
    _client: DuplexStream,
}

impl<H: ServerHandler> Session<H> {
    fn new(handler: H, initial: Option<InitializeRequestParams>) -> Self {
        let (server, client) = tokio::io::duplex(4096);
        // Normal serve() pre-populates peer info and renegotiates the reply
        // outside initialize. That would mask deleting either line in our
        // override. Obtain a real peer without running that handshake instead.
        let running = serve_directly::<RoleServer, _, _, _, _>(handler, server, initial);
        Self {
            running,
            _client: client,
        }
    }

    fn peer_info(&self) -> Option<Value> {
        self.running
            .peer()
            .peer_info()
            .map(|info| serde_json::to_value(info.as_ref()).unwrap())
    }

    async fn initialize(&self, request: &InitializeRequestParams) -> Result<Value, ErrorData> {
        let context = RequestContext::new(RequestId::Number(7), self.running.peer().clone());
        let reply = self
            .running
            .service()
            .initialize(request.clone(), context)
            .await?;
        Ok(serde_json::to_value(reply).unwrap())
    }

    async fn finish(self) {
        self.running.cancel().await.unwrap();
    }
}

fn server() -> KhiveMcpServer {
    KhiveMcpServer::from_registry(VerbRegistryBuilder::new().build().unwrap())
}

fn request(version: &str, rich: bool, client: &str) -> InitializeRequestParams {
    let capabilities = if rich {
        json!({"experimental":{"parity":{"values":[1,2]}},
            "roots":{"listChanged":true},"sampling":{}})
    } else {
        json!({})
    };
    serde_json::from_value(json!({
        "protocolVersion":version,
        "capabilities":capabilities,
        "clientInfo":{"name":client,"version":"9.8.7","title":"Parity client"},
        "_meta":{"fixtureMarker":[client,version]},
    }))
    .unwrap()
}

#[tokio::test]
async fn admitted_initialize_matches_sdk_reply_and_peer_info_for_each_version() {
    let mut exercised_negotiation = false;
    for version in ProtocolVersion::KNOWN_VERSIONS
        .iter()
        .map(ProtocolVersion::as_str)
        .chain(std::iter::once("2099-99-99"))
    {
        for rich in [false, true] {
            let actual = server();
            let default = SdkDefault::equivalent(&actual);
            let info = serde_json::to_value(actual.get_info()).unwrap();
            assert!(info["capabilities"].get("tools").is_some());
            assert_eq!(info["serverInfo"]["name"], env!("CARGO_PKG_NAME"));
            assert!(info["instructions"]
                .as_str()
                .is_some_and(|text| !text.is_empty()));
            assert_ne!(info, serde_json::to_value(ServerConfig::default()).unwrap());
            let actual = Session::new(actual, None);
            let default = Session::new(default, None);
            assert_eq!(actual.peer_info(), None);
            assert_eq!(default.peer_info(), None);
            let request = request(version, rich, "initial-client");
            let expected_reply = default.initialize(&request).await.unwrap();
            exercised_negotiation |= expected_reply["protocolVersion"] != info["protocolVersion"];
            assert_eq!(actual.initialize(&request).await.unwrap(), expected_reply);
            assert_eq!(actual.peer_info(), default.peer_info());
            assert_eq!(
                actual.peer_info(),
                Some(serde_json::to_value(&request).unwrap())
            );
            actual.finish().await;
            default.finish().await;
        }
    }
    assert!(
        exercised_negotiation,
        "the SDK oracle must exercise negotiation beyond get_info"
    );
}

#[tokio::test]
async fn repeated_initialize_replaces_all_prior_peer_fields_like_sdk_default() {
    let actual = server();
    let default = SdkDefault::equivalent(&actual);
    let prior = request("2024-11-05", true, "old-peer");
    let actual = Session::new(actual, Some(prior.clone()));
    let default = Session::new(default, Some(prior.clone()));
    for (version, rich, name) in [
        ("2025-06-18", false, "replacement-peer"),
        ("2099-99-99", true, "latest-peer"),
    ] {
        let request = request(version, rich, name);
        let expected = default.initialize(&request).await.unwrap();
        assert_eq!(actual.initialize(&request).await.unwrap(), expected);
        assert_eq!(actual.peer_info(), default.peer_info());
        assert_eq!(
            actual.peer_info(),
            Some(serde_json::to_value(&request).unwrap())
        );
        assert_ne!(
            actual.peer_info(),
            Some(serde_json::to_value(&prior).unwrap())
        );
    }
    actual.finish().await;
    default.finish().await;
}

#[tokio::test]
async fn project_admission_is_the_only_allowed_initialize_difference() {
    // The host-role mark is process-global. This existing helper reruns only
    // this test in a private child, where no other test can flip that mark.
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    assert!(!crate::serve::is_forwarding_client());
    let mut actual = server();
    actual.projects_configured = true;
    assert!(actual.projects.is_none());
    let default = SdkDefault::equivalent(&actual);
    let prior = request("2024-11-05", false, "previous-peer");
    let actual = Session::new(actual, Some(prior.clone()));
    let default = Session::new(default, Some(prior.clone()));
    let request = request("2025-11-25", true, "refused-peer");
    let refusal = actual.initialize(&request).await.unwrap_err();
    assert_eq!(refusal.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
    let data = refusal.data.as_ref().unwrap();
    assert_eq!(data["kind"], "unavailable");
    assert_eq!(data["details"]["reason"], "projects_not_prepared");
    assert_eq!(data["domain_disposition"], "not_committed");
    assert_eq!(
        actual.peer_info(),
        Some(serde_json::to_value(&prior).unwrap())
    );
    default.initialize(&request).await.unwrap();
    assert_eq!(
        default.peer_info(),
        Some(serde_json::to_value(&request).unwrap())
    );
    actual.finish().await;
    default.finish().await;
}
