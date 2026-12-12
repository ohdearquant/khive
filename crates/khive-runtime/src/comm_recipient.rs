//! Trusted in-process recipient ingest (ADR-105, the amendments of 2026-10-30
//! and 2026-12-02). No registry verb dispatches this API.
//!
//! A delivery commits only through [`KhiveRuntime::ingest_verified_recipient`],
//! under a [`RecipientIngress`] handle. The serving host claims a runtime's
//! [`IngressAuthority`] once, before any pack is loaded, and registers each
//! transport channel under it. Pack loading claims and drops the authority of
//! every runtime it hands to a pack, so code that holds only a runtime can
//! neither register a channel nor obtain a handle.
//!
//! The host side:
//!
//! ```no_run
//! use khive_channel::InboundReceiptTicket;
//! use khive_runtime::comm_recipient::{RecipientEnrollment, VerifiedInboundContent};
//! use khive_runtime::{KhiveRuntime, RuntimeResult};
//!
//! async fn host(runtime: KhiveRuntime, ticket: InboundReceiptTicket) -> RuntimeResult<()> {
//!     let authority = runtime.claim_ingress_authority()?;
//!     let enrollment = RecipientEnrollment {
//!         realm: "example".into(),
//!         agent_id: uuid::Uuid::new_v4().to_string(),
//!         device_id: uuid::Uuid::new_v4(),
//!         key_epoch: 1,
//!     };
//!     let handle = runtime
//!         .register_recipient_ingress(&authority, "khive", "device", enrollment, "lambda:receiver", "local")
//!         .await?;
//!     let content =
//!         VerifiedInboundContent::message("hello", None, None, None, None, "2026-09-01T12:34:56Z");
//!     runtime
//!         .ingest_verified_recipient(&handle, ticket, content, Vec::new())
//!         .await?;
//!     Ok(())
//! }
//! ```
//!
//! Neither value can be built, cloned or deserialized outside this crate:
//!
//! ```compile_fail
//! use khive_runtime::comm_recipient::IngressAuthority;
//! fn forge() -> IngressAuthority {
//!     IngressAuthority { instance: 1 }
//! }
//! ```
//!
//! ```compile_fail
//! use khive_runtime::comm_recipient::{RecipientEnrollment, RecipientIngress};
//! fn forge(enrollment: RecipientEnrollment, token: khive_runtime::NamespaceToken) -> RecipientIngress {
//!     RecipientIngress {
//!         instance: 1,
//!         generation: 1,
//!         kind: "khive".into(),
//!         slug: "device".into(),
//!         enrollment,
//!         actor: "lambda:receiver".into(),
//!         token,
//!     }
//! }
//! ```
//!
//! ```compile_fail
//! use khive_runtime::comm_recipient::IngressAuthority;
//! fn duplicate(authority: IngressAuthority) -> (IngressAuthority, IngressAuthority) {
//!     (authority.clone(), authority)
//! }
//! ```
//!
//! ```compile_fail
//! use khive_runtime::comm_recipient::RecipientIngress;
//! fn duplicate(handle: RecipientIngress) -> (RecipientIngress, RecipientIngress) {
//!     (handle.clone(), handle)
//! }
//! ```
//!
//! ```compile_fail
//! use khive_runtime::comm_recipient::IngressAuthority;
//! fn read(json: &str) -> IngressAuthority {
//!     serde_json::from_str(json).unwrap()
//! }
//! ```
//!
//! ```compile_fail
//! use khive_runtime::comm_recipient::RecipientIngress;
//! fn read(json: &str) -> RecipientIngress {
//!     serde_json::from_str(json).unwrap()
//! }
//! ```
//!
//! A namespace token is not a handle, and the ingest takes nothing else:
//!
//! ```compile_fail
//! use khive_runtime::comm_recipient::RecipientIngress;
//! fn convert(token: khive_runtime::NamespaceToken) -> RecipientIngress {
//!     token.into()
//! }
//! ```
//!
//! ```compile_fail
//! use khive_channel::InboundReceiptTicket;
//! use khive_runtime::comm_recipient::VerifiedInboundContent;
//! use khive_runtime::{KhiveRuntime, NamespaceToken};
//! async fn ingest(
//!     runtime: &KhiveRuntime,
//!     token: &NamespaceToken,
//!     ticket: InboundReceiptTicket,
//!     content: VerifiedInboundContent,
//! ) {
//!     let _ = runtime
//!         .ingest_verified_recipient(token, ticket, content, Vec::new())
//!         .await;
//! }
//! ```
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::{KhiveRuntime, NamespaceToken, RuntimeError, RuntimeResult};
use khive_channel::InboundReceiptTicket;
use khive_db::stores::note::recipient::{
    AckJournalEntry, QuarantineRecord, RecipientCommit, RecipientTransportStore,
};
pub use khive_db::stores::note::recipient::{
    AcknowledgementRetirementReason, QuarantineReason, RecipientCommitResult, RecipientDisposition,
};
use khive_storage::Note;
use khive_types::Namespace;
use serde_json::json;
use uuid::Uuid;

/// An acknowledgement returned by the runtime's durable journal read.
///
/// Callers can inspect the binding and retry bookkeeping, but cannot manufacture
/// an entry from uncommitted delivery data. This type stores no signed bytes.
///
/// ```compile_fail
/// use khive_db::stores::note::recipient::AckJournalEntry;
/// use khive_runtime::comm_recipient::DueAcknowledgementEntry;
/// fn forge(journal: AckJournalEntry) {
///     let _ = DueAcknowledgementEntry { journal };
/// }
/// ```
#[derive(Debug)]
pub struct DueAcknowledgementEntry {
    journal: AckJournalEntry,
}

impl DueAcknowledgementEntry {
    /// The binding recorded when the delivery was committed or replayed.
    pub fn binding(&self) -> &serde_json::Value {
        &self.journal.binding
    }

    /// The disposition first committed for this logical message.
    pub fn disposition(&self) -> RecipientDisposition {
        self.journal.disposition
    }

    /// The exact delivery attempt this acknowledgement finishes.
    pub fn delivery_attempt_id(&self) -> Uuid {
        self.journal.delivery_attempt_id
    }

    /// The number of failed acknowledgement tries recorded durably.
    pub fn attempt_count(&self) -> u64 {
        self.journal.attempt_count
    }

    /// The earliest retry time, in microseconds since the Unix epoch.
    pub fn not_before(&self) -> Option<i64> {
        self.journal.not_before
    }
}

impl KhiveRuntime {
    /// Read due acknowledgements from comm's assigned runtime, oldest first.
    /// This is the only construction path for [`DueAcknowledgementEntry`].
    pub async fn due_acknowledgements(
        &self,
        now: i64,
        limit: usize,
    ) -> RuntimeResult<Vec<DueAcknowledgementEntry>> {
        let store = RecipientTransportStore::new(self.backend().pool_arc());
        Ok(store
            .list_due_acknowledgements(now, limit)
            .await?
            .into_iter()
            .map(|journal| DueAcknowledgementEntry { journal })
            .collect())
    }

    /// Read the due acknowledgements of one recipient agent, oldest first.
    /// Entries whose binding names another `recipient_agent_id` are not read,
    /// so they cannot fill the page ahead of this recipient's entries.
    pub async fn due_acknowledgements_for_recipient(
        &self,
        recipient_agent_id: &str,
        now: i64,
        limit: usize,
    ) -> RuntimeResult<Vec<DueAcknowledgementEntry>> {
        let store = RecipientTransportStore::new(self.backend().pool_arc());
        Ok(store
            .list_due_acknowledgements_for_recipient(recipient_agent_id, now, limit)
            .await?
            .into_iter()
            .map(|journal| DueAcknowledgementEntry { journal })
            .collect())
    }

    /// Finish a pending journal entry. Returns false for an absent or terminal
    /// attempt, including an entry already finished by an earlier call.
    pub async fn finish_acknowledgement(&self, delivery_attempt_id: Uuid) -> RuntimeResult<bool> {
        let store = RecipientTransportStore::new(self.backend().pool_arc());
        Ok(store.finish_acknowledgement(delivery_attempt_id).await?)
    }

    /// Record one failed try and its earliest retry time durably. An absent or
    /// terminal attempt is unchanged and returns false.
    pub async fn record_acknowledgement_failed_try(
        &self,
        delivery_attempt_id: Uuid,
        not_before: i64,
    ) -> RuntimeResult<bool> {
        let store = RecipientTransportStore::new(self.backend().pool_arc());
        Ok(store
            .record_acknowledgement_failed_try(delivery_attempt_id, not_before)
            .await?)
    }

    /// Retire a pending entry after a permanent transport refusal. The message
    /// and its committed receipt remain intact. An absent or terminal attempt
    /// is unchanged and returns false.
    pub async fn retire_acknowledgement(
        &self,
        delivery_attempt_id: Uuid,
        reason: AcknowledgementRetirementReason,
    ) -> RuntimeResult<bool> {
        let store = RecipientTransportStore::new(self.backend().pool_arc());
        Ok(store
            .retire_acknowledgement(delivery_attempt_id, reason)
            .await?)
    }
}

/// Process-wide source of runtime instance identities. One value is drawn per
/// runtime construction and never repeats within the process, so a handle
/// minted on one instance refuses on every other, including a second instance
/// over the same store.
static NEXT_RUNTIME_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Ingress bookkeeping shared by one runtime instance and its clones.
pub(crate) struct IngressState {
    instance: u64,
    claimed: AtomicBool,
    next_generation: AtomicU64,
    /// The live registration generation of each exact `(kind, slug)`. The
    /// ingest holds a read guard across its commit, so a registration change
    /// waits for an open commit and takes effect from the next one.
    registrations: tokio::sync::RwLock<HashMap<(String, String), u64>>,
}

impl IngressState {
    /// The state of a newly constructed runtime instance.
    pub(crate) fn new() -> Arc<Self> {
        Self::with_claimed(false)
    }

    /// A state whose authority can never be claimed, for a runtime view bound
    /// to another backend than the instance it came from.
    pub(crate) fn sealed() -> Arc<Self> {
        Self::with_claimed(true)
    }

    fn with_claimed(claimed: bool) -> Arc<Self> {
        Arc::new(Self {
            instance: NEXT_RUNTIME_INSTANCE.fetch_add(1, Ordering::Relaxed),
            claimed: AtomicBool::new(claimed),
            next_generation: AtomicU64::new(1),
            registrations: tokio::sync::RwLock::new(HashMap::new()),
        })
    }
}

/// The authority to register recipient ingress on one runtime instance.
///
/// [`KhiveRuntime::claim_ingress_authority`] returns it once per instance and
/// refuses afterwards. It has no public constructor and is neither `Clone` nor
/// serializable; no pack receives it.
pub struct IngressAuthority {
    instance: u64,
}

impl std::fmt::Debug for IngressAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IngressAuthority").finish_non_exhaustive()
    }
}

/// The enrolled recipient of one transport channel: the identity a delivery's
/// ticket must name. It carries no actor and no namespace; the host supplies
/// both when it registers the channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipientEnrollment {
    pub realm: String,
    /// The recipient agent identifier, a canonical UUID.
    pub agent_id: String,
    pub device_id: Uuid,
    pub key_epoch: u64,
}

/// The authority to commit inbound deliveries for one registered channel.
///
/// Bound to the runtime instance, the exact `(kind, slug)`, the enrolled
/// recipient, the bound actor, the write namespace and a registration
/// generation. Any later registration of the same `(kind, slug)`, its
/// unregistration, or a runtime other than the one that minted it, ends it.
/// It has no public constructor and is neither `Clone` nor serializable.
pub struct RecipientIngress {
    instance: u64,
    generation: u64,
    kind: String,
    slug: String,
    enrollment: RecipientEnrollment,
    actor: String,
    token: NamespaceToken,
}

impl RecipientIngress {
    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn slug(&self) -> &str {
        &self.slug
    }

    pub fn enrollment(&self) -> &RecipientEnrollment {
        &self.enrollment
    }

    /// The actor inbound messages are addressed to.
    pub fn actor(&self) -> &str {
        &self.actor
    }

    /// The namespace inbound messages are written to.
    pub fn namespace(&self) -> &str {
        self.token.namespace().as_str()
    }
}

impl std::fmt::Debug for RecipientIngress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecipientIngress")
            .field("kind", &self.kind)
            .field("slug", &self.slug)
            .field("actor", &self.actor)
            .field("namespace", &self.namespace())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// The only purpose values a protocol-v1 sender may declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredMessageKind {
    Announce,
    Report,
    Ask,
}

impl DeclaredMessageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Announce => "announce",
            Self::Report => "report",
            Self::Ask => "ask",
        }
    }
}

/// The opened content of one delivery.
///
/// It has deliberately no sender, recipient, namespace or actor field: the
/// identity of a delivery comes from the handle and the ticket, so a value
/// built anywhere commits nothing without a handle.
#[derive(Clone, Debug, PartialEq)]
pub enum VerifiedInboundContent {
    Message {
        content: String,
        subject: Option<String>,
        kind: Option<DeclaredMessageKind>,
        in_reply_to: Option<Uuid>,
        correlation: Option<String>,
        sent_at: String,
    },
    Quarantine {
        reason: QuarantineReason,
        /// The parsed plaintext object, present exactly when the pair policy
        /// refused a valid message (ADR-105 A.8 Receiving, step 4).
        parsed_plaintext: Option<serde_json::Value>,
    },
}

impl VerifiedInboundContent {
    /// A message: its body, optional subject, optional declared kind, optional
    /// parent message, optional correlation and the sender's sent time.
    pub fn message(
        body: impl Into<String>,
        subject: Option<String>,
        kind: Option<DeclaredMessageKind>,
        in_reply_to: Option<Uuid>,
        correlation: Option<String>,
        sent_at: impl Into<String>,
    ) -> Self {
        Self::Message {
            content: body.into(),
            subject,
            kind,
            in_reply_to,
            correlation,
            sent_at: sent_at.into(),
        }
    }

    /// A delivery the adapter quarantines, with its reason and, for a pair
    /// policy refusal, the parsed plaintext.
    pub fn quarantine(
        reason: QuarantineReason,
        parsed_plaintext: Option<serde_json::Value>,
    ) -> Self {
        Self::Quarantine {
            reason,
            parsed_plaintext,
        }
    }
}

/// Why [`KhiveRuntime::ingest_verified_recipient`] refused a handle that can
/// never commit again ([`RuntimeError::StaleRecipientIngress`]).
///
/// A refusal of the delivery itself, such as a ticket naming another
/// recipient, is [`RuntimeError::InvalidInput`] and leaves the handle usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleIngressHandle {
    /// The handle was minted by another runtime instance.
    AnotherInstance,
    /// The channel was registered again or unregistered after the handle was minted.
    NoLongerRegistered,
}

impl std::fmt::Display for StaleIngressHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::AnotherInstance => "recipient ingress handle belongs to another runtime instance",
            Self::NoLongerRegistered => "recipient ingress handle is no longer registered",
        })
    }
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::InvalidInput(message.into())
}

fn canonical_id(id: &str) -> bool {
    Uuid::parse_str(id)
        .ok()
        .is_some_and(|u| u.to_string() == id)
}

fn valid_epoch(value: u64) -> bool {
    value != 0 && value <= u64::from(u32::MAX)
}

fn valid_channel_name(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn valid_realm(realm: &str) -> bool {
    !realm.is_empty()
        && realm.len() <= 64
        && realm
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

impl KhiveRuntime {
    /// Claim this runtime instance's ingress authority. It succeeds once per
    /// instance, its clones included, and is refused afterwards. Pack loading
    /// claims and drops it for every runtime it hands to a pack, so only a
    /// host that claims before loading packs holds it.
    pub fn claim_ingress_authority(&self) -> RuntimeResult<IngressAuthority> {
        if self.recipient_ingress.claimed.swap(true, Ordering::SeqCst) {
            return Err(invalid(
                "the ingress authority of this runtime instance was already claimed",
            ));
        }
        Ok(IngressAuthority {
            instance: self.recipient_ingress.instance,
        })
    }

    /// Claim and drop the ingress authority; an instance already claimed is
    /// left as it is.
    pub(crate) fn seal_ingress_authority(&self) {
        self.recipient_ingress.claimed.store(true, Ordering::SeqCst);
    }

    fn check_ingress_authority(&self, authority: &IngressAuthority) -> RuntimeResult<()> {
        if authority.instance != self.recipient_ingress.instance {
            return Err(invalid(
                "the ingress authority belongs to another runtime instance",
            ));
        }
        Ok(())
    }

    /// Register one transport channel for verified-recipient ingest and return
    /// its handle. A registration of the same `(kind, slug)` replaces the
    /// previous one, whose handle then refuses.
    ///
    /// The enrollment, the actor and the namespace come from the host's own
    /// configuration. The authority to write the namespace is that
    /// registration, never the actor's grants: the delivery is the transport's
    /// act for its recipient.
    pub async fn register_recipient_ingress(
        &self,
        authority: &IngressAuthority,
        kind: &str,
        slug: &str,
        enrollment: RecipientEnrollment,
        actor: &str,
        namespace: &str,
    ) -> RuntimeResult<RecipientIngress> {
        self.check_ingress_authority(authority)?;
        if !valid_channel_name(kind) || !valid_channel_name(slug) {
            return Err(invalid(
                "recipient ingress needs a channel kind and slug without whitespace",
            ));
        }
        if actor.trim().is_empty() {
            return Err(invalid("recipient ingress needs a bound actor"));
        }
        if !valid_realm(&enrollment.realm) {
            return Err(invalid("invalid enrolled recipient realm"));
        }
        if !canonical_id(&enrollment.agent_id) {
            return Err(invalid("enrolled recipient agent must be a canonical UUID"));
        }
        if !valid_epoch(enrollment.key_epoch) {
            return Err(invalid("invalid enrolled recipient key epoch"));
        }
        let namespace = Namespace::parse(namespace)
            .map_err(|error| invalid(&format!("invalid recipient write namespace: {error}")))?;
        let token = NamespaceToken::mint_authorized(
            namespace,
            crate::actor_identity::resolve_actor(Some(actor)),
        );
        let mut registrations = self.recipient_ingress.registrations.write().await;
        let generation = self
            .recipient_ingress
            .next_generation
            .fetch_add(1, Ordering::SeqCst);
        registrations.insert((kind.to_owned(), slug.to_owned()), generation);
        Ok(RecipientIngress {
            instance: self.recipient_ingress.instance,
            generation,
            kind: kind.to_owned(),
            slug: slug.to_owned(),
            enrollment,
            actor: actor.to_owned(),
            token,
        })
    }

    /// End the registration of one `(kind, slug)`. Its handle refuses at its
    /// next ingest; the host never needs the handle back. Returns whether a
    /// registration was live.
    pub async fn unregister_recipient_ingress(
        &self,
        authority: &IngressAuthority,
        kind: &str,
        slug: &str,
    ) -> RuntimeResult<bool> {
        self.check_ingress_authority(authority)?;
        let mut registrations = self.recipient_ingress.registrations.write().await;
        self.recipient_ingress
            .next_generation
            .fetch_add(1, Ordering::SeqCst);
        Ok(registrations
            .remove(&(kind.to_owned(), slug.to_owned()))
            .is_some())
    }

    /// Commit an authenticated delivery under the channel's handle. The caller
    /// MUST open the envelope and verify its sender before creating the ticket;
    /// this method performs no cryptography. The recipient, the actor and the
    /// namespace come from the handle, never from the ticket or the content.
    ///
    /// A stale handle, one minted on another runtime instance, or a ticket that
    /// names another recipient, device or key epoch commits nothing. The first
    /// two refuse as [`RuntimeError::StaleRecipientIngress`], which no later
    /// call with that handle can pass; the ticket checks refuse as
    /// [`RuntimeError::InvalidInput`].
    ///
    /// For quarantine, delivery_item is the exact original JSON object, bounded
    /// at 98,304 bytes by the protocol request limit. No blob store is involved.
    /// A failure commits nothing and returns no recipient disposition. Retryable
    /// storage errors must not be converted into quarantine by the caller.
    /// A message the secret gate refuses is committed once as quarantined with
    /// reason `invalid_message` and no parsed plaintext, so the delivery settles
    /// and its redelivery is answered from the durable claim.
    pub async fn ingest_verified_recipient(
        &self,
        ingress: &RecipientIngress,
        ticket: InboundReceiptTicket,
        payload: VerifiedInboundContent,
        delivery_item: Vec<u8>,
    ) -> RuntimeResult<RecipientCommitResult> {
        if ingress.instance != self.recipient_ingress.instance {
            return Err(RuntimeError::StaleRecipientIngress(
                StaleIngressHandle::AnotherInstance,
            ));
        }
        let registrations = self.recipient_ingress.registrations.read().await;
        if registrations.get(&(ingress.kind.clone(), ingress.slug.clone()))
            != Some(&ingress.generation)
        {
            return Err(RuntimeError::StaleRecipientIngress(
                StaleIngressHandle::NoLongerRegistered,
            ));
        }
        let enrollment = &ingress.enrollment;
        let binding = ticket.binding();
        if !canonical_id(&binding.sender_agent_id) || !canonical_id(&binding.recipient_agent_id) {
            return Err(invalid("verified receipt agents must be canonical UUIDs"));
        }
        if binding.protocol_version != 1
            || binding.recipient_agent_id != enrollment.agent_id
            || binding.recipient_device_id != enrollment.device_id
            || binding.recipient_key_epoch != enrollment.key_epoch
        {
            return Err(invalid(
                "verified delivery does not match the enrolled recipient",
            ));
        }
        if ![
            binding.recipient_key_epoch,
            binding.contact_generation,
            ticket.sender_key_epoch(),
        ]
        .into_iter()
        .all(valid_epoch)
        {
            return Err(invalid("invalid ticket epoch or generation"));
        }
        // ADR-105 A.8 step 4: a successfully opened replay is answered from
        // its durable claim before interpreting the new attempt's plaintext.
        let binding_value = serde_json::to_value(binding)
            .map_err(|error| invalid(&format!("invalid receipt binding: {error}")))?;
        let recipient_store = RecipientTransportStore::new(self.backend().pool_arc());
        if let Some(replay) = recipient_store
            .ack_if_replayed(binding_value.clone(), &ingress.actor)
            .await?
        {
            return Ok(replay);
        }
        self.validate_note_kind("message")?;
        let token = &ingress.token;
        let from = format!("khive1:{}/{}", enrollment.realm, binding.sender_agent_id);
        let received_at = chrono::Utc::now().to_rfc3339();
        let mut in_reply_to = None;
        let mut correlation = None;
        let (note, disposition, quarantine) = match payload {
            VerifiedInboundContent::Message {
                content,
                subject,
                kind,
                in_reply_to: parent,
                correlation: message_correlation,
                sent_at,
            } => {
                let parsed_sent_at = chrono::DateTime::parse_from_rfc3339(&sent_at)
                    .ok()
                    .filter(|stamp| stamp.offset().local_minus_utc() == 0);
                let built = parsed_sent_at.map(|stamp| -> RuntimeResult<Note> {
                    // An empty body is a valid A.5 message and is stored like any other.
                    crate::secret_gate::check_at(&content, "note", "content")?;
                    if let Some(subject) = &subject {
                        crate::secret_gate::check_at(subject, "note", "name")?;
                    }
                    let mut note = Note::new(token.namespace().as_str(), "message", content);
                    note.name = subject.clone();
                    let mut props = json!({
                        "comm_schema_version": 1,
                        "from": from,
                        "from_actor": from,
                        "to": ingress.actor,
                        "to_actor": ingress.actor,
                        "direction": "inbound",
                        "read": false,
                        "received_at": received_at,
                        "channel_kind": ingress.kind,
                        "channel_slug": ingress.slug,
                        "logical_message_id": binding.logical_message_id,
                        "sent_at": stamp
                            .with_timezone(&chrono::Utc)
                            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
                        "message_kind": kind.map_or("unspecified", DeclaredMessageKind::as_str),
                    });
                    if let Some(subject) = subject {
                        props["subject"] = json!(subject);
                    }
                    if let Some(parent) = parent {
                        props["in_reply_to"] = json!(parent);
                    }
                    crate::secret_gate::check_json_at(&props, "note", "properties")?;
                    note.properties = Some(props);
                    Ok(note)
                });
                match built {
                    Some(Ok(note)) => {
                        in_reply_to = parent;
                        correlation = message_correlation;
                        (Some(note), RecipientDisposition::Stored, None)
                    }
                    // The gate's refusal is deterministic: redelivering the same
                    // message is refused again. Settle it once as quarantined,
                    // keeping the sealed item and no plaintext.
                    Some(Err(RuntimeError::SecretDetected(_))) => (
                        None,
                        RecipientDisposition::Quarantined,
                        Some(QuarantineRecord {
                            reason: QuarantineReason::InvalidMessage,
                            delivery_item,
                            parsed_plaintext: None,
                        }),
                    ),
                    Some(Err(error)) => return Err(error),
                    None => (
                        None,
                        RecipientDisposition::Quarantined,
                        Some(QuarantineRecord {
                            reason: QuarantineReason::InvalidPlaintext,
                            delivery_item,
                            parsed_plaintext: None,
                        }),
                    ),
                }
            }
            VerifiedInboundContent::Quarantine {
                reason,
                parsed_plaintext,
            } => {
                // Retained plaintext passes the same write-time secret gate as a stored message.
                // Refuse before the quarantine/replay/ack transaction can write.
                if let Some(plaintext) = &parsed_plaintext {
                    crate::secret_gate::check_json_at(plaintext, "quarantine", "parsed_plaintext")?;
                }
                (
                    None,
                    RecipientDisposition::Quarantined,
                    Some(QuarantineRecord {
                        reason,
                        delivery_item,
                        parsed_plaintext,
                    }),
                )
            }
        };
        let result = recipient_store
            .commit(RecipientCommit {
                note,
                recipient_actor: ingress.actor.clone(),
                binding: binding_value,
                sender_agent_id: binding.sender_agent_id.clone(),
                logical_message_id: binding.logical_message_id,
                delivery_attempt_id: binding.delivery_attempt_id,
                disposition,
                quarantine,
                in_reply_to,
                correlation,
            })
            .await?;
        // The commit is durable; a registration change waiting on this guard
        // takes effect from the next ingest. Indexing does not hold it.
        drop(registrations);
        if let Some(note) = &result.note {
            // Like ordinary ingest, indexing is best-effort after the durable commit.
            if let Ok(fts) = self.text_for_notes(token) {
                if let Err(error) = fts
                    .upsert_document(crate::curation::note_fts_document(note))
                    .await
                {
                    tracing::warn!(note_id=%note.id,error=%error,"verified ingest FTS indexing failed");
                }
            }
            for model in self.registered_embedding_model_names() {
                match self
                    .embed_document_with_model_outcome_for_token(
                        token,
                        &model,
                        crate::curation::note_embedding_text_ref(note),
                    )
                    .await
                {
                    Ok(outcome) => {
                        if let Err(error) = self
                            .publish_note_vector_revision(token, note, &model, &outcome.vector)
                            .await
                        {
                            tracing::warn!(note_id=%note.id,error=%error,"verified ingest vector indexing failed");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(note_id=%note.id,error=%error,"verified ingest embedding failed")
                    }
                }
            }
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod acknowledgement_journal_tests;

#[cfg(test)]
mod ingress_tests;
