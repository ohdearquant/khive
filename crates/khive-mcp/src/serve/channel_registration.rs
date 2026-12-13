//! Explicit channel composition for one host boot.

use std::sync::Arc;

use khive_channel::{Channel, ChannelRegistry};
use khive_runtime::channel_section::{ChannelConfigValidator, ChannelConfigValidators};
use khive_runtime::channel_send::{ChannelSendRoute, ChannelSendRoutes, NodeSendRoute};
use khive_runtime::RuntimeConfig;

/// Caller-owned channels to compose with the host's configured builtin channels.
///
/// Entries use the channel's exact `(kind, slug)` identity. Registration does not
/// start polling or send messages: a caller-owned driver remains responsible for
/// its channel. Builtin loops continue to drive only their own selected entries.
/// No optional transport feature is needed to construct this bundle.
#[derive(Clone, Default)]
pub struct ServeRegistrations {
    channels: ChannelRegistry,
    residents: Vec<crate::components::ResidentComponentRegistration>,
    config_validators: ChannelConfigValidators,
    send_routes: ChannelSendRoutes,
    node_send_route: Option<Arc<dyn NodeSendRoute>>,
}

impl ServeRegistrations {
    #[cfg(unix)]
    pub(super) fn require_daemon_client_compatible(&self) -> anyhow::Result<()> {
        self.require_prebuilt_compatible()?;
        anyhow::ensure!(
            self.channels.is_empty() && self.residents.is_empty(),
            "KHIVE_DAEMON_ONLY refuses local channels and residents"
        );
        Ok(())
    }

    /// Create an empty per-boot registration bundle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a component's pure, idempotent configuration check.
    ///
    /// The callback receives its exact opaque value, or `None`, before runtime
    /// construction, even when comm is not loaded. Pack activation may validate
    /// again; callbacks must not start work or depend on exactly one invocation.
    pub fn register_config_validator(
        &mut self,
        name: impl Into<String>,
        validator: ChannelConfigValidator,
    ) -> anyhow::Result<()> {
        self.config_validators.register(name, validator)?;
        Ok(())
    }

    /// Install a trusted component's complete send policy for a custom address kind.
    ///
    /// The callback owns persistence, replay handling, and transport submission.
    /// Built-in transport and local actor address kinds cannot be overridden.
    /// Use [`super::run_with_registrations`] so routes reach the runtime before
    /// pack construction. Registration itself does not call or start the route.
    pub fn register_send_route(
        &mut self,
        kind: impl Into<String>,
        route: Arc<dyn ChannelSendRoute>,
    ) -> anyhow::Result<()> {
        self.send_routes.register(kind, route)?;
        Ok(())
    }

    /// Install the node send route: the step that seals a node-addressed `comm.send` (the
    /// `khive1:` address kind, which no custom send route may claim).
    ///
    /// Accepted once per boot; a second install is refused. Use
    /// [`super::run_with_registrations`] so the route reaches the runtime configuration before
    /// construction. It is a process-local callback, so the host must be the daemon or select
    /// local dispatch. The comm pack reaches it only to seal a send in the namespace of that
    /// send. Installing it does not call the route.
    pub fn install_node_send_route(&mut self, route: Arc<dyn NodeSendRoute>) -> anyhow::Result<()> {
        if self.node_send_route.is_some() {
            anyhow::bail!("a node send route is already installed for this boot");
        }
        self.node_send_route = Some(route);
        Ok(())
    }

    pub(super) fn install_runtime_config(&self, config: &mut RuntimeConfig) -> anyhow::Result<()> {
        let proposed = config
            .channel_config_validators
            .clone()
            .with_registrations(&self.config_validators)?;
        let routes = config
            .channel_send_routes
            .clone()
            .with_registrations(&self.send_routes)?;
        let mut node_send_route = config.node_send_route.clone();
        if let Some(route) = &self.node_send_route {
            node_send_route.install(route.clone())?;
        }
        proposed.validate(&config.channel)?;
        config.channel_config_validators = proposed;
        config.channel_send_routes = routes;
        config.node_send_route = node_send_route;
        Ok(())
    }

    /// Refuse what only a boot through [`super::run_with_registrations`] can carry.
    ///
    /// Configuration validators, send routes and the node send route reach the
    /// runtime configuration before the server is built, and a resident with
    /// recipient ingress needs the ingress authority claimed before packs load.
    /// A host that builds its server first and serves it afterwards can call this
    /// before building, so it refuses before opening any store.
    pub fn require_prebuilt_compatible(&self) -> anyhow::Result<()> {
        if !self.config_validators.is_empty() || !self.send_routes.is_empty() {
            anyhow::bail!(
                "configuration validators and send routes must be installed before server construction; \
                 use run_with_registrations, or configure RuntimeConfig before building \
                 and pass only channels/residents to serve_server_with_registrations"
            );
        }
        if self.node_send_route.is_some() {
            anyhow::bail!(
                "the node send route must be installed before server construction; \
                 install it through run_with_registrations"
            );
        }
        if self.has_recipient_ingress() {
            anyhow::bail!(
                "a resident with recipient ingress needs the ingress authority claimed before \
                 the server loads packs; register it through run_with_registrations"
            );
        }
        Ok(())
    }

    /// Whether any resident registers recipient ingress, which the boot then
    /// claims and carries as a process-local callback.
    pub(super) fn has_recipient_ingress(&self) -> bool {
        self.residents
            .iter()
            .any(crate::components::ResidentComponentRegistration::has_recipient_ingress)
    }

    #[cfg(unix)]
    pub(super) fn require_local_dispatch(
        &self,
        args: &crate::args::Args,
        daemon_disabled: bool,
    ) -> anyhow::Result<()> {
        require_local_dispatch_for(
            !self.config_validators.is_empty()
                || !self.send_routes.is_empty()
                || self.node_send_route.is_some()
                || self.has_recipient_ingress(),
            args,
            daemon_disabled,
        )
    }

    /// Add one channel, refusing a duplicate caller identity rather than replacing it.
    ///
    /// A collision with a configured builtin is checked during host preparation,
    /// before any background task starts. Channel identities must remain stable.
    /// Registering a second channel of a built-in kind holds sends without a
    /// `channel_slug` until exactly one channel of that kind is registered.
    pub fn register_channel(&mut self, channel: Arc<dyn Channel>) -> anyhow::Result<()> {
        self.channels.try_register(channel)?;
        Ok(())
    }

    /// Register a captured resident for persistent-daemon startup.
    ///
    /// Names cannot collide with builtin, linked, or other caller components.
    /// The trusted resident owns its runtime policy; registration does not infer
    /// write authority from the host default runtime. Stdio and demand boots skip it.
    pub fn register_resident(
        &mut self,
        resident: crate::components::ResidentComponentRegistration,
    ) -> anyhow::Result<()> {
        let mut proposed = self.residents.clone();
        proposed.push(resident);
        crate::components::validate_resident_components(&proposed)?;
        self.residents = proposed;
        Ok(())
    }

    pub(super) fn resident_roster(
        &self,
    ) -> anyhow::Result<Vec<crate::components::ResidentComponentRegistration>> {
        crate::components::validate_resident_components(&self.residents)?;
        Ok(self.residents.clone())
    }

    pub(super) fn merge_channels(
        &self,
        builtins: impl IntoIterator<Item = Arc<dyn Channel>>,
    ) -> anyhow::Result<Arc<ChannelRegistry>> {
        let mut registry = ChannelRegistry::new();
        for channel in builtins {
            registry.try_register(channel)?;
        }
        Ok(Arc::new(registry.with_registrations(&self.channels)?))
    }
}

#[cfg(any(feature = "channel-email", feature = "channel-telegram"))]
pub(super) fn selected_channel(
    channels: &ChannelRegistry,
    expected: &Arc<dyn Channel>,
) -> Result<Arc<dyn Channel>, crate::components::ComponentError> {
    let selected = channels
        .get_by_slug(expected.kind(), &expected.slug())
        .filter(|selected| Arc::ptr_eq(selected, expected));
    selected.ok_or_else(|| {
        crate::components::ComponentError::Permanent(format!(
            "registered channel owner mismatch ({}, {})",
            expected.kind(),
            expected.slug()
        ))
    })
}

#[cfg(all(test, any(feature = "channel-email", feature = "channel-telegram")))]
pub(crate) fn isolated_test_registry(channel: Arc<dyn Channel>) -> Arc<ChannelRegistry> {
    ServeRegistrations::default()
        .merge_channels([channel])
        .expect("isolated channel fixture registry")
}

#[cfg(all(test, feature = "channel-email"))]
pub(super) fn test_channel_keys(registry: &ChannelRegistry) -> Vec<(String, String)> {
    registry
        .iter()
        .map(|(kind, slug, _)| (kind.to_owned(), slug.to_owned()))
        .collect()
}

/// The local-dispatch rule shared by both serving entrypoints.
///
/// Request forwarding does not depend on the transport or on how the server was
/// built: a non-daemon host with a file-backed store forwards to the warm daemon,
/// which has none of this process's validators, routes, node send route or
/// recipient-ingress registrations. A host carrying them must therefore be the daemon or select
/// local dispatch with `KHIVE_NO_DAEMON=1`.
#[cfg(unix)]
pub(super) fn require_local_dispatch_for(
    carries_callbacks: bool,
    args: &crate::args::Args,
    daemon_disabled: bool,
) -> anyhow::Result<()> {
    if carries_callbacks && !args.daemon && !daemon_disabled {
        anyhow::bail!(
            "caller configuration validators, send routes, the node send route and residents \
             with recipient ingress cannot be forwarded to a daemon; \
             use a daemon host or set KHIVE_NO_DAEMON=1 for local dispatch"
        );
    }
    Ok(())
}
