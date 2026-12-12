use super::*;
use khive_channel::{Channel, ChannelEnvelope, ChannelRegistry};
use khive_storage::note::Note;

pub(super) enum OutboxPolicy<'a> {
    #[cfg(feature = "channel-email")]
    Email {
        mailbox: &'a str,
        domains: &'a khive_runtime::EmailMessageIdDomains,
    },
    #[cfg(feature = "channel-telegram")]
    Telegram(std::marker::PhantomData<&'a ()>),
}

// The borrowed path preserves the existing single-adapter entry points.
// Production loops use Registered, including for the current single-adapter configuration.
pub(super) enum OutboxChannels<'a> {
    #[cfg(all(test, feature = "channel-email"))]
    Single(&'a dyn Channel),
    Registered {
        registry: &'a ChannelRegistry,
        slug: &'a str,
    },
}

/// What one delivery cycle has learned so far; built fresh by every [`outbox_once`] call.
#[derive(Default)]
struct CycleState {
    #[cfg(feature = "channel-email")]
    mirror: MirrorCycle,
}

/// The remote suppression mirror within one delivery cycle (ADR-200 §6): it is refreshed at most
/// once, and only a cycle whose refresh succeeded hands an external message to SMTP.
#[cfg(feature = "channel-email")]
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum MirrorCycle {
    #[default]
    NotRefreshed,
    Refreshed,
    Failed,
}

enum SelectedChannel<'a> {
    #[cfg(all(test, feature = "channel-email"))]
    Borrowed(&'a dyn Channel),
    Owned(Arc<dyn Channel>, std::marker::PhantomData<&'a ()>),
}
impl SelectedChannel<'_> {
    fn channel(&self) -> &dyn Channel {
        match self {
            #[cfg(all(test, feature = "channel-email"))]
            Self::Borrowed(c) => *c,
            Self::Owned(c, _) => c.as_ref(),
        }
    }
}

impl OutboxChannels<'_> {
    fn scan_scope(&self, kind: &str) -> (String, bool) {
        match self {
            #[cfg(all(test, feature = "channel-email"))]
            Self::Single(channel) => (channel.slug(), true),
            Self::Registered { registry, slug } => (
                (*slug).to_string(),
                registry
                    .iter()
                    .filter(|(registered, _, _)| *registered == kind)
                    .take(2)
                    .count()
                    == 1,
            ),
        }
    }

    fn select(
        &self,
        kind: &str,
        properties: &serde_json::Map<String, serde_json::Value>,
        warned: &mut std::collections::HashSet<String>,
    ) -> Option<SelectedChannel<'_>> {
        let requested = properties.get("channel_slug");
        let slug = match requested {
            Some(serde_json::Value::String(slug)) => Some(slug.as_str()),
            None => None,
            Some(_) => {
                if warned.insert("invalid-slug".into()) {
                    tracing::warn!(
                        channel = kind,
                        "outbox loop: invalid channel slug; holding pending rows"
                    );
                }
                return None;
            }
        };
        match self {
            #[cfg(all(test, feature = "channel-email"))]
            Self::Single(channel) => {
                if slug.is_none_or(|slug| slug == channel.slug()) {
                    Some(SelectedChannel::Borrowed(*channel))
                } else {
                    if warned.insert(format!("unknown:{slug:?}")) {
                        tracing::warn!(
                            channel = kind,
                            channel_slug = slug,
                            "outbox loop: unconfigured channel slug; holding pending rows"
                        );
                    }
                    None
                }
            }
            Self::Registered {
                registry,
                slug: pass_slug,
            } => {
                let resolved_slug = match slug {
                    Some(slug) => slug.to_string(),
                    None => {
                        let mut channels = registry.iter().filter(|(k, _, _)| *k == kind);
                        let first = channels.next();
                        if first.is_none() || channels.next().is_some() {
                            if warned.insert("ambiguous-legacy".into()) {
                                tracing::warn!(channel = kind, "outbox loop: legacy row requires exactly one channel; holding pending rows");
                            }
                            return None;
                        }
                        first.unwrap().1.to_string()
                    }
                };
                let channel = registry.get_by_slug(kind, &resolved_slug);
                let Some(channel) = channel else {
                    if warned.insert(format!("unknown:{resolved_slug}")) {
                        tracing::warn!(channel = kind, channel_slug = %resolved_slug, "outbox loop: unconfigured channel slug; holding pending rows");
                    }
                    return None;
                };
                if resolved_slug != *pass_slug {
                    return None;
                }
                Some(SelectedChannel::Owned(channel, std::marker::PhantomData))
            }
        }
    }
}

struct Prepared {
    envelope: ChannelEnvelope,
    external_id: Option<String>,
}

impl OutboxPolicy<'_> {
    fn kind_and_prefix(&self) -> (&'static str, &'static str) {
        match self {
            #[cfg(feature = "channel-email")]
            Self::Email { .. } => ("email", "email:"),
            #[cfg(feature = "channel-telegram")]
            Self::Telegram(_) => ("telegram", "telegram:"),
        }
    }
    fn kind(&self) -> &'static str {
        self.kind_and_prefix().0
    }
    fn prefix(&self) -> &'static str {
        self.kind_and_prefix().1
    }
    async fn prepare(
        &self,
        runtime: &KhiveRuntime,
        token: &khive_runtime::NamespaceToken,
        note: &Note,
        cycle: &mut CycleState,
    ) -> Result<Option<Prepared>, crate::components::ComponentError> {
        match self {
            #[cfg(feature = "channel-email")]
            Self::Email { mailbox, domains } => {
                prepare_email(runtime, token, note, mailbox, domains, &mut cycle.mirror).await
            }
            #[cfg(feature = "channel-telegram")]
            Self::Telegram(_) => {
                let _ = (runtime, token, cycle);
                let Some(to) = note
                    .properties
                    .as_ref()
                    .and_then(|p| p.get("to_actor"))
                    .and_then(|v| v.as_str())
                else {
                    return Ok(None);
                };
                let mut envelope = ChannelEnvelope::new("telegram:bot", to, note.content.clone());
                // The sender actor binds a forum topic the send creates.
                if let Some(sender) = note
                    .properties
                    .as_ref()
                    .and_then(|p| p.get("from_actor"))
                    .and_then(|v| v.as_str())
                {
                    envelope.metadata.insert(
                        khive_channel_telegram::SENDER_ACTOR_METADATA.to_string(),
                        sender.to_string(),
                    );
                }
                Ok(Some(Prepared {
                    envelope,
                    external_id: None,
                }))
            }
        }
    }
    async fn retry_held_diagnostics(
        &self,
        runtime: &KhiveRuntime,
        token: &khive_runtime::NamespaceToken,
    ) -> Result<(), crate::components::ComponentError> {
        #[cfg(feature = "channel-email")]
        if matches!(self, Self::Email { .. }) {
            match runtime
                .list_outbound_external_id_holds_missing_diagnostic(token, 200)
                .await
            {
                Ok(held) => {
                    for note in held {
                        let reason = note
                            .properties
                            .as_ref()
                            .and_then(|p| p.get("delivery_hold_reason"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("stored Message-ID failed ownership validation");
                        persist_email_diagnostic(runtime, token, note.id, reason)
                            .await
                            .map_err(|error| crate::components::ComponentError::Retryable(
                                format!("external_id_unverifiable: held diagnostic write failed for {}: {error}", note.id)
                            ))?;
                    }
                }
                Err(error) => {
                    tracing::error!(target: "khive_mcp::serve", error = %error,
                        "external_id_unverifiable: failed to scan held diagnostic retries");
                    return Err(crate::components::ComponentError::Retryable(format!(
                        "external_id_unverifiable: held diagnostic scan failed: {error}"
                    )));
                }
            }
        }
        #[cfg(not(feature = "channel-email"))]
        let _ = (runtime, token);
        Ok(())
    }
    fn scan_error(&self, error: &khive_runtime::RuntimeError, authorization: bool) {
        match (self.kind(), authorization) {
            ("email", true) => {
                tracing::warn!(target: "khive_mcp::serve", error = %error, "outbox loop: namespace authorization failed")
            }
            ("email", false) => {
                tracing::warn!(target: "khive_mcp::serve", error = %error, "outbox loop: outbox scan failed")
            }
            (_, true) => {
                tracing::warn!(target: "khive_mcp::serve", error = %error, "telegram outbox loop: namespace authorization failed")
            }
            (_, false) => {
                tracing::warn!(target: "khive_mcp::serve", error = %error, "telegram outbox loop: outbox scan failed")
            }
        }
    }
    fn delivered(
        &self,
        id: uuid::Uuid,
        attempt_count: u64,
        message_id: Option<&str>,
        result: khive_runtime::RuntimeResult<Note>,
    ) {
        match result {
            Ok(_) => {
                // Delivery must remain visible under the daemon's default warn filter.
                tracing::warn!(target: "khive_mcp::serve", note_id = %id, channel = self.kind(), attempt_count, message_id = ?message_id, "outbox loop: delivered")
            }
            Err(error) => {
                tracing::warn!(target: "khive_mcp::serve", note_id = %id, channel = self.kind(), attempt_count, error = %error, "outbox loop: failed to set delivered_at (AT-LEAST-ONCE: will retry)")
            }
        }
    }
    fn failed(
        &self,
        id: uuid::Uuid,
        attempt_count: u64,
        error: &khive_channel::ChannelError,
        result: khive_runtime::RuntimeResult<Note>,
    ) {
        // Transport errors can echo recipient addresses. Keep their detail in the
        // persisted retry state and log only the classification here.
        match result {
            Ok(_) => {
                tracing::warn!(target: "khive_mcp::serve", note_id = %id, channel = self.kind(), attempt_count, classification = ?error.delivery_failure_class(), "outbox loop: send failure recorded")
            }
            Err(mark_error) => {
                tracing::warn!(target: "khive_mcp::serve", note_id = %id, channel = self.kind(), attempt_count, classification = ?error.delivery_failure_class(), mark_error = %mark_error, "outbox loop: send failed and retry state could not be recorded")
            }
        }
    }
}

#[cfg(feature = "channel-email")]
pub(super) fn require_email_delivery_policy(
    runtime: &KhiveRuntime,
) -> Result<(), crate::components::ComponentError> {
    if runtime.outbound_email_policy().is_configured() {
        Ok(())
    } else {
        Err(crate::components::ComponentError::Permanent(
            "outbound email delivery requires a configured recipient policy".into(),
        ))
    }
}

/// Row carries `channel_slug`: only the channel registered as exactly `(kind, slug)` may take it.
/// If no configured channel has that slug, the row stays pending (delivery state untouched,
/// never failed). No credential is touched.
/// Row carries no `channel_slug`: it is taken only when EXACTLY ONE channel of that kind is
/// configured. With two or more same-kind channels configured, the row stays pending.
/// It is never routed by guess, order, default or first match.
/// The SQL scan applies these constraints before its page bound; an ineligible
/// row cannot keep a later eligible row out of a finite delivery pass.
/// No producer changes are required; selection precedes any external-id claim or send.
///
/// A test's single pass, with an empty set of unrecorded unknown results; the loops call
/// [`outbox_pass`] with the set they keep.
#[cfg(test)]
pub(super) async fn outbox_once(
    channels: OutboxChannels<'_>,
    policy: OutboxPolicy<'_>,
    runtime: &KhiveRuntime,
    namespace: &khive_runtime::Namespace,
    cancellation: &tokio_util::sync::CancellationToken,
    pause_until: &mut Option<tokio::time::Instant>,
) -> Result<(), crate::components::ComponentError> {
    outbox_pass(
        channels,
        policy,
        runtime,
        namespace,
        cancellation,
        pause_until,
        &mut UnrecordedUnknownHolds::default(),
    )
    .await
}

/// Ids of messages whose send ended in an unknown result and whose delivery-unknown hold could
/// not be written. The loop skips delivery until the hold is durable. A restart loses any
/// remaining ids, so messages still pending in the store can then be sent again.
pub(super) type UnrecordedUnknownHolds = std::collections::HashSet<uuid::Uuid>;

/// One delivery pass under the routing rules above, retrying outstanding holds before paging.
pub(super) async fn outbox_pass(
    channels: OutboxChannels<'_>,
    policy: OutboxPolicy<'_>,
    runtime: &KhiveRuntime,
    namespace: &khive_runtime::Namespace,
    cancellation: &tokio_util::sync::CancellationToken,
    pause_until: &mut Option<tokio::time::Instant>,
    unrecorded: &mut UnrecordedUnknownHolds,
) -> Result<(), crate::components::ComponentError> {
    use crate::components::ComponentError;
    #[cfg(feature = "channel-email")]
    if matches!(&policy, OutboxPolicy::Email { .. }) {
        require_email_delivery_policy(runtime)?;
    }
    if pause_until
        .as_ref()
        .is_some_and(|deadline| tokio::time::Instant::now() < *deadline)
    {
        return Ok(());
    }
    *pause_until = None;
    let token = runtime.authorize(namespace.clone()).map_err(|error| {
        policy.scan_error(&error, true);
        ComponentError::Permanent(error.to_string())
    })?;
    policy.retry_held_diagnostics(runtime, &token).await?;
    // Snapshot the ids so cancellation mid-write cannot lose a skip. A durable hold
    // excludes the row in SQL before it can take a place on the page.
    for id in unrecorded.iter().copied().collect::<Vec<_>>() {
        if cancellation.is_cancelled() {
            return Ok(());
        }
        if runtime
            .hold_outbound_message_delivery_unknown(&token, id)
            .await
            .is_ok()
        {
            unrecorded.remove(&id);
        }
    }
    let mut cycle = CycleState::default();
    #[cfg(feature = "channel-email")]
    if matches!(&policy, OutboxPolicy::Email { .. }) {
        keep_suppression_mirror_fresh(runtime, &mut cycle.mirror).await;
    }
    let (channel_slug, include_legacy) = channels.scan_scope(policy.kind());
    const SCAN_PAGE_LIMIT: u32 = 200;
    let scan_result = runtime
        .list_undelivered_outbound_messages_for_channel(
            &token,
            policy.prefix(),
            &channel_slug,
            include_legacy,
            SCAN_PAGE_LIMIT,
        )
        .await;
    let (outcome, holds) = match &scan_result {
        Ok(notes) => match runtime
            .outbound_channel_health(&token, policy.prefix(), &channel_slug, include_legacy)
            .await
        {
            Ok(health) => (
                khive_pack_comm::OutboxScanOutcome::Success {
                    pending_rows_seen: notes.len() as u64,
                    pending_rows_limit: SCAN_PAGE_LIMIT,
                    oldest_pending_created_at: notes
                        .iter()
                        .map(|note| note.created_at)
                        .min()
                        .and_then(chrono::DateTime::from_timestamp_micros),
                    backlog: health.backlog,
                },
                Some({
                    let mut holds = health.holds;
                    holds.unrecorded_delivery_unknown = unrecorded.len() as u64;
                    holds
                }),
            ),
            Err(error) => (
                khive_pack_comm::OutboxScanOutcome::Failure {
                    error_message: error.to_string(),
                },
                None,
            ),
        },
        Err(error) => (
            khive_pack_comm::OutboxScanOutcome::Failure {
                error_message: error.to_string(),
            },
            None,
        ),
    };
    if let Err(error) = khive_pack_comm::record_outbox_scan_with_holds(
        runtime,
        &token,
        policy.kind(),
        &channel_slug,
        khive_pack_comm::OutboxScan {
            completed_at: chrono::Utc::now(),
            interval_secs: OUTBOUND_RETRY_BASE.as_secs(),
            outcome,
        },
        holds,
    )
    .await
    {
        tracing::warn!(target: "khive_mcp::serve", channel = policy.kind(),
            channel_slug = %channel_slug, "failed to persist outbox scan outcome: {error}");
    }
    let notes = scan_result.map_err(|error| {
        policy.scan_error(&error, false);
        ComponentError::Retryable(error.to_string())
    })?;
    let mut warned = std::collections::HashSet::new();
    for note in notes {
        if cancellation.is_cancelled() {
            return Ok(());
        }
        let Some(props) = note
            .properties
            .as_ref()
            .and_then(serde_json::Value::as_object)
        else {
            continue;
        };
        if props.get("direction").and_then(serde_json::Value::as_str) != Some("outbound")
            || note_already_delivered(props)
            || props
                .get("delivery_hold")
                .is_some_and(|value| !value.is_null())
            || unrecorded.contains(&note.id)
        {
            continue;
        }
        if !props
            .get("to_actor")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|actor| actor.starts_with(policy.prefix()))
        {
            continue;
        }
        let Some(channel) = channels.select(policy.kind(), props, &mut warned) else {
            continue;
        };
        let Some(prepared) = policy.prepare(runtime, &token, &note, &mut cycle).await? else {
            continue;
        };
        // A successful mark clears delivery_attempts, which counts prior failures.
        let attempt_count = props
            .get("delivery_attempts")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
            .saturating_add(1);
        match channel.channel().send(prepared.envelope).await {
            Ok(()) => {
                let result = runtime
                    .mark_outbound_message_delivered(
                        &token,
                        note.id,
                        chrono::Utc::now().to_rfc3339(),
                        prepared.external_id.clone(),
                    )
                    .await;
                policy.delivered(
                    note.id,
                    attempt_count,
                    prepared.external_id.as_deref(),
                    result,
                );
            }
            Err(
                khive_channel::ChannelError::Auth(error)
                | khive_channel::ChannelError::Config(error),
            ) => return Err(ComponentError::Permanent(error)),
            Err(khive_channel::ChannelError::RetryableAuth(error)) => {
                return Err(ComponentError::Retryable(error))
            }
            Err(error) => {
                let rate_limit = match &error {
                    khive_channel::ChannelError::RateLimited { retry_after, .. } => {
                        *pause_until = Some(tokio::time::Instant::now() + *retry_after);
                        true
                    }
                    _ => false,
                };
                let result = record_outbound_send_failure(runtime, &token, note.id, &error).await;
                if result.is_err()
                    && matches!(
                        error.delivery_failure_class(),
                        khive_channel::DeliveryFailureClass::Unknown
                    )
                {
                    unrecorded.insert(note.id);
                }
                policy.failed(note.id, attempt_count, &error, result);
                if rate_limit {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// Refresh an idle mirror before external admission would read it as stale (ADR-200 §6).
///
/// Admission refuses external messages once the last successful refresh is older than the
/// maximum age, and a cycle with no external message pending has no other reason to refresh, so
/// an idle daemon would otherwise close external admission and never reopen it. A cycle whose
/// recorded refresh is missing, unreadable or at least half the maximum age old refreshes here,
/// and that is its one refresh.
#[cfg(feature = "channel-email")]
async fn keep_suppression_mirror_fresh(runtime: &KhiveRuntime, mirror_cycle: &mut MirrorCycle) {
    let Some(mirror) = runtime.outbound_email_policy().suppression_mirror() else {
        return;
    };
    let due = match khive_pack_comm::handlers::suppression_mirror_last_refresh(runtime).await {
        Ok(Some(at)) => (chrono::Utc::now() - at)
            .to_std()
            .is_ok_and(|age| age >= mirror.max_age() / 2),
        Ok(None) => true,
        Err(error) => {
            tracing::warn!(target: "khive_mcp::serve", error = %error,
                "outbox loop: suppression mirror refresh time is unreadable; refreshing"
            );
            true
        }
    };
    if due {
        refresh_suppression_mirror(runtime, mirror_cycle).await;
    }
}

/// The cycle's one mirror refresh: read the complete remote set and add any missing key to the
/// local list. The outcome is kept in `mirror_cycle`, so a failure is not retried until the next
/// cycle and every external message in this one stays pending.
#[cfg(feature = "channel-email")]
async fn refresh_suppression_mirror(runtime: &KhiveRuntime, mirror_cycle: &mut MirrorCycle) {
    let Some(mirror) = runtime.outbound_email_policy().suppression_mirror() else {
        return;
    };
    // Attribute added entries as the mailto entry point does: the serving actor, or the
    // channel's own identity when the process has none configured.
    let actor = runtime
        .config()
        .actor_id
        .clone()
        .unwrap_or_else(|| "channel:email".to_string());
    let outcome = async {
        let set = khive_channel_email::suppression_mirror::fetch_remote_suppression_set(
            mirror.url(),
            mirror.credential(),
        )
        .await?;
        let added = khive_pack_comm::handlers::apply_suppression_mirror_refresh(
            runtime,
            &set.as_of,
            &set.recipient_keys,
            &actor,
        )
        .await
        .map_err(|error| format!("suppression mirror refresh could not be recorded: {error}"))?;
        Ok::<_, String>((added, set.recipient_keys.len()))
    }
    .await;
    match outcome {
        Ok((added, remote)) => {
            *mirror_cycle = MirrorCycle::Refreshed;
            if added > 0 {
                tracing::info!(target: "khive_mcp::serve", added, remote,
                    "outbox loop: suppression mirror refreshed; one-click entries added"
                );
            } else {
                tracing::debug!(target: "khive_mcp::serve", remote,
                    "outbox loop: suppression mirror refreshed"
                );
            }
        }
        Err(reason) => {
            *mirror_cycle = MirrorCycle::Failed;
            tracing::warn!(target: "khive_mcp::serve", reason = %reason,
                "outbox loop: suppression mirror refresh failed; external messages in this cycle stay pending"
            );
        }
    }
}

#[cfg(feature = "channel-email")]
async fn prepare_email(
    runtime: &KhiveRuntime,
    token: &khive_runtime::NamespaceToken,
    note: &Note,
    mailbox: &str,
    domains: &khive_runtime::EmailMessageIdDomains,
    mirror_cycle: &mut MirrorCycle,
) -> Result<Option<Prepared>, crate::components::ComponentError> {
    use chrono::Utc;
    let Some(props) = note
        .properties
        .as_ref()
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(None);
    };
    let note_id = note.id.to_string();
    let Some(recipient) = props
        .get("to_actor")
        .and_then(serde_json::Value::as_str)
        .and_then(|to| to.strip_prefix("email:"))
    else {
        return Ok(None);
    };
    let recipient = recipient.to_string();
    // Verify a pre-existing claim before any other per-row disposition. Even
    // an allowlist-denied recipient must not turn an unverifiable Message-ID
    // into a terminal failure that hides the operator-visible hold.
    let stored_external_id = props
        .get("external_id")
        .and_then(serde_json::Value::as_str)
        .filter(|external_id| !external_id.is_empty());
    if let Some(external_id) = stored_external_id {
        if !domains.verifies_channel_slug(props.get("channel_slug").and_then(|v| v.as_str()))
            || !domains.verify(note.id, external_id)
        {
            let reason = format!(
                "stored external_id is not the canonical Message-ID for outbound note {note_id} under its configured sending domains"
            );
            let hold = runtime
                .hold_outbound_message_external_id_unverifiable(token, note.id, reason.clone())
                .await;
            if let Err(error) = &hold {
                tracing::error!(target: "khive_mcp::serve", note_id = %note_id, error = %error,
                    "external_id_unverifiable: failed to record outbound hold");
            }
            let diagnostic = persist_email_diagnostic(runtime, token, note.id, &reason).await;
            tracing::error!(target: "khive_mcp::serve", note_id = %note_id, reason = %reason,
                "external_id_unverifiable: outbound email parked without SMTP");
            if let Some(error) = hold
                .err()
                .map(|error| error.to_string())
                .or_else(|| diagnostic.err().map(|error| error.to_string()))
            {
                return Err(crate::components::ComponentError::Retryable(format!(
                    "external_id_unverifiable: diagnostic write failed for {note_id}: {error}"
                )));
            }
            return Ok(None);
        }
    }
    let normalized_recipient = khive_types::email_address::normalize_email_recipient(&recipient);
    let email_policy = runtime.outbound_email_policy();
    let policy_recipient = email_policy.allows(&recipient);
    let external_sender = props
        .get("from_actor")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|actor| email_policy.allows_external_sender(actor));
    let external_recipient = !policy_recipient && external_sender && normalized_recipient.is_some();
    if !policy_recipient && !external_recipient {
        // ADR-122 §2: an allowlist rejection is a PERMANENT failure and
        // must be recorded — skipping with only a log line leaves the row
        // pending forever while the sender saw `ok: true`.
        let failed_at = Utc::now().to_rfc3339();
        // A recipient that does not parse has no normalized form; name it as requested.
        let log_recipient = normalized_recipient.as_deref().unwrap_or(&recipient);
        let last_error = format!("recipient {log_recipient} not in outbound allowlist");
        let mark_result = match uuid::Uuid::parse_str(&note_id) {
            Ok(uuid) => runtime
                .mark_outbound_message_failed(token, uuid, failed_at, last_error.clone())
                .await
                .map(|_| ()),
            Err(error) => Err(khive_runtime::RuntimeError::InvalidInput(format!(
                "note id {note_id} is not a valid UUID: {error}"
            ))),
        };
        match mark_result {
            Ok(_) => tracing::warn!(target: "khive_mcp::serve",
                note_id = %note_id,
                recipient = %log_recipient,
                "outbox loop: recipient not in allowlist; recorded permanent failure"
            ),
            Err(error) => tracing::warn!(target: "khive_mcp::serve",
                note_id = %note_id,
                recipient = %log_recipient,
                error = %error,
                "outbox loop: recipient not in allowlist; failed to record failure (will re-encounter)"
            ),
        }
        return Ok(None);
    }

    if let (true, Some(normalized)) = (external_recipient, normalized_recipient.as_deref()) {
        // ADR-200 §6: with a remote mirror configured, an external message reaches SMTP only in
        // a cycle whose refresh succeeded. A failed refresh leaves it pending, never failed.
        if email_policy.suppression_mirror().is_some() {
            if *mirror_cycle == MirrorCycle::NotRefreshed {
                refresh_suppression_mirror(runtime, mirror_cycle).await;
            }
            if *mirror_cycle == MirrorCycle::Failed {
                tracing::debug!(target: "khive_mcp::serve", note_id = %note_id,
                    "outbox loop: external message stays pending; suppression mirror refresh failed this cycle"
                );
                return Ok(None);
            }
        }
        let suppressions = khive_pack_comm::handlers::load_outbound_email_suppressions(runtime)
            .await
            .map_err(|error| {
                crate::components::ComponentError::Retryable(format!(
                    "outbound email suppression check is unavailable: {error}"
                ))
            })?;
        let recipient_key = email_policy.recipient_key(normalized);
        if khive_runtime::outbound_email_is_suppressed(
            normalized,
            recipient_key.as_deref(),
            &suppressions,
        ) {
            let failed_at = Utc::now().to_rfc3339();
            let last_error = "external recipient suppressed by outbound email suppression policy";
            runtime
                .mark_outbound_message_failed(token, note.id, failed_at, last_error.to_string())
                .await
                .map_err(|error| {
                    crate::components::ComponentError::Retryable(format!(
                        "suppressed outbound email could not be marked failed: {error}"
                    ))
                })?;
            tracing::warn!(target: "khive_mcp::serve", note_id = %note_id,
                recipient = %normalized,
                "outbox loop: external recipient is suppressed; recorded permanent failure"
            );
            return Ok(None);
        }
    }

    // ADR-200 §5.3: a message admitted under an earlier configuration may reach delivery
    // after the footer or the unsubscribe keys became unavailable. Fail it permanently,
    // naming the condition, without touching SMTP.
    let mut external_list_unsubscribe: Option<String> = None;
    let mut external_footer: Option<String> = None;
    if let (true, Some(normalized)) = (external_recipient, normalized_recipient.as_deref()) {
        let is_list = props
            .get("tags")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some("traffic:list")));
        let footer = match email_policy.external_footer_for_list(is_list) {
            Some(Ok(text)) => text.to_string(),
            Some(Err(reason)) => {
                let last_error = format!("external email footer is unavailable: {reason}");
                let failed_at = Utc::now().to_rfc3339();
                runtime
                    .mark_outbound_message_failed(token, note.id, failed_at, last_error.clone())
                    .await
                    .map_err(|error| {
                        crate::components::ComponentError::Retryable(format!(
                            "unavailable external footer could not be recorded as a failure: {error}"
                        ))
                    })?;
                tracing::warn!(target: "khive_mcp::serve", note_id = %note_id,
                    "outbox loop: external email footer unavailable; recorded permanent failure"
                );
                return Ok(None);
            }
            None => {
                let last_error = "external email configuration is unavailable";
                let failed_at = Utc::now().to_rfc3339();
                runtime
                    .mark_outbound_message_failed(token, note.id, failed_at, last_error.to_string())
                    .await
                    .map_err(|error| {
                        crate::components::ComponentError::Retryable(format!(
                            "unavailable external configuration could not be recorded as a failure: {error}"
                        ))
                    })?;
                return Ok(None);
            }
        };
        let Some(token_value) = email_policy.mint_unsubscribe_token(normalized) else {
            let last_error = "external email unsubscribe keys are unavailable";
            let failed_at = Utc::now().to_rfc3339();
            runtime
                .mark_outbound_message_failed(token, note.id, failed_at, last_error.to_string())
                .await
                .map_err(|error| {
                    crate::components::ComponentError::Retryable(format!(
                        "unavailable unsubscribe keys could not be recorded as a failure: {error}"
                    ))
                })?;
            tracing::warn!(target: "khive_mcp::serve", note_id = %note_id,
                "outbox loop: external unsubscribe keys unavailable; recorded permanent failure"
            );
            return Ok(None);
        };
        external_list_unsubscribe = Some(format!(
            "<mailto:{mailbox}?subject=unsubscribe%20{token_value}>"
        ));
        let instruction = format!(
            "To unsubscribe, send an email to {mailbox} with the subject: unsubscribe {token_value}"
        );
        external_footer = Some(footer.replace("{unsubscribe}", &instruction));
    }

    let subject = props
        .get("subject")
        .and_then(|value| value.as_str())
        .unwrap_or("(no subject)")
        .to_string();
    let content = note.content.clone();
    let thread_id = props
        .get("thread_id")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let in_reply_to = props
        .get("in_reply_to_message_id")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let references = props
        .get("references_chain")
        .and_then(|value| value.as_str())
        .map(str::to_string);

    // Mint-before-send through the comm-routed runtime's owner-only path.
    // Generic `update` correctly refuses caller patches to `external_id`.
    let message_id = match stored_external_id {
        Some(external_id) => external_id.to_string(),
        _ => {
            let message_id = domains.mint(note.id);
            let claim_result = match uuid::Uuid::parse_str(&note_id) {
                Ok(uuid) => {
                    runtime
                        .claim_outbound_message_external_id(token, uuid, message_id.clone())
                        .await
                }
                Err(error) => Err(khive_runtime::RuntimeError::InvalidInput(format!(
                    "note id {note_id} is not a valid UUID: {error}"
                ))),
            };
            if let Err(error) = claim_result {
                let mark_result = match uuid::Uuid::parse_str(&note_id) {
                    Ok(uuid) => record_outbound_claim_failure(runtime, token, uuid, &error).await,
                    Err(parse_error) => Err(khive_runtime::RuntimeError::InvalidInput(format!(
                        "note id {note_id} is not a valid UUID: {parse_error}"
                    ))),
                };
                match mark_result {
                    Ok(note) => tracing::warn!(target: "khive_mcp::serve",
                        note_id = %note_id,
                        error = %error,
                        permanent = outbound_claim_failure_is_permanent(&error),
                        delivery = ?note.properties.as_ref().and_then(|p| p.get("delivery")).and_then(|v| v.as_str()),
                        "outbox loop: claim failure handled; existing claim or terminal state preserved"
                    ),
                    Err(mark_error) => tracing::warn!(target: "khive_mcp::serve",
                        note_id = %note_id,
                        error = %error,
                        mark_error = %mark_error,
                        "outbox loop: claim failed and failure state could not be recorded"
                    ),
                }
                return Ok(None);
            }
            message_id
        }
    };

    // External messages append the operator's footer with the mailto instruction rendered
    // into `{unsubscribe}`, and carry the List-Unsubscribe mailto header. Policy-recipient
    // messages get neither.
    let content = match external_footer {
        Some(footer) => format!("{content}\n\n{footer}"),
        None => content,
    };
    let mut envelope = ChannelEnvelope::new(
        format!("email:{mailbox}"),
        format!("email:{recipient}"),
        content,
    )
    .with_subject(subject)
    .with_message_id(message_id.clone());
    if let Some(list_unsubscribe) = external_list_unsubscribe {
        envelope = envelope.with_list_unsubscribe(list_unsubscribe);
    }
    if let Some(thread_id) = thread_id {
        envelope = envelope.with_correlation(thread_id);
    }
    if let Some(in_reply_to) = in_reply_to {
        envelope = envelope.with_in_reply_to(in_reply_to);
    }
    if let Some(references) = references {
        envelope = envelope.with_references(references);
    }

    Ok(Some(Prepared {
        envelope,
        external_id: Some(message_id),
    }))
}

#[cfg(feature = "channel-email")]
async fn persist_email_diagnostic(
    runtime: &KhiveRuntime,
    token: &khive_runtime::NamespaceToken,
    note_id: uuid::Uuid,
    reason: &str,
) -> khive_runtime::RuntimeResult<()> {
    match runtime
        .record_outbound_external_id_diagnostic(token, note_id, reason)
        .await
    {
        Ok(diagnostic) => runtime
            .mark_outbound_external_id_diagnostic_recorded(token, note_id, diagnostic.id)
            .await
            .map(|_| ()),
        Err(error) => Err(error),
    }
}

/// A loop with no selectable adapter must fail before emitting liveness.
pub(super) fn validate_loop_channel(
    channel: &dyn Channel,
    expected_kind: &str,
) -> Result<(), crate::components::ComponentError> {
    if channel.kind() != expected_kind {
        return Err(crate::components::ComponentError::Permanent(format!(
            "outbox adapter kind {:?} does not match configured policy {:?}",
            channel.kind(),
            expected_kind
        )));
    }
    Ok(())
}
