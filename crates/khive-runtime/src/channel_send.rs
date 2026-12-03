//! Explicit host-supplied routes for custom `comm.send` address kinds.

use std::collections::{btree_map::Entry, BTreeMap};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;
use uuid::Uuid;

use crate::comm_transport::SenderEnvelope;
use crate::{KhiveRuntime, NamespaceToken, RuntimeError, RuntimeResult};

/// Prefix of an address owned by the node channel.
pub const NODE_ADDRESS_PREFIX: &str = "khive1:";

/// Resolve the built-in prefix for a bare address kind, ignoring ASCII case.
pub fn builtin_address_prefix(kind: &str) -> Option<&'static str> {
    [
        NODE_ADDRESS_PREFIX,
        "local:",
        "email:",
        "telegram:",
        "actor:",
        "lambda:",
        "agent:",
    ]
    .into_iter()
    .find(|prefix| {
        prefix
            .strip_suffix(':')
            .is_some_and(|scheme| kind.eq_ignore_ascii_case(scheme))
    })
}

/// The complete result of a custom send operation.
pub type ChannelSendFuture<'a> = Pin<Box<dyn Future<Output = RuntimeResult<Value>> + Send + 'a>>;

/// A trusted host component's complete custom send policy.
///
/// The comm pack validates its ordinary send parameters before calling this route.
/// `params` retains the caller's original parsed values, including optional-field
/// presence and address spelling. The runtime and namespace token are the same
/// ones authorized for the dispatch. The route owns persistence, replay handling,
/// attachments, and transport submission; no legacy message write or fallback
/// follows its result. A supplied idempotency key still passes the shared key
/// validation before the route is called.
/// Installing a route does not start a channel or a resident task.
pub trait ChannelSendRoute: Send + Sync {
    fn send<'a>(
        &'a self,
        runtime: &'a KhiveRuntime,
        token: &'a NamespaceToken,
        params: Value,
    ) -> ChannelSendFuture<'a>;
}

/// Per-runtime routes, keyed by an exact custom address kind.
///
/// Register before runtime construction. Cloning copies the registration map and
/// shares its callbacks; later registrations do not alter an existing clone.
#[derive(Clone, Default)]
pub struct ChannelSendRoutes {
    routes: BTreeMap<String, (usize, Arc<dyn ChannelSendRoute>)>,
}

impl fmt::Debug for ChannelSendRoutes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChannelSendRoutes")
            .field("kinds", &self.routes.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ChannelSendRoutes {
    /// Whether no route is registered.
    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// Register an exact kind without replacing a route, a built-in transport,
    /// or a local actor address kind.
    pub fn register(
        &mut self,
        kind: impl Into<String>,
        route: Arc<dyn ChannelSendRoute>,
    ) -> RuntimeResult<()> {
        let kind = kind.into();
        if kind.is_empty()
            || kind.contains(':')
            || kind.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(RuntimeError::InvalidInput(
                "channel send kind must be nonempty and contain no colon, whitespace or control characters"
                    .into(),
            ));
        }
        if builtin_address_prefix(&kind).is_some() {
            return Err(RuntimeError::InvalidInput(format!(
                "channel send kind {kind:?} is reserved"
            )));
        }
        self.insert(kind, route)
    }

    fn insert(&mut self, kind: String, route: Arc<dyn ChannelSendRoute>) -> RuntimeResult<()> {
        let order = self.routes.len();
        match self.routes.entry(kind) {
            Entry::Vacant(entry) => {
                entry.insert((order, route));
                Ok(())
            }
            Entry::Occupied(entry) => Err(RuntimeError::InvalidInput(format!(
                "channel send kind {:?} is already registered",
                entry.key()
            ))),
        }
    }

    /// Compose already validated registrations, preserving first-collision order.
    pub fn with_registrations(mut self, added: &Self) -> RuntimeResult<Self> {
        let mut routes: Vec<_> = added.routes.iter().collect();
        routes.sort_unstable_by_key(|(_, (order, _))| *order);
        for (kind, (_, route)) in routes {
            self.insert(kind.clone(), route.clone())?;
        }
        Ok(self)
    }

    /// Select only an explicitly registered `kind:address` route.
    ///
    /// Matching is exact. Surrounding whitespace on a registered address is a
    /// refusal, not an invitation to normalize it or fall back to a local write.
    /// Unregistered recipients retain the comm pack's existing handling.
    pub fn resolve(&self, recipient: &str) -> RuntimeResult<Option<Arc<dyn ChannelSendRoute>>> {
        let Some((kind, _)) = recipient.trim().split_once(':') else {
            return Ok(None);
        };
        let Some((_, route)) = self.routes.get(kind) else {
            return Ok(None);
        };
        if recipient != recipient.trim() {
            return Err(RuntimeError::InvalidInput(
                "registered channel address must not contain surrounding whitespace".into(),
            ));
        }
        Ok(Some(Arc::clone(route)))
    }
}

/// Everything a route needs to seal one outgoing message.
pub struct NodeSealRequest<'a> {
    /// Recipient node address exactly as the caller wrote it; surrounding whitespace is refused
    /// before sealing, so this never carries any.
    pub address: &'a str,
    /// Durable identity chosen for this message before any write.
    pub logical_message_id: Uuid,
    /// Actor label of the sender; [`KhiveRuntime::seal_node_send`] refuses a label that is not the
    /// actor of its token.
    pub from_actor: &'a str,
    /// Message body.
    pub content: &'a str,
    /// Optional subject line.
    pub subject: Option<&'a str>,
    /// Optional canonical thread id.
    pub thread_id: Option<&'a str>,
    /// Namespace the send runs in; [`KhiveRuntime::seal_node_send`] refuses a request whose
    /// namespace is not the one its token authorizes.
    pub namespace: &'a str,
    /// Send time as an RFC 3339 string, taken once by the handler so the sealed envelope and the
    /// stored message agree.
    pub sent_at: &'a str,
}

/// Why a node-addressed send was refused. Each variant maps to a distinct error text, and every
/// refusal happens before any message row is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeSendRefusal {
    /// The node channel is not enabled for this deployment.
    Disabled,
    /// The recipient string is not a valid node address; carries the parser's detail.
    UnparseableAddress(String),
    /// No pinned key is known for the recipient address.
    UnknownRecipientPin(String),
    /// The node configuration is invalid; carries a bounded detail naming the field.
    InvalidConfiguration(String),
    /// The persisted node state could not be read; retrying may succeed.
    SourceUnavailable,
    /// The key facility could not provide the sender key.
    KeyUnavailable,
    /// The recipient contact lookup failed; retrying may succeed.
    ContactUnavailable,
    /// The sender actor, namespace or realm does not match the configured node binding.
    SenderBindingMismatch,
    /// Sealing the envelope failed.
    SealFailed,
    /// Pair policy is set to `shadow` or `enforce`, and evaluation is not available.
    PairPolicyUnavailable,
}

impl NodeSendRefusal {
    /// Convert the refusal into the error returned to the caller.
    pub fn into_runtime_error(self) -> RuntimeError {
        RuntimeError::InvalidInput(match self {
            Self::Disabled => {
                "send: the node channel is disabled; node addresses cannot be sent to".to_string()
            }
            Self::UnparseableAddress(detail) => {
                format!("send: `to` is not a valid node address: {detail}")
            }
            Self::UnknownRecipientPin(address) => format!(
                "send: no pinned key for recipient {address}; pin the recipient before sending"
            ),
            Self::InvalidConfiguration(detail) => {
                format!("send: node configuration is invalid: {detail}")
            }
            Self::SourceUnavailable => {
                "send: node state is unavailable; retry later".to_string()
            }
            Self::KeyUnavailable => "send: node key facility is unavailable".to_string(),
            Self::ContactUnavailable => {
                "send: node contact lookup is unavailable; retry later".to_string()
            }
            Self::SenderBindingMismatch => {
                "send: sender does not match the configured node binding".to_string()
            }
            Self::SealFailed => "send: node envelope could not be sealed".to_string(),
            Self::PairPolicyUnavailable => {
                "send: pair policy evaluation is unavailable; set pair_policy_mode to off to send node-addressed messages"
                    .to_string()
            }
        })
    }
}

/// Future returned by [`NodeSendRoute::seal`].
pub type SealFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SenderEnvelope, NodeSendRefusal>> + Send + 'a>>;

/// Seals a message for a node recipient. Implementations own address parsing, the pinned-key
/// lookup and the key facility. The returned envelope carries a placeholder `outbound_note_id`
/// that the send handler overwrites once the outbound note exists.
pub trait NodeSendRoute: Send + Sync {
    /// Seal `request` for the recipient's pinned key, or refuse without side effects.
    fn seal<'a>(&'a self, request: NodeSealRequest<'a>) -> SealFuture<'a>;
}

/// The node send route a host installed, held in [`crate::RuntimeConfig`].
///
/// A host installs it before runtime construction, through
/// `ServeRegistrations::install_node_send_route` in khive-mcp. Nothing returns the installed
/// route: it is reached only through [`KhiveRuntime::seal_node_send`], which binds each request to
/// the namespace of its send. A clone shares the installed route, which is how every per-pack
/// runtime of a multi-backend boot receives it. `Debug` says only whether a route is installed,
/// the slot is not serialized, and it is not part of the configuration identity a host and its
/// daemon compare.
///
/// A pack holding its runtime can neither read the route nor install one:
///
/// ```compile_fail,E0616
/// fn read(runtime: &khive_runtime::KhiveRuntime) {
///     let _route = &runtime.config().node_send_route.route;
/// }
/// ```
///
/// ```compile_fail,E0596
/// use std::sync::Arc;
/// use khive_runtime::channel_send::NodeSendRoute;
///
/// fn replace(runtime: &khive_runtime::KhiveRuntime, route: Arc<dyn NodeSendRoute>) {
///     runtime.config().node_send_route.install(route).unwrap();
/// }
/// ```
#[derive(Clone, Default)]
pub struct NodeSendRouteSlot {
    route: Option<Arc<dyn NodeSendRoute>>,
}

impl fmt::Debug for NodeSendRouteSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NodeSendRouteSlot")
            .field("installed", &self.route.is_some())
            .finish()
    }
}

impl NodeSendRouteSlot {
    /// Whether a route is installed.
    pub fn is_installed(&self) -> bool {
        self.route.is_some()
    }

    /// Install the route. A second install is refused and keeps the first route.
    pub fn install(&mut self, route: Arc<dyn NodeSendRoute>) -> RuntimeResult<()> {
        if self.route.is_some() {
            return Err(RuntimeError::InvalidInput(
                "a node send route is already installed".into(),
            ));
        }
        self.route = Some(route);
        Ok(())
    }
}

impl KhiveRuntime {
    /// Whether this runtime's configuration carries a node send route.
    pub fn has_node_send_route(&self) -> bool {
        self.config().node_send_route.is_installed()
    }

    /// Seal one node-addressed send through the installed route, for the send `token`
    /// authorizes.
    ///
    /// A request whose namespace is not the token's namespace, or whose sender label is not the
    /// token's actor, is refused as a sender binding mismatch, and without an installed route the
    /// send is refused as disabled; none of these reaches the route. So the route seals only a send
    /// the token could already make through `comm.send`. This binds the request to its token, not
    /// the runtime to one actor: the configuration is `Clone` and a runtime built from a clone
    /// mints tokens for its own configured actor, so holding a runtime grants what `comm.send`
    /// grants to any actor such a runtime can authorize, and the route adds nothing to it.
    ///
    /// The returned envelope is checked on three fields only: its namespace, logical message
    /// identifier and recipient address must equal the request's, or it is refused as a seal
    /// failure before anything is stored. No other field of the envelope is compared: the sender
    /// agent and recipient fields are the route's, and the route is host code installed at boot,
    /// so the runtime holds no independent value to compare them with. Sender assurance is stored
    /// as claimed whatever the route returns.
    pub async fn seal_node_send(
        &self,
        token: &NamespaceToken,
        request: NodeSealRequest<'_>,
    ) -> Result<SenderEnvelope, NodeSendRefusal> {
        if request.namespace != token.namespace().as_str() || request.from_actor != token.actor().id
        {
            return Err(NodeSendRefusal::SenderBindingMismatch);
        }
        let Some(route) = self.config().node_send_route.route.clone() else {
            return Err(NodeSendRefusal::Disabled);
        };
        let (namespace, logical_message_id, address) = (
            request.namespace,
            request.logical_message_id,
            request.address,
        );
        let envelope = route.seal(request).await?;
        if envelope.namespace != namespace
            || envelope.logical_message_id != logical_message_id
            || envelope.recipient_address != address
        {
            return Err(NodeSendRefusal::SealFailed);
        }
        Ok(envelope)
    }
}

#[cfg(test)]
mod node_send_route_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::comm_transport::SenderAssurance;

    #[derive(Default)]
    struct StandInRoute {
        calls: AtomicUsize,
    }

    impl NodeSendRoute for StandInRoute {
        fn seal<'a>(&'a self, request: NodeSealRequest<'a>) -> SealFuture<'a> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(SenderEnvelope {
                    namespace: request.namespace.to_string(),
                    logical_message_id: request.logical_message_id,
                    outbound_note_id: Uuid::nil(),
                    kind: "node".to_string(),
                    slug: "stand-in".to_string(),
                    credential_ref: "stand-in".to_string(),
                    recipient_address: request.address.to_string(),
                    protocol_version: 1,
                    sender_agent_id: Uuid::from_u128(1).to_string(),
                    sender_assurance: SenderAssurance::Claimed,
                    recipient_agent_id: Uuid::from_u128(2).to_string(),
                    recipient_device_id: Uuid::from_u128(9),
                    recipient_key_epoch: 1,
                    contact_generation: 1,
                    sender_key_epoch: 1,
                    recipient_key_fingerprint: "ab".repeat(32),
                    enc: vec![7u8; 32],
                    ciphertext: b"sealed by the stand-in".to_vec(),
                })
            })
        }
    }

    fn request<'a>(namespace: &'a str, from_actor: &'a str) -> NodeSealRequest<'a> {
        NodeSealRequest {
            address: "khive1:realm/agent",
            logical_message_id: Uuid::from_u128(5),
            from_actor,
            content: "hello node",
            subject: None,
            thread_id: None,
            namespace,
            sent_at: "2026-12-02T00:00:00Z",
        }
    }

    fn runtime_with(route: Option<Arc<dyn NodeSendRoute>>) -> KhiveRuntime {
        let mut config = crate::RuntimeConfig {
            db_path: None,
            ..crate::RuntimeConfig::no_embeddings()
        };
        if let Some(route) = route {
            config.node_send_route.install(route).expect("route");
        }
        KhiveRuntime::new(config).expect("runtime")
    }

    #[tokio::test]
    async fn the_seal_is_bound_to_the_namespace_of_its_send() {
        let route = Arc::new(StandInRoute::default());
        let runtime = runtime_with(Some(route.clone()));
        assert!(runtime.has_node_send_route());
        let token = runtime.authorize(crate::Namespace::local()).expect("token");
        let local = token.namespace().as_str().to_owned();
        let actor = token.actor().id.clone();
        let refused = runtime
            .seal_node_send(&token, request("elsewhere", &actor))
            .await
            .expect_err("a request for another namespace is refused");
        assert_eq!(refused, NodeSendRefusal::SenderBindingMismatch);
        assert_eq!(
            route.calls.load(Ordering::SeqCst),
            0,
            "the route is never reached"
        );
        let sealed = runtime
            .seal_node_send(&token, request(&local, &actor))
            .await
            .expect("a request in the token's namespace seals");
        assert_eq!(sealed.namespace, local);
        assert_eq!(route.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_seal_is_bound_to_the_sender_label_of_its_send() {
        let route = Arc::new(StandInRoute::default());
        let runtime = runtime_with(Some(route.clone()));
        let token = runtime.authorize(crate::Namespace::local()).expect("token");
        let local = token.namespace().as_str().to_owned();
        let actor = token.actor().id.clone();
        let other = format!("{actor}-other");
        for label in [other.as_str(), ""] {
            let refused = runtime
                .seal_node_send(&token, request(&local, label))
                .await
                .expect_err("a request labelled with another sender is refused");
            assert_eq!(refused, NodeSendRefusal::SenderBindingMismatch);
        }
        assert_eq!(
            route.calls.load(Ordering::SeqCst),
            0,
            "the route is never reached"
        );
        runtime
            .seal_node_send(&token, request(&local, &actor))
            .await
            .expect("a request labelled with the token's actor seals");
        assert_eq!(route.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn without_a_route_the_seal_is_refused_as_disabled() {
        let runtime = runtime_with(None);
        assert!(!runtime.has_node_send_route());
        let token = runtime.authorize(crate::Namespace::local()).expect("token");
        let local = token.namespace().as_str().to_owned();
        let actor = token.actor().id.clone();
        assert_eq!(
            runtime
                .seal_node_send(&token, request(&local, &actor))
                .await
                .unwrap_err(),
            NodeSendRefusal::Disabled
        );
    }

    #[test]
    fn a_second_install_is_refused_and_a_clone_shares_the_route() {
        let first = Arc::new(StandInRoute::default());
        let mut slot = NodeSendRouteSlot::default();
        assert!(!slot.is_installed());
        slot.install(first.clone()).expect("first install");
        assert!(slot.install(Arc::new(StandInRoute::default())).is_err());
        let kept = slot.route.as_ref().expect("route");
        let first: Arc<dyn NodeSendRoute> = first;
        assert!(Arc::ptr_eq(kept, &first), "the first route is kept");
        let clone = slot.clone();
        assert!(Arc::ptr_eq(clone.route.as_ref().expect("route"), &first));
    }

    #[test]
    fn the_configuration_debug_output_names_no_route_type() {
        let mut config = crate::RuntimeConfig::no_embeddings();
        config
            .node_send_route
            .install(Arc::new(StandInRoute::default()))
            .expect("route");
        let shown = format!("{config:?}");
        assert!(
            shown.contains("NodeSendRouteSlot { installed: true }"),
            "{shown}"
        );
        assert!(!shown.contains("StandInRoute"), "{shown}");
    }
}
