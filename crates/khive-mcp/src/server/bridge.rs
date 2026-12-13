//! MCP request cancellation, planning, daemon forwarding, and bridge diagnostics.

use std::future::Future;

use khive_request::{parse_request, ArgValue, ExecutionMode, ParsedRequest};
use khive_runtime::{
    present_with_policy, render_format, DomainDisposition, OutputFormat, PresentationMode,
};
use rmcp::ErrorData as McpError;
use serde_json::{json, Value};

use crate::args::DaemonConfigSelection;
use crate::tools::request::RequestParams;

#[cfg(not(unix))]
use super::bridge_instance_id;
#[cfg(unix)]
use super::{aborted_entry, batch_status, cancelled_forward_error, failure_entry};
use super::{
    dsl_err_to_mcp, error_with_disposition, invalid_request_error, parse_output_format,
    parse_presentation_mode, serialize_response_value, validate_request_overrides, KhiveMcpServer,
};

// ── single MCP tool ─────────────────────────────────────────────────────────

pub(super) fn request_read_timeout() -> std::time::Duration {
    static TIMEOUT: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        // The storage resolver owns the accepted range and warns on a corrected value.
        let timeout = khive_storage::request_read_timeout_from_env();
        tracing::info!(
            target: "khive::config_lock",
            name = "KHIVE_REQUEST_READ_TIMEOUT_SECS",
            value = timeout.as_secs(),
        );
        timeout
    })
}

/// Ensure every MCP request attempt has a daemon/audit correlation id.
///
/// A caller-supplied id is an explicit retry/correlation key and therefore
/// wins unchanged. Otherwise the bridge mints an opaque nonzero 64-bit id from
/// UUID entropy before daemon forwarding or local fallback. The same value is
/// then echoed by the daemon frame and stamped into every operation's audit
/// resource, making a handler that disappears after admission observable.
pub(super) fn ensure_bridge_request_id(params: &mut RequestParams) -> u64 {
    if let Some(request_id) = params.request_id {
        return request_id;
    }

    let bytes = uuid::Uuid::new_v4().into_bytes();
    let high = u64::from_be_bytes(
        bytes[..8]
            .try_into()
            .expect("UUID high half is eight bytes"),
    );
    let low = u64::from_be_bytes(bytes[8..].try_into().expect("UUID low half is eight bytes"));
    let request_id = (high ^ low).max(1);
    params.request_id = Some(request_id);
    request_id
}

#[cfg(test)]
pub(super) async fn scope_mcp_request_read_cancellation<F>(
    cancellation: tokio_util::sync::CancellationToken,
    future: F,
) -> F::Output
where
    F: Future,
{
    scope_mcp_request_read_cancellation_with_timeout(cancellation, request_read_timeout(), future)
        .await
}

pub(super) async fn scope_mcp_request_read_cancellation_with_timeout<F>(
    cancellation: tokio_util::sync::CancellationToken,
    timeout: std::time::Duration,
    future: F,
) -> F::Output
where
    F: Future,
{
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    // Seed synchronously: a pre-cancelled rmcp context must be visible even
    // when the wrapped request future is ready before the bridge task's first
    // poll.
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(cancellation.is_cancelled());
    let _bridge = AbortOnDrop(tokio::spawn(async move {
        cancellation.cancelled().await;
        let _ = cancel_tx.send(true);
    }));
    khive_storage::scope_request_read_cancellation(
        cancel_rx,
        khive_storage::scope_request_read_ceiling(request_read_timeout(), timeout, future),
    )
    .await
}

/// Owned boxed future returned by the daemon-forwarding seam.
///
/// Ownership is deliberate: once daemon forwarding is admitted the exchange
/// runs in its own task, so dropping the outer MCP handler cannot drop the
/// socket future after the daemon may already have committed work.
#[cfg(unix)]
pub(super) type ForwardFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Option<Result<String, McpError>>> + Send + 'static>,
>;

/// Function pointer type for the daemon-forwarding seam, parameterized so
/// tests can inject a spy in place of the real `forward_or_spawn_with_config_and_packs`
/// call — the real call spawns/contacts an actual daemon process, which
/// tests must not do. `packs` mirrors `forward_or_spawn_with_config_and_packs`'s own
/// optional `packs` argument exactly: the `Some`/`None` decision is made by
/// the shared call site in `request_with_forward`, not inside the adapter,
/// so a spy standing in for this seam observes the same optional arguments
/// the real function would receive. Config and database overrides are owned
/// because the admitted exchange is run in a separate task.
#[cfg(unix)]
pub(super) type ForwardFnPtr = fn(
    khive_runtime::DaemonRequestFrame,
    Option<DaemonConfigSelection>,
    Option<String>,
    Option<Vec<String>>,
    bool,
) -> ForwardFuture;

/// Adapts the real `forward_or_spawn_with_replay_policy` to the `ForwardFnPtr`
/// signature. A pure pass-through — the `Some`/`None` decision already
/// happened at the call site — so this boundary carries no logic a test
/// spy could fail to observe.
#[cfg(unix)]
fn forward_or_spawn_boxed(
    frame: khive_runtime::DaemonRequestFrame,
    config: Option<DaemonConfigSelection>,
    db: Option<String>,
    packs: Option<Vec<String>>,
    replay_read_only: bool,
) -> ForwardFuture {
    Box::pin(async move {
        crate::daemon::forward_or_spawn_with_replay_policy(
            &frame,
            config.as_ref(),
            db.as_deref(),
            packs.as_deref(),
            replay_read_only,
        )
        .await
    })
}

impl KhiveMcpServer {
    pub(crate) fn with_daemon_spawn_overrides(
        mut self,
        config: Option<DaemonConfigSelection>,
        db: Option<String>,
    ) -> Self {
        self.spawn_config = config;
        self.spawn_db = db;
        self
    }

    #[cfg(all(test, unix))]
    pub(crate) fn daemon_spawn_overrides(&self) -> (Option<&std::path::Path>, Option<&str>) {
        (
            self.spawn_config.as_ref().map(DaemonConfigSelection::path),
            self.spawn_db.as_deref(),
        )
    }

    pub(crate) fn plan_ops(&self, ops: &str) -> String {
        let catalog = self
            .registry
            .all_verbs_with_names()
            .into_iter()
            .map(|(pack, handler)| (handler.name.to_string(), pack.to_string()))
            .chain(
                self.registry
                    .mounted_verb_snapshot()
                    .into_iter()
                    .map(|verb| {
                        (
                            verb["verb"].as_str().unwrap_or_default().to_owned(),
                            verb["pack"].as_str().unwrap_or_default().to_owned(),
                        )
                    }),
            )
            .collect();
        khive_request::plan_request(ops, &catalog).to_string()
    }

    fn plan_bridge_ops(&self, ops: &str) -> String {
        let mut plan: Value =
            serde_json::from_str(&self.plan_ops(ops)).expect("plan output is always JSON");
        if let Some(stages) = plan.get_mut("stages").and_then(Value::as_array_mut) {
            for stage in stages {
                if stage["verb"] == "bridge.diagnostics" || stage["verb"] == "bridge.share" {
                    stage["known"] = Value::Bool(true);
                    stage["pack"] = json!("bridge-control");
                }
            }
        }
        plan.to_string()
    }

    /// Attach a read-only refusal to a plan. A plan that is not a JSON object cannot carry the
    /// annotation, so the request is refused with the same reason instead of answering a plan.
    fn annotate_read_only_refusal(&self, plan: &str, reason: String) -> Result<String, McpError> {
        match serde_json::from_str::<Value>(plan) {
            Ok(Value::Object(mut fields)) => {
                fields.insert("admitted".into(), Value::Bool(false));
                fields.insert("refusal_reason".into(), Value::String(reason));
                Ok(Value::Object(fields).to_string())
            }
            _ => Err(invalid_request_error(reason)),
        }
    }

    fn bridge_diagnostics_response(
        &self,
        p: &RequestParams,
        parsed: &ParsedRequest,
    ) -> Result<String, McpError> {
        if !self.stdio_bridge {
            return Err(invalid_request_error(
                "bridge.diagnostics is available only on the stdio bridge".into(),
            ));
        }
        if parsed.mode != ExecutionMode::Single || parsed.ops.len() != 1 {
            return Err(invalid_request_error(
                "bridge.diagnostics must be the only operation in an unbatched request".into(),
            ));
        }
        if p.save_to.is_some() {
            return Err(invalid_request_error(
                "bridge.diagnostics does not accept save_to".into(),
            ));
        }
        let op = &parsed.ops[0];
        let is_help = op.args.len() == 1
            && matches!(
                op.args.get("help"),
                Some(ArgValue::Value(Value::Bool(true)))
            );
        if !op.args.is_empty() && !is_help {
            return Err(invalid_request_error(
                "bridge.diagnostics accepts only help=true".into(),
            ));
        }
        validate_request_overrides(p, 1)?;
        if khive_storage::request_read_is_cancelled() {
            return Err(McpError::internal_error(
                "request cancelled before bridge diagnostics read",
                Some(error_with_disposition(
                    json!({"kind":"cancelled", "message":"request cancelled before bridge diagnostics read"}),
                    DomainDisposition::NotCommitted,
                )),
            ));
        }

        let result = if is_help {
            bridge_diagnostics_help()
        } else {
            #[cfg(unix)]
            {
                let mut result = bridge_diagnostics_value().ok_or_else(|| {
                    McpError::internal_error(
                        "bridge fallback total overflow",
                        Some(error_with_disposition(
                            json!({"kind":"counter_overflow", "message":"bridge fallback total overflow"}),
                            DomainDisposition::NotCommitted,
                        )),
                    )
                })?;
                if self.daemon_only {
                    result["daemon_only"] = json!(true);
                }
                if let Some(computer) = &self.computer {
                    result["computer"] = json!({
                        "label": computer.label(),
                        "routed_requests": computer.routed_requests(),
                    });
                }
                if let Some(share) = &self.share.bridge {
                    result["share"] = share.diagnostics();
                }
                result
            }
            #[cfg(not(unix))]
            {
                bridge_diagnostics_value()
            }
        };
        self.bridge_result_envelope(p, "bridge.diagnostics", result)
    }

    /// The envelope of one bridge verb's result, presented and formatted as
    /// the request asks.
    pub(super) fn bridge_result_envelope(
        &self,
        p: &RequestParams,
        tool: &str,
        result: Value,
    ) -> Result<String, McpError> {
        let presentation =
            parse_presentation_mode(p.presentation.as_deref()).map_err(invalid_request_error)?;
        let presentation_per_op: Option<Vec<Option<PresentationMode>>> =
            p.presentation_per_op.as_ref().map(|modes| {
                modes
                    .iter()
                    .map(|mode| {
                        mode.as_deref().map(|mode| {
                            parse_presentation_mode(Some(mode))
                                .expect("presentation override was validated")
                        })
                    })
                    .collect()
            });
        let effective_presentation = presentation_per_op
            .as_ref()
            .and_then(|modes| modes.first())
            .and_then(|mode| *mode)
            .unwrap_or(presentation);
        let result = present_with_policy(
            result,
            effective_presentation,
            chrono::Utc::now().timestamp(),
            if tool == "verbs" {
                self.registry.presentation_policy_for(tool)
            } else {
                khive_runtime::VerbPresentationPolicy::Standard
            },
        );
        let batch_format = parse_output_format(p.format.as_deref())
            .map_err(invalid_request_error)?
            .unwrap_or(self.default_output_format);
        let format_per_op: Option<Vec<Option<OutputFormat>>> =
            p.format_per_op.as_ref().map(|formats| {
                formats
                    .iter()
                    .map(|format| {
                        parse_output_format(format.as_deref())
                            .expect("format override was validated")
                    })
                    .collect()
            });
        let effective_format = format_per_op
            .as_ref()
            .and_then(|formats| formats.first())
            .and_then(|format| *format)
            .unwrap_or(batch_format);
        let formatted = if effective_format == OutputFormat::Json {
            khive_runtime::presentation::prepare_format_value(
                result,
                effective_format,
                effective_presentation,
            )
        } else {
            Value::String(render_format(
                result,
                effective_format,
                effective_presentation,
            ))
        };
        Ok(serialize_response_value(&json!({
            "results": [{"ok": true, "tool": tool, "result": formatted}],
            "summary": {"total": 1, "succeeded": 1, "failed": 0, "aborted": 0},
            "status": "success",
        })))
    }

    async fn standalone_native_catalog(
        &self,
        p: &RequestParams,
        op: &khive_request::ParsedOp,
    ) -> Result<String, McpError> {
        let args = op
            .args
            .iter()
            .map(|(name, arg)| {
                arg.as_value()
                    .cloned()
                    .map(|value| (name.clone(), value))
                    .ok_or_else(|| {
                        invalid_request_error(
                            "standalone verbs() requires literal arguments".into(),
                        )
                    })
            })
            .collect::<Result<serde_json::Map<_, _>, _>>()?;
        let params = Value::Object(args);
        let identity = self.local_request_identity(p.request_id);
        let result = if params.get("help").and_then(Value::as_bool) == Some(true) {
            // The eligible native handler is known; the registry's ordinary help path
            // describes it before Gate admission or handler invocation.
            self.registry
                .dispatch_with_disposition("verbs", params, identity)
                .await
        } else {
            self.registry
                .dispatch_intercepted_with_metadata_and_disposition(
                    "verbs",
                    &params,
                    identity.as_ref(),
                    |_| async {
                        let result = khive_pack_kg::native_verb_catalog(
                            &self.registry,
                            params.clone(),
                            |verb| self.admits_native_read(verb),
                        )?;
                        Ok(khive_runtime::InterceptedDispatchResult::new(result, ()))
                    },
                )
                .await
                .map(|outcome| outcome.result)
        };
        match result {
            Ok(value) => self.bridge_result_envelope(p, "verbs", value),
            Err(error) => {
                let entry = super::DispatchFailure::from_dispatch("verbs", error).into_entry();
                Ok(serialize_response_value(&json!({
                    "results": [entry], "status": "partial",
                    "summary": { "total": 1, "succeeded": 0, "failed": 1, "aborted": 0 }
                })))
            }
        }
    }

    pub(super) fn admits_native_read(&self, verb: &str) -> bool {
        #[cfg(unix)]
        if let Some(computer) = &self.computer {
            use super::computer_routing::{Home, Placement};
            if computer.routing.place_tool(verb) != Placement::Home(Home::Store) {
                return false;
            }
        }
        self.registry.serves_reviewed_native_read(verb)
    }

    fn read_only_refusal(&self, p: &RequestParams, parsed: &ParsedRequest) -> Option<String> {
        if p.save_to.is_some() {
            return Some("--read-only refuses save_to".into());
        }
        for op in &parsed.ops {
            if !self.admits_native_read(&op.tool) {
                return Some(khive_runtime::VerbRegistry::read_only_refusal_message(
                    &op.tool,
                ));
            }
            if op.tool == "verbs" && parsed.mode != ExecutionMode::Single {
                return Some("--read-only requires verbs() as a standalone operation".into());
            }
        }
        None
    }

    pub(super) fn plan_response(&self, p: &RequestParams) -> Result<Option<String>, McpError> {
        if p.plan != Some(true) {
            return Ok(None);
        }
        p.validate_plan_envelope()?;
        let parsed = parse_request(&p.ops).ok();
        let has_bridge_control = self.stdio_bridge
            && parsed.as_ref().is_some_and(|request| {
                request.ops.iter().any(|op| {
                    op.tool == "bridge.diagnostics" || (cfg!(unix) && op.tool == "bridge.share")
                })
            });
        let plan = if has_bridge_control {
            // Ordinary stdio control plans describe the process-local verb without annotating homes.
            self.plan_bridge_ops(&p.ops)
        } else {
            let plan = self.plan_ops(&p.ops);
            #[cfg(unix)]
            let plan = match &self.computer {
                Some(computer) => computer.plan_with_homes(plan, &p.ops),
                None => plan,
            };
            plan
        };
        if self.bridge_read_only {
            if let Some(parsed) = parsed {
                if let Some(reason) = self.read_only_refusal(p, &parsed) {
                    return Ok(Some(self.annotate_read_only_refusal(&plan, reason)?));
                }
            }
        }
        Ok(Some(plan))
    }

    /// Build [`Self::request_with_cancellation`] inside this plain function and
    /// box it.
    ///
    /// `request` hands this future by value to the read-scope wrappers, and an
    /// unoptimized build reserves room for the whole future in the poll frame of
    /// each wrapper it passes through. Boxed here, each of them holds a pointer.
    pub(super) fn request_with_cancellation_boxed(
        &self,
        p: RequestParams,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, McpError>> + Send + '_>> {
        Box::pin(self.request_with_cancellation(p))
    }

    pub(super) async fn request_with_cancellation(
        &self,
        p: RequestParams,
    ) -> Result<String, McpError> {
        let parsed = parse_request(&p.ops);
        #[cfg(unix)]
        if self.daemon_only {
            let parsed = parsed.map_err(dsl_err_to_mcp)?;
            if p.save_to.is_some()
                || p.plan == Some(true)
                || super::bridge_share::parsed_contains_bridge_share(&parsed)
            {
                return Err(invalid_request_error(
                    "KHIVE_DAEMON_ONLY refuses save_to, plan=true and bridge.share".into(),
                ));
            }
            if parsed_contains_bridge_diagnostics(&parsed) {
                return self.bridge_diagnostics_response(&p, &parsed);
            }
            validate_request_overrides(&p, parsed.ops.len())?;
            let mut p = p;
            ensure_bridge_request_id(&mut p);
            return self
                .request_on_store(p, &parsed, |frame, _, _, _, _| {
                    Box::pin(async move { Some(crate::daemon::forward_only(&frame).await) })
                })
                .await;
        }
        if self.bridge_read_only {
            if let Some(plan) = self.plan_response(&p)? {
                return Ok(plan);
            }
        }
        if let Ok(ref parsed) = parsed {
            if self.bridge_read_only {
                if let Some(reason) = self.read_only_refusal(&p, parsed) {
                    return Err(invalid_request_error(reason));
                }
            }
            #[cfg(unix)]
            if super::bridge_share::parsed_contains_bridge_share(parsed) {
                if p.plan == Some(true) && self.stdio_bridge {
                    p.validate_plan_envelope()?;
                    return Ok(self.plan_bridge_ops(&p.ops));
                }
                if p.plan != Some(true) {
                    return self.bridge_share_response(&p, parsed).await;
                }
            }
            if parsed_contains_bridge_diagnostics(parsed) {
                if p.plan == Some(true) && self.stdio_bridge {
                    p.validate_plan_envelope()?;
                    return Ok(self.plan_bridge_ops(&p.ops));
                }
                if p.plan != Some(true) {
                    return self.bridge_diagnostics_response(&p, parsed);
                }
            }
        }
        #[cfg(unix)]
        if let Some(executable) = &self.bridge_executable {
            executable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .check()?;
        }
        if let Some(plan) = self.plan_response(&p)? {
            return Ok(plan);
        }
        let parsed = parsed.map_err(dsl_err_to_mcp)?;
        let mut p = p;
        let request_id = ensure_bridge_request_id(&mut p);
        tracing::debug!(
            target: "khive_mcp::server",
            request_id,
            "MCP request admitted with bridge correlation id"
        );
        #[cfg(unix)]
        return self
            .route_parsed_request(p, parsed, forward_or_spawn_boxed)
            .await;
        #[cfg(not(unix))]
        return self.route_parsed_request(p, parsed).await;
    }

    /// Exercise admission and routing with a test-provided forwarding seam.
    #[cfg(test)]
    pub(super) async fn request_with_forward(
        &self,
        p: RequestParams,
        #[cfg(unix)] forward_fn: ForwardFnPtr,
    ) -> Result<String, McpError> {
        if let Some(plan) = self.plan_response(&p)? {
            return Ok(plan);
        }
        let parsed = parse_request(&p.ops).map_err(dsl_err_to_mcp)?;
        if self.bridge_read_only {
            if let Some(reason) = self.read_only_refusal(&p, &parsed) {
                return Err(invalid_request_error(reason));
            }
        }
        #[cfg(unix)]
        return self.route_parsed_request(p, parsed, forward_fn).await;
        #[cfg(not(unix))]
        return self.route_parsed_request(p, parsed).await;
    }

    async fn route_parsed_request(
        &self,
        p: RequestParams,
        parsed: ParsedRequest,
        #[cfg(unix)] forward_fn: ForwardFnPtr,
    ) -> Result<String, McpError> {
        #[cfg(unix)]
        if super::bridge_share::parsed_contains_bridge_share(&parsed) {
            return self.bridge_share_response(&p, &parsed).await;
        }
        if parsed_contains_bridge_diagnostics(&parsed) {
            return self.bridge_diagnostics_response(&p, &parsed);
        }
        validate_request_overrides(&p, parsed.ops.len())?;
        if let [op] = parsed.ops.as_slice() {
            if self.bridge_read_only && parsed.mode == ExecutionMode::Single && op.tool == "verbs" {
                return self.standalone_native_catalog(&p, op).await;
            }
        }
        // A caller with a computer sees the computer's verbs for each routed
        // pack (ADR-220 section 8).
        #[cfg(unix)]
        if let Some(computer) = self.computer.clone() {
            if parsed
                .ops
                .iter()
                .any(|op| op.tool == super::computer_catalog::VERBS_VERB)
            {
                return self
                    .request_with_computer_catalog(&computer, p, &parsed, forward_fn)
                    .await;
            }
        }
        #[cfg(unix)]
        if let Some((computer, plan)) = self.computer_route(&parsed) {
            return self
                .request_routed(&computer, &plan, &parsed, p, forward_fn)
                .await;
        }
        #[cfg(unix)]
        return self.request_on_store(p, &parsed, forward_fn).await;
        #[cfg(not(unix))]
        return self.request_on_store(p, &parsed).await;
    }

    /// The store's part of a request: forwarded to the warm daemon or
    /// dispatched here, as every request was before ADR-220. A request with no
    /// operation for the caller's computer comes here whole.
    pub(super) async fn request_on_store(
        &self,
        p: RequestParams,
        parsed: &ParsedRequest,
        #[cfg(unix)] forward_fn: ForwardFnPtr,
    ) -> Result<String, McpError> {
        #[cfg(unix)]
        let replay_read_only = !parsed.ops.is_empty()
            && parsed
                .ops
                .iter()
                .all(|op| self.registry.is_read_replay_safe(&op.tool));
        #[cfg(not(unix))]
        let _ = parsed;

        // Forward to the warm daemon when reachable, auto-spawning it
        // on first use. An ordinary no-socket condition, a namespace
        // mismatch, or KHIVE_NO_DAEMON falls through to local dispatch.
        // A confirmed respawn failure (spawn error, or the child exits
        // before binding the socket) instead returns a caller-visible
        // `respawn_failed` error without local dispatch, per ADR-049
        // Amendment 2.
        //
        // Check cancellation before either forwarding or local dispatch. After
        // forwarding is admitted, retain the outcome even if cancellation arrives.
        #[cfg(unix)]
        if khive_storage::request_read_is_cancelled() {
            return Err(McpError::internal_error(
                "request cancelled before daemon dispatch",
                Some(error_with_disposition(
                    json!({"kind":"cancelled", "message":"request cancelled before daemon dispatch"}),
                    DomainDisposition::NotCommitted,
                )),
            ));
        }
        // In-memory state belongs to this runtime. Even a daemon with the same
        // configuration would own a separate store, so keep these requests local.
        #[cfg(unix)]
        let in_memory = self
            .runtime
            .as_ref()
            .is_some_and(|runtime| !runtime.backend().is_file_backed());
        #[cfg(unix)]
        if !in_memory {
            // Reserve the destination before any operation runs.
            let save_sink = p
                .save_to
                .as_deref()
                .map(|path| {
                    crate::save_sink::JsonlSaveSink::new(std::path::Path::new(path), true)
                        .map_err(|error| invalid_request_error(format!("save_to: {error}")))
                })
                .transpose()?;
            let save_sink = std::sync::Arc::new(std::sync::Mutex::new(save_sink));
            let forward_sink = save_sink.clone();
            let frame = self.wire_daemon_frame(&p);
            let request_id = frame.request_id;
            // Forward this server's own resolved pack list so a daemon this
            // call spawns serves the SAME packs this process registered —
            // `pack_names()` reflects the actual loaded registry regardless
            // of whether that selection came from `--pack`, `KHIVE_PACKS`,
            // or a discovered `[runtime].packs` config entry, none of which
            // otherwise reach a freshly spawned child (khive-oss#1941).
            let resolved_packs: Vec<String> = self
                .registry
                .pack_names()
                .into_iter()
                .map(str::to_string)
                .collect();
            // Captured at the moment the forward is admitted so the
            // post-cancellation wait below can bound itself by the time
            // actually left on the REQUEST's own deadline, not by a fresh
            // full ceiling starting from whenever cancellation happens to
            // arrive. Also propagated into the spawned task itself
            // (`inherit_request_read_context`) so the forwarding path's
            // socket-exchange deadline is this exact same instant, instead
            // of a second, independently-ticking relative timer.
            let post_cancellation_deadline = khive_storage::capture_request_read_context()
                .deadline()
                .map(khive_storage::RequestReadDeadline::async_at);
            let spawn_config = self.spawn_config.clone();
            let spawn_db = self.spawn_db.clone();
            let mut forward_task =
                tokio::spawn(khive_storage::inherit_request_read_context(async move {
                    let outcome = crate::daemon::SAVE_SINK
                        .scope(
                            forward_sink,
                            forward_fn(
                                frame,
                                spawn_config,
                                spawn_db,
                                Some(resolved_packs),
                                replay_read_only,
                            ),
                        )
                        .await;
                    tracing::debug!(
                        target: "khive_mcp::server",
                        request_id,
                        daemon_outcome_present = outcome.is_some(),
                        "admitted daemon forward reached a terminal outcome"
                    );
                    outcome
                }));
            let mut cancelled_during_forward = false;
            let forwarded = tokio::select! {
                result = &mut forward_task => result,
                _ = khive_storage::wait_for_request_read_cancellation() => {
                    cancelled_during_forward = true;
                    tracing::warn!(
                        target: "khive_mcp::server",
                        request_id,
                        "request cancellation arrived after daemon admission; shielding the \
                         forward until its per-operation outcome is known"
                    );
                    // Shielding the forward must still be bounded: a stalled
                    // daemon or a silent same-UID socket peer must not keep
                    // this handler (and the task awaiting it) alive forever.
                    // Wait only for whatever time remains on the request's
                    // own absolute deadline (captured above, before this
                    // select ever ran) rather than starting a fresh
                    // `request_read_timeout()` ceiling from the moment
                    // cancellation happens to arrive — a request cancelled a
                    // moment before its own deadline must not then hold this
                    // handler for almost another full ceiling. When no
                    // deadline was installed (a direct `request_with_forward`
                    // call outside `scope_mcp_request_read_cancellation`, as
                    // some tests do), fall back to `request_read_timeout()`.
                    // If the deadline had already passed by the time
                    // cancellation arrived, `timeout_at` elapses on its very
                    // next poll — an immediate unknown-outcome return, which
                    // is the only consistent reading: there is no time left
                    // to shield the forward with.
                    let wait_result = match post_cancellation_deadline {
                        Some(deadline) => {
                            tokio::time::timeout_at(deadline, &mut forward_task).await
                        }
                        None => {
                            tokio::time::timeout(request_read_timeout(), &mut forward_task).await
                        }
                    };
                    match wait_result
                    {
                        Ok(result) => result,
                        Err(_elapsed) => {
                            // Never abort the task: the daemon may already
                            // have committed. Just stop waiting on it here —
                            // dropping the `JoinHandle` detaches without
                            // cancelling, so the forward keeps running to
                            // completion on its own.
                            tracing::warn!(
                                target: "khive_mcp::server",
                                request_id,
                                "admitted daemon forward did not resolve within the \
                                 post-cancellation wait bound; reporting an unknown \
                                 outcome and leaving the forward to finish on its own"
                            );
                            drop(save_sink.lock().expect("save sink lock poisoned").take());
                            return Err(cancelled_forward_error(request_id));
                        }
                    }
                }
            };
            let forwarded = forwarded.map_err(|error| {
                McpError::internal_error(
                    format!(
                        "daemon forwarding task failed after admission ({error}); outcome is \
                         unknown and the request must not be retried blindly"
                    ),
                    Some(json!({
                        "outcome": "unknown",
                        "kind": "transport",
                        "message": format!("daemon forwarding task failed after admission ({error}); outcome is unknown and the request must not be retried blindly"),
                                    "domain_disposition": "unknown",
                        "retryable": false,
                        "request_id": request_id,
                    })),
                )
            })?;
            let save_sink = save_sink.lock().expect("save sink lock poisoned").take();
            if let Some(res) = forwarded {
                return match res {
                    Ok(s) => {
                        if let Some(sink) = save_sink {
                            let result: Value = serde_json::from_str(&s).map_err(|_| {
                                super::request_internal_error(
                                    "save_to: daemon returned an invalid response; outcome is unknown".into(),
                                )
                            })?;
                            if result.get("__khive_save_stream") == Some(&Value::Bool(true)) {
                                let mut manifest = sink.finish_stream(result).map_err(|error| {
                                    super::request_internal_error(format!(
                                        "save_to: {error}; outcome is unknown"
                                    ))
                                })?;
                                manifest["served_by"] = json!("daemon");
                                return serde_json::to_string(&manifest).map_err(|error| {
                                    super::request_internal_error(format!(
                                        "serialize manifest: {error}"
                                    ))
                                });
                            }
                            // ADR-049 Amendment 18: the daemon sends every saved
                            // reply in parts ending with a completion frame. A
                            // reply in one frame did not come from that path, so
                            // nothing is published and the outcome is unknown.
                            drop(sink);
                            Err(super::save_to_write_error(
                                "save_to: daemon did not send the saved reply in parts ending with a completion frame; outcome is unknown".into(),
                                &result,
                            ))
                        } else {
                            Ok(s)
                        }
                    }
                    // #947/#898: a strict-mode pre-dispatch rejection is
                    // tagged with
                    // `daemon::STRICT_FALLBACK_MARKER` so it can be reshaped
                    // into the normal per-op envelope instead of surfacing as
                    // an RPC-level error. Every other daemon-forward error
                    // (non-strict respawn failure, protocol mismatch,
                    // oversized frame, ambiguous post-write outcome) is
                    // untagged and passes through unchanged.
                    Err(e) => match strict_fallback_reason(&e) {
                        Some(reason) => strict_fallback_envelope_response_with_pid(
                            &p,
                            reason,
                            crate::daemon::daemon_reported_pid(e.data.as_ref()),
                        ),
                        None => Err(e),
                    },
                };
            }
            // The forward produced no daemon-side outcome (e.g. no socket,
            // `KHIVE_NO_DAEMON`). `tokio::select!` is unbiased, so the
            // task-result arm can win with `None` in the same instant
            // cancellation becomes visible — `cancelled_during_forward` alone
            // would miss that race. Re-check the flag directly so local
            // dispatch never runs after an admitted cancellation regardless
            // of which arm happened to win.
            if cancelled_during_forward || khive_storage::request_read_is_cancelled() {
                return Err(McpError::internal_error(
                    "request cancelled before local fallback dispatch",
                    Some(json!({
                        "outcome": "not_dispatched",
                        "kind": "cancelled",
                        "message": "request cancelled before local fallback dispatch",
                        "domain_disposition": "not_committed",
                        "retryable": true,
                        "request_id": request_id,
                    })),
                ));
            }
        }
        #[cfg(unix)]
        if self.daemon_only {
            return Err(super::request_internal_error(
                "daemon-only client has no local route".into(),
            ));
        }
        self.dispatch_request_wire(p).await
    }
}

#[cfg(unix)]
fn bridge_diagnostics_value() -> Option<Value> {
    crate::daemon::bridge_diagnostics_snapshot()
        .map(|snapshot| serde_json::to_value(snapshot).expect("bridge snapshot is serializable"))
}

#[cfg(not(unix))]
fn bridge_diagnostics_value() -> Value {
    json!({
        "bridge_instance_id": bridge_instance_id(),
        "pid": std::process::id(),
        "fallback_reasons": {
            "config_mismatch": 0,
            "namespace_mismatch": 0,
            "no_socket": 0,
            "parse_failure": 0,
            "protocol_mismatch": 0,
        },
        "fallback_total": 0,
        "strict_violations": 0,
        "daemon_slow": {"before_dispatch": 0, "after_write": 0},
    })
}

pub(super) fn parsed_contains_bridge_diagnostics(parsed: &ParsedRequest) -> bool {
    parsed.ops.iter().any(|op| op.tool == "bridge.diagnostics")
}

fn bridge_diagnostics_help() -> Value {
    let counter = json!({"type":"integer", "minimum":0});
    json!({
        "verb": "bridge.diagnostics",
        "pack": "bridge-control",
        "description": "Read this stdio bridge process image's fallback and slow-daemon counters without daemon or store access.",
        "category": "Read",
        "params": [{
            "name": "help",
            "type": "boolean",
            "required": false,
            "description": "Set to true to return this local schema. No other operation argument is accepted."
        }],
        "input_schema": {
            "type": "object",
            "properties": {"help": {"const": true}},
            "additionalProperties": false
        },
        "result_schema": {
            "type": "object",
            "required": ["bridge_instance_id", "pid", "fallback_reasons", "fallback_total", "strict_violations", "daemon_slow"],
            "properties": {
                "bridge_instance_id": {"type":"string", "format":"uuid", "description":"Full 36-character generation UUID; changes after an in-place re-exec."},
                "pid": {"type":"integer", "minimum":0},
                "fallback_reasons": {
                    "type":"object",
                    "required": ["config_mismatch", "namespace_mismatch", "no_socket", "parse_failure", "protocol_mismatch"],
                    "properties": {
                        "config_mismatch": counter,
                        "namespace_mismatch": counter,
                        "no_socket": counter,
                        "parse_failure": counter,
                        "protocol_mismatch": counter
                    },
                    "additionalProperties": false
                },
                "fallback_total": counter,
                "strict_violations": counter,
                "daemon_slow": {
                    "type":"object",
                    "description":"Requests refused because the daemon was alive but did not answer in time; not fallbacks, so not in fallback_total.",
                    "required": ["before_dispatch", "after_write"],
                    "properties": {
                        "before_dispatch": counter,
                        "after_write": counter
                    },
                    "additionalProperties": false
                },
                "computer": {
                    "type":"object",
                    "description":"Present when this caller's configuration has a [computer] table (ADR-220): the computer as name (host:port), and how many requests with an operation for it this bridge has handled, refused ones included.",
                    "required": ["label", "routed_requests"],
                    "properties": {
                        "label": {"type":"string"},
                        "routed_requests": counter
                    },
                    "additionalProperties": false
                }
            },
            "additionalProperties": false
        },
        "identifier_resolution": khive_runtime::pack::identifier_resolution_help(),
    })
}

/// Extract the fallback-reason string from a strict-mode rejection's
/// [`McpError`] (#947), or `None` if `e` is not tagged with
/// [`crate::daemon::STRICT_FALLBACK_MARKER`] — i.e. some other daemon-forward
/// error that must stay an RPC-level error.
#[cfg(unix)]
fn strict_fallback_reason(e: &McpError) -> Option<String> {
    let data = e.data.as_ref()?;
    if data.get(crate::daemon::STRICT_FALLBACK_MARKER)?.as_bool() != Some(true) {
        return None;
    }
    data.get("reason")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Build the wire-contract failed-op envelope for a strict-mode daemon
/// fallback rejection (#947 Medium finding).
///
/// The request was never attempted — locally or on the daemon — but the wire
/// response must still be a normal per-op envelope
/// (`{"results": [...], "summary": {...}}`) reporting the fallback reason as
/// each op's `error`, not an RPC-level `McpError`. Chain mode aborts after the
/// first op, matching `run_parsed`'s `Chain` arm and the wire contract's
/// documented abort-on-failure behavior for `|`-chained ops.
#[cfg(all(unix, test))]
pub(super) fn strict_fallback_envelope_response(
    p: &RequestParams,
    reason: String,
) -> Result<String, McpError> {
    strict_fallback_envelope_response_with_pid(p, reason, None)
}

#[cfg(unix)]
fn strict_fallback_envelope_response_with_pid(
    p: &RequestParams,
    reason: String,
    daemon_pid: Option<u32>,
) -> Result<String, McpError> {
    let parsed = parse_request(&p.ops).map_err(dsl_err_to_mcp)?;
    let total = parsed.ops.len();
    let remedy = if reason == "config_mismatch" {
        crate::daemon::config_mismatch_remedy(daemon_pid)
    } else {
        "rebuild with `make local` and retry".to_owned()
    };
    let error_msg = format!(
        "daemon fallback rejected in strict mode (KHIVE_DAEMON_STRICT, or a daemon \
         socket or PID file on disk): reason={reason}; refusing to complete the request \
         via local dispatch; {remedy}"
    );

    let results: Vec<Value> = match parsed.mode {
        ExecutionMode::Chain => parsed
            .ops
            .iter()
            .enumerate()
            .map(|(i, op)| {
                if i == 0 {
                    failure_entry(
                        op.tool.clone(),
                        json!(error_msg),
                        DomainDisposition::NotCommitted,
                    )
                } else {
                    aborted_entry(op.tool.clone(), None)
                }
            })
            .collect(),
        ExecutionMode::Single | ExecutionMode::Parallel => parsed
            .ops
            .iter()
            .map(|op| {
                failure_entry(
                    op.tool.clone(),
                    json!(error_msg),
                    DomainDisposition::NotCommitted,
                )
            })
            .collect(),
    };

    let aborted = if parsed.mode == ExecutionMode::Chain {
        total.saturating_sub(1)
    } else {
        0
    };
    let failed = total - aborted;
    Ok(serde_json::to_string(&json!({
        "results": results,
        "summary": { "total": total, "succeeded": 0, "failed": failed, "aborted": aborted },
        "status": batch_status(failed, aborted),
    }))
    .expect("envelope of string/bool JSON values always serializes"))
}

#[cfg(test)]
#[path = "bridge_read_only_tests.rs"]
mod bridge_read_only_tests;
