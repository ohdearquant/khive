//! `CommPack` struct, `Pack` impl, `PackRuntime` impl, and self-registration.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    EmailMessageIdDomains, KhiveRuntime, KindHook, NamespaceToken, NoteEmbeddingPolicy,
    NoteEmbeddingPolicySpec, RuntimeError, VerbRegistry,
};
use khive_storage::{SqlAccess, StorageCapability, StorageError};
use khive_types::{HandlerDef, NotePropertyPolicySpec, Pack, PropertyPolicy};

use crate::handlers;
use crate::inbox_signal::InboxSignal;
use crate::vocab::{COMM_HANDLERS, COMM_POSTGRES_MIGRATIONS, COMM_SCHEMA_PLAN_STMTS};

/// Communication pack providing twenty public `comm.*` verbs.
///
/// Stores and queries `message` notes in the standard notes table; message
/// metadata lives in the `properties` JSON column.
pub struct CommPack {
    runtime: KhiveRuntime,
    sql: Arc<dyn SqlAccess>,
    /// True only when `sql` was taken directly from `runtime.sql()` by `CommPack::new`.
    sql_from_runtime: bool,
    inbox_signal: InboxSignal,
    quarantine_retention: std::time::Duration,
    /// Instance-bound trusted channel-ingest grant (khive #1839 round 3).
    ///
    /// Previously a process-global `OnceLock` shared by every `CommPack`
    /// instance the factory ever created, regardless of which runtime or
    /// composition it belonged to — a grant to one instance leaked into
    /// every other, and a direct `CommPack::new` composition (bypassing
    /// `PackRegistry::register_packs`) could never receive it at all. Scoped
    /// to `self` so each instance's grant reflects only what was explicitly
    /// given to it.
    channel_ingest: std::sync::OnceLock<khive_runtime::ChannelIngestCapability>,
    email_message_id_domains: Result<Option<EmailMessageIdDomains>, String>,
}

impl Pack for CommPack {
    const NAME: &'static str = "comm";
    const NOTE_KINDS: &'static [&'static str] = &["message", "channel_health"];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &COMM_HANDLERS;
    const REQUIRES: &'static [&'static str] = &["kg"];
    const NOTE_PROPERTY_POLICIES: &'static [NotePropertyPolicySpec] = &[
        NotePropertyPolicySpec {
            kind: "message",
            key: "quarantined",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "message",
            key: "channel_kind",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "message",
            key: "channel_slug",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "message",
            key: "delivery_hold",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "message",
            key: "delivery_hold_reason",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "message",
            key: "delivery_hold_at",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "message",
            key: "external_id_diagnostic_note_id",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "channel_health",
            key: "channel_kind",
            policy: PropertyPolicy::OwnerOnly,
        },
        NotePropertyPolicySpec {
            kind: "channel_health",
            key: "channel_slug",
            policy: PropertyPolicy::OwnerOnly,
        },
    ];
    const NOTE_EMBEDDING_POLICIES: &'static [NoteEmbeddingPolicySpec] =
        &[NoteEmbeddingPolicySpec {
            kind: "message",
            policy: NoteEmbeddingPolicy::DefaultModel,
        }];
    const SCHEMA_PLAN: Option<khive_runtime::PackSchemaPlan> =
        Some(khive_runtime::PackSchemaPlan {
            pack: "comm",
            statements: &COMM_SCHEMA_PLAN_STMTS,
            postgres: &COMM_POSTGRES_MIGRATIONS,
        });
}

impl CommPack {
    /// Create a new `CommPack` bound to the given runtime.
    ///
    /// Holds no channel-ingest capability: `comm.ingest` fails closed with a
    /// configuration/startup error until one is granted, either
    /// automatically (registering through `PackRegistry::register_packs`
    /// under the `comm` name) or explicitly (see
    /// [`Self::new_with_channel_ingest_capability`] or
    /// [`khive_runtime::PackRuntime::accept_channel_ingest_capability`]).
    pub fn new(runtime: KhiveRuntime) -> Self {
        let sql = runtime.sql();
        Self::from_parts(runtime, sql, true)
    }

    /// Construct a comm pack backed by an explicit [`SqlAccess`] handle for its own SQL statements
    /// while retaining `runtime` for core note, attachment, and event operations.
    pub fn with_sql(runtime: KhiveRuntime, sql: Arc<dyn SqlAccess>) -> Self {
        Self::from_parts(runtime, sql, false)
    }

    fn from_parts(runtime: KhiveRuntime, sql: Arc<dyn SqlAccess>, sql_from_runtime: bool) -> Self {
        runtime.install_note_embedding_policies(<Self as Pack>::NOTE_EMBEDDING_POLICIES);
        Self {
            runtime,
            sql,
            sql_from_runtime,
            inbox_signal: InboxSignal::new(),
            quarantine_retention: std::time::Duration::from_secs(14 * 24 * 60 * 60),
            channel_ingest: std::sync::OnceLock::new(),
            email_message_id_domains: EmailMessageIdDomains::from_env(),
        }
    }

    /// Explicit composition of the selected email channel's domain policy.
    pub fn new_with_email_message_id_domains(
        runtime: KhiveRuntime,
        domains: EmailMessageIdDomains,
    ) -> Self {
        Self::new(runtime).with_email_message_id_domains(domains)
    }

    pub fn with_email_message_id_domains(mut self, domains: EmailMessageIdDomains) -> Self {
        self.email_message_id_domains = Ok(Some(domains));
        self
    }

    /// Create a new `CommPack` with the trusted channel-ingest capability
    /// already granted — for composition roots that construct packs
    /// directly rather than going through `PackRegistry::register_packs`.
    pub fn new_with_channel_ingest_capability(
        runtime: KhiveRuntime,
        capability: khive_runtime::ChannelIngestCapability,
    ) -> Self {
        let pack = Self::new(runtime);
        let _ = pack.channel_ingest.set(capability);
        pack
    }

    /// Set how long a quarantined message and its original-byte attachment
    /// remain live before the channel poller's expiry pass removes them.
    pub fn with_quarantine_retention(mut self, retention: std::time::Duration) -> Self {
        self.quarantine_retention = retention;
        self
    }

    pub(crate) fn runtime(&self) -> &KhiveRuntime {
        &self.runtime
    }

    pub(crate) fn sql(&self) -> &dyn SqlAccess {
        self.sql.as_ref()
    }

    /// True when `self.sql` is known to be `self.runtime`'s own SQL store.
    pub(crate) fn sql_matches_runtime(&self) -> bool {
        if self.sql_from_runtime {
            return true;
        }
        let runtime_sql = self.runtime.sql();
        if Arc::ptr_eq(&self.sql, &runtime_sql) {
            return true;
        }
        self.sql.dialect() == runtime_sql.dialect()
            && self
                .sql
                .database_path()
                .zip(runtime_sql.database_path())
                .is_some_and(|(pack_path, runtime_path)| pack_path == runtime_path)
    }

    fn require_matching_sql(&self, operation: &'static str) -> Result<(), RuntimeError> {
        if self.sql_matches_runtime() {
            return Ok(());
        }
        Err(RuntimeError::Storage(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: operation.into(),
            message: format!(
                "{operation}: the comm pack's SQL store ({:?}) and the runtime's SQL store ({:?}) differ",
                self.sql.dialect(),
                self.runtime.sql().dialect(),
            ),
        }))
    }

    pub(crate) fn channel_ingest_capability(
        &self,
    ) -> Option<&khive_runtime::ChannelIngestCapability> {
        self.channel_ingest.get()
    }

    /// This pack holds no shared host state.
    fn node_host_state(&self) -> Option<std::sync::Arc<dyn std::any::Any + Send + Sync>> {
        None
    }

    /// Component validation shares the runtime bound to this pack instance.
    fn validate_channel_config(&self) -> Result<(), RuntimeError> {
        let config = self.runtime.config();
        config.channel_config_validators.validate(&config.channel)
    }
}

/// Message properties established only by trusted transport bookkeeping.
///
/// `comm.health` interprets quarantine/channel fields as transport evidence;
/// outbound delivery and inbound thread resolution trust `external_id` as a
/// transport identity; the outbox keeps a message with an unverifiable stored
/// Message-ID out of delivery through the `delivery_hold*` fields and links
/// its diagnostic note through `external_id_diagnostic_note_id`. Generic
/// message creates/updates must not forge any of these fields. `comm.ingest`
/// writes through the trusted ingest path, while the internal outbox claim
/// establishes outbound `external_id` later and the outbox's owner-side hold
/// establishes the delivery-hold and diagnostic fields.
const TRANSPORT_OWNED_MESSAGE_PROPERTIES: &[&str] = &[
    "quarantined",
    "channel_kind",
    "channel_slug",
    "external_id",
    "delivery_hold",
    "delivery_hold_reason",
    "delivery_hold_at",
    "external_id_diagnostic_note_id",
];

fn transport_owned_message_property_named_in(
    properties: &serde_json::Map<String, Value>,
) -> Option<&'static str> {
    TRANSPORT_OWNED_MESSAGE_PROPERTIES
        .iter()
        .copied()
        .find(|key| properties.contains_key(*key))
}

fn refuse_transport_owned_message_property(key: &str) -> RuntimeError {
    if key == "external_id" {
        return RuntimeError::InvalidInput(
            "`external_id` is transport-owned on a `message` note and cannot be supplied by a \
             generic record mutation; only the internal outbox claim or `comm.ingest` may \
             establish it"
                .into(),
        );
    }
    if matches!(
        key,
        "delivery_hold"
            | "delivery_hold_reason"
            | "delivery_hold_at"
            | "external_id_diagnostic_note_id"
    ) {
        return RuntimeError::InvalidInput(format!(
            "`{key}` is transport-owned on a `message` note and cannot be supplied by a generic \
             record mutation; only the internal outbox owner-side hold may establish \
             delivery-hold and diagnostic fields"
        ));
    }
    RuntimeError::InvalidInput(format!(
        "`{key}` is transport-owned on a `message` note and cannot be supplied by a generic \
         record mutation; only `comm.ingest` may establish quarantine disposition and channel \
         provenance"
    ))
}

/// A forum post is written only by `comm.topic_open` and `comm.post`, and no verb changes it
/// afterwards (ADR-040, forum topics amendment). The guard sits in this hook, not in the note-write
/// validator, because the validator also runs inside the atomic writer that stores the posts.
fn refuse_topic_post_mutation(message: &str) -> RuntimeError {
    khive_types::KhiveError::invalid_input(message.to_string())
        .with_details(khive_types::Details::new_owned([(
            "reason",
            "topic_post".to_string(),
        )]))
        .into()
}

#[derive(Debug, Default)]
struct MessageHook;

#[async_trait]
impl KindHook for MessageHook {
    async fn prepare_create(
        &self,
        _runtime: &KhiveRuntime,
        args: &mut Value,
    ) -> Result<(), RuntimeError> {
        let properties = args.get("properties").and_then(Value::as_object);
        if let Some(key) = properties.and_then(transport_owned_message_property_named_in) {
            return Err(refuse_transport_owned_message_property(key));
        }
        if properties.is_some_and(|properties| properties.contains_key("topic")) {
            return Err(refuse_topic_post_mutation(
                "`topic` is set on a `message` note only by comm.topic_open and comm.post",
            ));
        }
        Ok(())
    }

    async fn validate_note_update(
        &self,
        _runtime: &KhiveRuntime,
        _token: &NamespaceToken,
        note: &khive_storage::Note,
        properties: Option<&Value>,
    ) -> Result<(), RuntimeError> {
        if let Some(key) = properties
            .and_then(Value::as_object)
            .and_then(transport_owned_message_property_named_in)
        {
            return Err(refuse_transport_owned_message_property(key));
        }
        if note
            .properties
            .as_ref()
            .is_some_and(|stored| stored.get("topic").is_some())
        {
            return Err(refuse_topic_post_mutation(
                "a forum post does not change; write a correction with comm.post and list the \
                 corrected number in `cites`",
            ));
        }
        if properties
            .and_then(Value::as_object)
            .is_some_and(|properties| properties.contains_key("topic"))
        {
            return Err(refuse_topic_post_mutation(
                "`topic` is set on a `message` note only by comm.topic_open and comm.post",
            ));
        }
        Ok(())
    }

    async fn validate_note_delete(
        &self,
        _runtime: &KhiveRuntime,
        _token: &NamespaceToken,
        note: &khive_storage::Note,
        _hard: bool,
    ) -> Result<(), RuntimeError> {
        if note
            .properties
            .as_ref()
            .is_some_and(|stored| stored.get("topic").is_some())
        {
            return Err(refuse_topic_post_mutation(
                "a forum post is not deleted: its topic numbers posts without gaps; write a \
                 correction with comm.post and list the corrected number in `cites`",
            ));
        }
        Ok(())
    }
}

/// Keeps shared mutations from changing the derived identity of `channel_health` rows.
#[derive(Debug, Default)]
struct ChannelHealthHook;

#[async_trait]
impl KindHook for ChannelHealthHook {
    async fn prepare_create(
        &self,
        _runtime: &KhiveRuntime,
        _args: &mut Value,
    ) -> Result<(), RuntimeError> {
        // A `channel_health` row is addressed, not searched: `handle_heartbeat` derives a v5
        // UUID from the namespace, channel kind and slug and writes at that id, so one channel
        // keeps exactly one health row that later heartbeats update in place. A row created
        // through a generic path gets a fresh random id instead — one no heartbeat will ever
        // find or update, and one `comm.health` nevertheless reports as an additional channel,
        // because it queries by kind. Unlike a row missing its defaults or its validation, this
        // one cannot be repaired by reading it: it has content, a kind and a timestamp, and it
        // looks complete. The defect is in its identity.
        //
        // The refusal lives here, in the pack that owns the kind, rather than in the generic
        // create handler, because this hook is where all three admitting paths converge: shared
        // `create`, a `stream.batch` write member, and standalone `stream.append` all call it
        // before writing the note. In a batch, the refusal aborts preparation before any sibling
        // commits. A hook also exists only when the pack that owns it is registered, so the
        // refusal can never reach a caller who has no `comm.heartbeat` to dispatch — the hook's
        // existence is that capability check, with nothing to ask the registry.
        //
        // Falsifier: if `create` ever accepts a caller-supplied id, the derivation could be
        // applied on all three paths instead and this refusal would be the wrong shape.
        khive_runtime::hooks::refuse_shared_create("channel_health", "comm.heartbeat")
            .prepare_create(_runtime, _args)
            .await
    }

    async fn validate_note_update(
        &self,
        _runtime: &KhiveRuntime,
        _token: &NamespaceToken,
        _note: &khive_storage::Note,
        properties: Option<&Value>,
    ) -> Result<(), RuntimeError> {
        if let Some(properties) = properties.and_then(Value::as_object) {
            for key in ["channel_kind", "channel_slug"] {
                if properties.contains_key(key) {
                    return Err(RuntimeError::InvalidInput(format!(
                        "`{key}` is not patchable on a `channel_health` note: \
                         `comm.heartbeat` derives its id from the namespace, channel kind \
                         and slug; changing a coordinate would detach the row from that \
                         identity. Omit `{key}` from the patch and use `comm.heartbeat` \
                         to report a channel's health"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Derive a `message` note's authored-by identity from the authorization
/// token, whatever the caller supplied.
///
/// `comm.send` already resolves `from_actor` from `token.actor().id`
/// (`handlers.rs::handle_send`); this is that same resolution applied at the
/// runtime note-write, so a `message` row's `from_actor` is a function of the
/// token on every write path rather than of caller input on some of them. The
/// derived value therefore names the actor whose token performed the write —
/// on the proposal-apply path that is the applying caller, not the proposer
/// who composed the changeset.
///
/// `from_actor` is derived, while transport-owned quarantine disposition and
/// channel provenance are refused on every covered generic/proposal write.
/// `direction` and `sent_at` are equally identity-bearing (they are preserved
/// through `merge` and refused by `update`), but neither is a function of the
/// token: `dual_write_message` writes an inbound copy with
/// `direction="inbound"` under the sender's own token, and `comm.ingest` carries
/// a transport-supplied `sent_at`. Deriving either here would overwrite a value
/// a legitimate caller must set.
///
/// Kinds other than `message` pass through this validator untouched: the
/// runtime holds one validator slot for all packs. comm's own `channel_health`
/// is answered elsewhere — `ChannelHealthHook::prepare_create` refuses shared
/// creation of that kind outright, because what goes wrong there is the row's
/// identity rather than a field this validator could derive.
pub(crate) fn derive_message_identity(
    kind: &str,
    actor_id: &str,
    properties: Option<Value>,
) -> Result<Option<Value>, RuntimeError> {
    if kind != "message" {
        return Ok(properties);
    }
    let mut props = match properties {
        Some(Value::Object(map)) => map,
        Some(other) => {
            return Err(RuntimeError::InvalidInput(format!(
                "a `message` note's properties must be a JSON object, got: {other}"
            )));
        }
        None => serde_json::Map::new(),
    };
    if let Some(key) = transport_owned_message_property_named_in(&props) {
        return Err(refuse_transport_owned_message_property(key));
    }
    props.insert(
        "from_actor".to_string(),
        Value::String(actor_id.to_string()),
    );
    Ok(Some(Value::Object(props)))
}

struct CommPackFactory;

impl khive_runtime::PackFactory for CommPackFactory {
    khive_runtime::pack_factory_metadata!(CommPack);
    fn create(&self, runtime: KhiveRuntime) -> Box<dyn khive_runtime::PackRuntime> {
        Box::new(CommPack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&CommPackFactory) }

#[async_trait]
impl PackRuntime for CommPack {
    khive_runtime::pack_runtime_metadata!();
    fn host_state(&self) -> Option<std::sync::Arc<dyn std::any::Any + Send + Sync>> {
        self.node_host_state()
    }
    fn validate_config(&self) -> Result<(), RuntimeError> {
        self.validate_channel_config()
    }
    fn note_property_policies(&self) -> &'static [NotePropertyPolicySpec] {
        <Self as Pack>::NOTE_PROPERTY_POLICIES
    }
    fn kind_hook(&self, kind: &str) -> Option<std::sync::Arc<dyn KindHook>> {
        match kind {
            "message" => Some(std::sync::Arc::new(MessageHook)),
            "channel_health" => Some(std::sync::Arc::new(ChannelHealthHook)),
            _ => None,
        }
    }
    fn register_note_write_validator(&self, runtime: &KhiveRuntime) {
        runtime.install_note_write_validator(std::sync::Arc::new(derive_message_identity));
    }
    fn accept_channel_ingest_capability(&self, capability: khive_runtime::ChannelIngestCapability) {
        let _ = self.channel_ingest.set(capability);
    }
    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        _registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        match verb {
            "comm.suppression_add" => {
                handlers::handle_suppression_add_with_sql(self.runtime(), self.sql(), token, params)
                    .await
            }
            "comm.suppression_list" => {
                handlers::handle_suppression_list_with_sql(
                    self.runtime(),
                    self.sql(),
                    token,
                    params,
                )
                .await
            }
            "comm.suppression_remove" => {
                self.require_matching_sql("comm_suppression_remove_split_store")?;
                handlers::handle_suppression_remove_with_sql(
                    self.runtime(),
                    self.sql(),
                    token,
                    params,
                )
                .await
            }
            "comm.withheld_body" => {
                handlers::handle_withheld_body(self.runtime(), token, params).await
            }
            "comm.send" => {
                self.require_matching_sql("comm_send_split_store")?;
                handlers::handle_send_with_sql(
                    self.runtime(),
                    self.sql(),
                    &self.inbox_signal,
                    token,
                    params,
                )
                .await
            }
            "comm.delivered" => handlers::handle_delivered(self.runtime(), token, params).await,
            "comm.transport_status" => {
                handlers::handle_transport_status(self.runtime(), token, params).await
            }
            "comm.inbox" => {
                handlers::handle_inbox(self.runtime(), &self.inbox_signal, token, params).await
            }
            "comm.read" => {
                self.require_matching_sql("comm_read_split_store")?;
                handlers::handle_read(self.runtime(), token, params).await
            }
            "comm.mark_read" => {
                self.require_matching_sql("comm_mark_read_split_store")?;
                handlers::handle_mark_read(self.runtime(), token, params).await
            }
            "comm.unread" => handlers::handle_unread(self.runtime(), token, params).await,
            "comm.reply" => {
                self.require_matching_sql("comm_reply_split_store")?;
                handlers::handle_reply_with_sql(
                    self.runtime(),
                    self.sql(),
                    &self.inbox_signal,
                    &self.email_message_id_domains,
                    token,
                    params,
                )
                .await
            }
            "comm.thread" => {
                self.require_matching_sql("comm_thread_split_store")?;
                handlers::handle_thread_with_sql(self.runtime(), self.sql(), token, params).await
            }
            "comm.topic_open" => {
                self.require_matching_sql("comm_topic_open_split_store")?;
                handlers::handle_topic_open_with_sql(
                    self.runtime(),
                    self.sql(),
                    &self.inbox_signal,
                    token,
                    params,
                )
                .await
            }
            "comm.post" => {
                self.require_matching_sql("comm_post_split_store")?;
                handlers::handle_post_with_sql(
                    self.runtime(),
                    self.sql(),
                    &self.inbox_signal,
                    token,
                    params,
                )
                .await
            }
            "comm.topic_members" => {
                handlers::handle_topic_members_with_sql(self.runtime(), self.sql(), token, params)
                    .await
            }
            "comm.topics" => {
                self.require_matching_sql("comm_topics_split_store")?;
                handlers::handle_topics_with_sql(self.runtime(), self.sql(), token, params).await
            }
            "comm.ingest" => {
                self.require_matching_sql("comm_ingest_split_store")?;
                handlers::handle_ingest(
                    self.runtime(),
                    &self.inbox_signal,
                    self.channel_ingest_capability(),
                    &self.email_message_id_domains,
                    token,
                    params,
                    self.quarantine_retention,
                )
                .await
            }
            "comm.cleanup_expired_quarantine" => {
                handlers::handle_cleanup_expired_quarantine(
                    self.runtime(),
                    token,
                    params,
                    self.quarantine_retention,
                )
                .await
            }
            "comm.heartbeat" => handlers::handle_heartbeat(self.runtime(), token, params).await,
            "comm.health" => {
                self.require_matching_sql("comm_health_split_store")?;
                handlers::handle_health_with_sql(self.runtime(), self.sql(), token, params).await
            }
            "comm.quiet" => handlers::handle_quiet(self.runtime(), token, params),
            "comm.probe" => {
                self.require_matching_sql("comm_probe_split_store")?;
                handlers::handle_probe_with_sql(self.runtime(), self.sql(), token, params).await
            }
            "comm.cursor_get" => handlers::handle_cursor_get_with_sql(self.sql(), params).await,
            "comm.cursor_commit" => {
                handlers::handle_cursor_commit_with_sql(self.sql(), params).await
            }
            _ => Err(RuntimeError::InvalidInput(format!(
                "comm pack does not handle verb {verb:?}"
            ))),
        }
    }
}

#[cfg(test)]
#[path = "pack_help_tests.rs"]
mod help_tests;

#[cfg(test)]
#[path = "pack_message_identity_tests.rs"]
mod message_identity_tests;

#[cfg(test)]
mod channel_config_tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use khive_runtime::channel_section::ChannelConfigValidator;
    use khive_runtime::{
        runtime_config_from_khive_config, KhiveConfig, KhiveRuntime, PackRegistry, RuntimeConfig,
        RuntimeError, VerbRegistryBuilder,
    };
    use khive_types::Pack;

    fn pack_names() -> Vec<String> {
        vec![
            <khive_pack_kg::KgPack as Pack>::NAME.into(),
            <super::CommPack as Pack>::NAME.into(),
        ]
    }

    fn runtime(value: i64, validator: Option<ChannelConfigValidator>) -> KhiveRuntime {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            format!("[channel]\nstand_in = {value}\nunknown = 'retained without activation'\n"),
        )
        .unwrap();
        let loaded = KhiveConfig::load(Some(&path)).unwrap().unwrap();
        let mut config = RuntimeConfig {
            db_path: None,
            brain_profile: None,
            packs: pack_names(),
            ..RuntimeConfig::no_embeddings()
        };
        if let Some(validator) = validator {
            config
                .channel_config_validators
                .register("stand_in", validator)
                .unwrap();
        }
        KhiveRuntime::new(runtime_config_from_khive_config(&loaded, config)).unwrap()
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn automatic_comm_pack_validates_its_exact_config_before_activation() {
        let observations = Arc::new(Mutex::new(Vec::new()));
        let observed = observations.clone();
        let runtime = runtime(
            41,
            Some(Arc::new(move |value| {
                observed.lock().unwrap().push(value.cloned());
                Ok(())
            })),
        );
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&pack_names(), runtime.clone(), &mut builder).unwrap();
        assert!(
            observations.lock().unwrap().is_empty(),
            "registration must not activate components"
        );
        let _registry = builder
            .build()
            .expect("registered component config is valid");
        assert_eq!(
            *observations.lock().unwrap(),
            vec![Some(toml::Value::Integer(41))],
            "automatic comm factory must validate the exact opaque component value"
        );
        assert_eq!(
            runtime
                .config()
                .channel
                .get("unknown")
                .and_then(toml::Value::as_str),
            Some("retained without activation")
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn automatic_comm_pack_refuses_registered_invalid_config_but_keeps_unknown_values() {
        let unregistered = runtime(7, None);
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&pack_names(), unregistered, &mut builder).unwrap();
        let _registry = builder
            .build()
            .expect("unregistered raw scalar remains inert");

        let invalid = runtime(
            7,
            Some(Arc::new(|value| {
                assert_eq!(value, Some(&toml::Value::Integer(7)));
                Err(RuntimeError::InvalidInput(
                    "stand_in requires a table".into(),
                ))
            })),
        );
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&pack_names(), invalid, &mut builder).unwrap();
        let result = builder.build();
        assert!(
            matches!(result, Err(RuntimeError::InvalidInput(ref message)) if message == "stand_in requires a table"),
            "automatic comm activation must preserve the component's typed refusal"
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn automatic_multi_backend_comm_uses_the_selected_runtime_validator() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let default_calls = calls.clone();
        let default_runtime = runtime(
            11,
            Some(Arc::new(move |_| {
                default_calls.lock().unwrap().push("default");
                Err(RuntimeError::InvalidInput("wrong runtime selected".into()))
            })),
        );
        let selected_calls = calls.clone();
        let selected_runtime = runtime(
            29,
            Some(Arc::new(move |value| {
                assert_eq!(value, Some(&toml::Value::Integer(29)));
                selected_calls.lock().unwrap().push("comm");
                Ok(())
            })),
        );
        let runtimes = HashMap::from([("comm".into(), selected_runtime)]);
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs_with_runtimes(
            &pack_names(),
            &runtimes,
            &default_runtime,
            &mut builder,
        )
        .unwrap();
        let _registry = builder.build().expect("selected comm runtime is valid");
        assert_eq!(
            *calls.lock().unwrap(),
            ["comm"],
            "multi-backend comm activation must use its selected runtime, not the default"
        );
    }
}

#[cfg(test)]
mod split_store_tests {
    use khive_runtime::{
        KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError,
        VerbRegistryBuilder,
    };
    use khive_storage::{SqlStatement, StorageCapability, StorageError};
    use serde_json::json;

    use super::CommPack;

    fn memory_runtime(actor: &str) -> KhiveRuntime {
        KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into(), "comm".into()],
            actor_id: Some(actor.into()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory SQLite runtime")
    }

    fn file_runtime(path: &std::path::Path, actor: &str) -> KhiveRuntime {
        KhiveRuntime::new(RuntimeConfig {
            db_path: Some(path.to_path_buf()),
            packs: vec!["kg".into(), "comm".into()],
            actor_id: Some(actor.into()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("file-backed SQLite runtime")
    }

    #[test]
    fn sql_matches_runtime_distinguishes_same_and_different_stores() {
        let mem_a = memory_runtime("maintainer");
        let mem_b = memory_runtime("maintainer");

        // CommPack::new records that its handle came from runtime.sql(), even in memory.
        assert!(CommPack::new(mem_a.clone()).sql_matches_runtime());

        // Two pathless in-memory handles supplied via with_sql cannot be told apart from here,
        // even when the second handle came from calling mem_a.sql() separately (each call to
        // StorageBackend::sql() allocates a fresh Arc).
        assert!(!CommPack::with_sql(mem_a.clone(), mem_a.sql()).sql_matches_runtime());
        assert!(!CommPack::with_sql(mem_a.clone(), mem_b.sql()).sql_matches_runtime());

        // File-backed SQLite stores expose their canonical database_path().
        let dir = tempfile::tempdir().expect("tempdir");
        let path_a = dir.path().join("a.db");
        let path_b = dir.path().join("b.db");
        let file_a = file_runtime(&path_a, "maintainer");
        let file_b = file_runtime(&path_b, "maintainer");

        assert!(CommPack::new(file_a.clone()).sql_matches_runtime());
        assert!(CommPack::with_sql(file_a.clone(), file_a.sql()).sql_matches_runtime());
        assert!(!CommPack::with_sql(file_a, file_b.sql()).sql_matches_runtime());
    }

    #[tokio::test]
    async fn file_backed_with_sql_same_path_keeps_existing_behavior_and_different_path_refuses() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file_a = file_runtime(&dir.path().join("a.db"), "maintainer");
        let file_b = file_runtime(&dir.path().join("b.db"), "maintainer");

        // Same file via with_sql: comm.send and comm.probe work as today.
        let mut same_builder = VerbRegistryBuilder::new();
        same_builder.with_actor_id(Some("maintainer".into()));
        PackRegistry::register_packs(&["kg".into()], file_a.clone(), &mut same_builder).unwrap();
        same_builder.register(CommPack::with_sql(file_a.clone(), file_a.sql()));
        let same_registry = same_builder.build().unwrap();
        same_registry
            .apply_schema_plans_with_map(&Default::default(), file_a.backend())
            .unwrap();

        let id = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some("alice".into()),
            ..Default::default()
        };
        let sent = same_registry
            .dispatch_with_identity(
                "comm.send",
                json!({"to": "bob", "subject": "Hi", "content": "same store"}),
                Some(id.clone()),
            )
            .await
            .expect("same-path file-backed with_sql serves comm.send");
        assert!(sent["full_id"].is_string());

        let bob = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some("bob".into()),
            ..Default::default()
        };
        let probed = same_registry
            .dispatch_with_identity("comm.probe", json!({"actor": "bob"}), Some(bob.clone()))
            .await
            .expect("same-path file-backed with_sql serves comm.probe");
        assert_eq!(probed["new_messages"].as_array().unwrap().len(), 1);

        // Different file via with_sql: comm.send and comm.probe refuse by name without writing.
        let mut split_builder = VerbRegistryBuilder::new();
        split_builder.with_actor_id(Some("maintainer".into()));
        PackRegistry::register_packs(&["kg".into()], file_a.clone(), &mut split_builder).unwrap();
        split_builder.register(CommPack::with_sql(file_a.clone(), file_b.sql()));
        let split_registry = split_builder.build().unwrap();
        split_registry
            .apply_schema_plans_with_map(&Default::default(), file_b.backend())
            .unwrap();

        let err = split_registry
            .dispatch_with_identity("comm.probe", json!({"actor": "bob"}), Some(bob))
            .await
            .expect_err("split SQLite stores must refuse comm.probe");
        assert!(
            matches!(
                err,
                RuntimeError::Storage(StorageError::Unsupported {
                    capability: StorageCapability::Sql,
                    ref operation,
                    ..
                }) if operation == "comm_probe_split_store"
            ),
            "expected comm_probe_split_store refusal, got {err:?}"
        );

        let before_notes = {
            let mut r = file_a.sql().reader().await.unwrap();
            r.query_row(SqlStatement::new("SELECT COUNT(*) AS n FROM notes", vec![]))
                .await
                .unwrap()
                .unwrap()
                .i64("n")
                .unwrap()
        };
        let send_err = split_registry
            .dispatch_with_identity(
                "comm.send",
                json!({"to": "bob", "subject": "Blocked", "content": "should not write"}),
                Some(id),
            )
            .await
            .expect_err("split SQLite stores must refuse comm.send");
        assert!(
            matches!(
                send_err,
                RuntimeError::Storage(StorageError::Unsupported {
                    capability: StorageCapability::Sql,
                    ref operation,
                    ..
                }) if operation == "comm_send_split_store"
            ),
            "expected comm_send_split_store refusal, got {send_err:?}"
        );
        let after_notes = {
            let mut r = file_a.sql().reader().await.unwrap();
            r.query_row(SqlStatement::new("SELECT COUNT(*) AS n FROM notes", vec![]))
                .await
                .unwrap()
                .unwrap()
                .i64("n")
                .unwrap()
        };
        assert_eq!(before_notes, after_notes);

        // Pack-table-only cursor verbs keep working across the split.
        let cursor = split_registry
            .dispatch_with_identity(
                "comm.cursor_commit",
                json!({
                    "channel_kind": "email",
                    "channel_slug": "support",
                    "source": "imap",
                    "generation": 1,
                    "high_water": 7
                }),
                Some(RequestIdentity {
                    namespace: "local".into(),
                    actor_id: Some("maintainer".into()),
                    ..Default::default()
                }),
            )
            .await
            .expect("pack-table-only cursor_commit still works in split");
        assert_eq!(cursor["high_water"], 7);
    }
}
