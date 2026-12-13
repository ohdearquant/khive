//! Batch work items, response budgets and typed dispatch failure envelopes.

use khive_runtime::{
    DispatchError, DomainDisposition, OutputFormat, PresentationMode, RuntimeError,
};
use khive_types::RefusalReason;
use serde_json::{json, Value};

#[cfg(doc)]
use super::execute_bounded_units;
use super::MAX_BATCH_CONCURRENCY;

pub(super) struct BatchTask<F> {
    pub(super) index: usize,
    pub(super) tool: String,
    pub(super) future: F,
}

impl<F> BatchTask<F> {
    /// Check the actual task before the driver stores it in its polling frame.
    #[inline]
    pub(super) fn checked_inline_size(self) -> Self {
        // Allow both thin and fat boxed-future pointers, plus the named metadata.
        const MAX_INLINE_BYTES: usize = std::mem::size_of::<usize>()
            + std::mem::size_of::<String>()
            + 2 * std::mem::size_of::<usize>();
        debug_assert!(
            std::mem::size_of_val(&self) <= MAX_INLINE_BYTES,
            "batch_task_inline_layout_bound: actual={} budget={} future={}",
            std::mem::size_of_val(&self),
            MAX_INLINE_BYTES,
            std::mem::size_of_val(&self.future),
        );
        self
    }
}

/// One bracketed-batch unit's future (ADR-016 Amendment 2): a linear chain
/// dispatched under [`execute_bounded_units`]'s concurrency cap.
pub(super) struct UnitTask<F> {
    pub(super) future: F,
}

impl<F> UnitTask<F> {
    /// Check the actual unit task, including any future task fields.
    #[inline]
    pub(super) fn checked_inline_size(self) -> Self {
        const MAX_INLINE_BYTES: usize = 2 * std::mem::size_of::<usize>();
        debug_assert!(
            std::mem::size_of_val(&self) <= MAX_INLINE_BYTES,
            "unit_task_inline_layout_bound: actual={} budget={} future={}",
            std::mem::size_of_val(&self),
            MAX_INLINE_BYTES,
            std::mem::size_of_val(&self.future),
        );
        self
    }
}

/// A leaf's resolved rendering choices, kept outside the wire envelope.
pub(super) struct LeafPresentation {
    pub(super) index: usize,
    pub(super) parse_content: bool,
    pub(super) mode: PresentationMode,
}

/// One unit's flattened leaf entries and their resolved rendering metadata.
pub(super) struct UnitOutcome {
    pub(super) unit_index: usize,
    pub(super) entries: Vec<Value>,
    pub(super) presentation: Vec<LeafPresentation>,
}

/// The ADR-016 Amendment 2 aggregate response budget, shared by every unit of
/// one bracketed batch of chains. Every leaf checks [`Self::is_breached`]
/// before it dispatches and calls [`Self::record`] after it produces its
/// final entry, so the total is spent once across the whole request
/// regardless of how many units or leaves are concurrently in flight.
pub(super) struct UnitBudget {
    limit: usize,
    state: std::sync::Mutex<(usize, bool)>,
}

impl UnitBudget {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            state: std::sync::Mutex::new((0, false)),
        }
    }

    /// `true` once the aggregate budget has been exhausted. Checked before
    /// every leaf, including a continuation of an already-active unit, so no
    /// new leaf is admitted anywhere in the request past this point.
    pub(super) fn is_breached(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
    }

    /// Records `entry`'s serialized size against the shared total. An entry
    /// that itself exhausts the budget is still kept as-is; it already ran
    /// and its disposition is real; only the *next* leaf anywhere in the
    /// request is refused.
    pub(super) fn record(&self, entry: &Value) {
        let bytes = serde_json::to_vec(entry)
            .expect("serde_json::Value is always serializable")
            .len();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.0 = guard.0.saturating_add(bytes);
        if guard.0 > self.limit {
            guard.1 = true;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchOrigin {
    Local,
    Daemon,
    DaemonSave,
}

#[derive(Clone, Copy)]
pub(super) struct RunParsedContext<'a> {
    pub(super) enforce_response_budget: bool,
    pub(super) max_batch_concurrency: usize,
    pub(super) from_wire: bool,
    pub(super) identity: Option<&'a khive_runtime::RequestIdentity>,
    pub(super) batch_format: OutputFormat,
    pub(super) format_per_op: Option<&'a [Option<OutputFormat>]>,
    /// The configured read timeout each op is scoped to on its own, from its own start
    /// (ADR-099 Amendment 8, `--serial`); `None` when the request holds one read deadline
    /// for all its ops.
    pub(super) op_read_timeout: Option<std::time::Duration>,
}

impl RunParsedContext<'_> {
    pub(super) fn format_for_op(&self, index: usize) -> OutputFormat {
        self.format_per_op
            .and_then(|formats| formats.get(index))
            .copied()
            .flatten()
            .unwrap_or(self.batch_format)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ParsedDispatchPolicy {
    pub(super) strict_refusals: bool,
    pub(super) max_batch_concurrency: usize,
    /// Each op gets its own read deadline instead of the request one for all of them
    /// (ADR-099 Amendment 8).
    pub(super) read_deadline_per_op: bool,
}

impl ParsedDispatchPolicy {
    pub(super) const fn bounded_parallel(strict_refusals: bool) -> Self {
        Self {
            strict_refusals,
            max_batch_concurrency: MAX_BATCH_CONCURRENCY,
            read_deadline_per_op: false,
        }
    }

    pub(super) const fn serial(strict_refusals: bool) -> Self {
        Self {
            strict_refusals,
            max_batch_concurrency: 1,
            read_deadline_per_op: true,
        }
    }
}

/// Typed failure crossing the dispatch/envelope seam.
///
/// The completed entry retains the human or structured error payload. `reason`
/// is additive machine classification and is absent for ordinary validation,
/// storage, transport, coordinator, and authorization-gate failures.
#[derive(Debug)]
pub(super) struct DispatchFailure {
    entry: Value,
    pub(super) reason: Option<RefusalReason>,
}

impl DispatchFailure {
    pub(super) fn before_dispatch(tool: impl Into<String>, error: Value) -> Self {
        Self::with_disposition(tool, error, DomainDisposition::NotCommitted)
    }

    pub(super) fn committed(tool: impl Into<String>, error: Value) -> Self {
        Self::with_disposition(tool, error, DomainDisposition::Committed)
    }

    pub(super) fn with_disposition(
        tool: impl Into<String>,
        error: Value,
        disposition: DomainDisposition,
    ) -> Self {
        Self {
            entry: failure_entry(tool, error, disposition),
            reason: None,
        }
    }

    pub(super) fn from_dispatch(tool: &str, error: DispatchError) -> Self {
        let (error, disposition) = error.into_parts();
        let reason = match error.refusal_source() {
            RuntimeError::SecretDetected(_) => Some(RefusalReason::GateRefusal),
            RuntimeError::UnknownVerb(_) => Some(RefusalReason::VerbRefused),
            error if error.is_stream_policy_refusal() => Some(RefusalReason::PolicyRefusal),
            _ => None,
        };
        let read_deadline = matches!(
            error.refusal_source(),
            RuntimeError::Storage(khive_storage::StorageError::Timeout { .. })
        )
        .then(khive_storage::request_read_ceiling_passed)
        .flatten();
        let mut entry =
            khive_runtime::failure_entry_parts(khive_runtime::FailureEntrySource::Runtime {
                error,
                boundary: disposition,
            })
            .into_entry(tool);
        if let Some(ceiling) = read_deadline {
            name_read_deadline(&mut entry, ceiling);
        }
        Self { entry, reason }
    }

    /// A request the selector refuses before any registry sees it, shaped as
    /// the registry shapes an `InvalidInput` refusal.
    pub(super) fn invalid_params(tool: &str, message: impl Into<String>) -> Self {
        Self {
            entry: khive_runtime::failure_entry_parts(khive_runtime::FailureEntrySource::Runtime {
                error: RuntimeError::InvalidInput(message.into()),
                boundary: DomainDisposition::NotCommitted,
            })
            .into_entry(tool),
            reason: None,
        }
    }

    pub(super) fn into_entry(mut self) -> Value {
        if let Some(reason) = self.reason {
            self.entry["reason"] = json!(reason.as_str());
        }
        self.entry
    }
}

/// Say in a read timeout's message that its read deadline (the request's, or under
/// `--serial` the op's own) stopped it: its seconds, the setting that sets it (and that a
/// `comm.inbox` wait widened it past the setting, when one did), and that the read named
/// before it was running. The error's kind,
/// code and disposition are left as they are.
fn name_read_deadline(entry: &mut Value, ceiling: khive_storage::PassedReadCeiling) {
    let Some(error) = entry.get_mut("error").and_then(Value::as_object_mut) else {
        return;
    };
    let said = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("timeout")
        .to_owned();
    let khive_storage::PassedReadCeiling { secs, setting_secs } = ceiling;
    let max = khive_storage::request_context::MAX_REQUEST_READ_TIMEOUT_SECS;
    let source = if secs > setting_secs {
        format!(
            "it is the KHIVE_REQUEST_READ_TIMEOUT_SECS setting of {setting_secs} s (1 to {max} s), \
             widened for a comm.inbox wait"
        )
    } else {
        format!("KHIVE_REQUEST_READ_TIMEOUT_SECS sets it, from 1 to {max} s")
    };
    error.insert(
        "message".into(),
        json!(format!(
            "{said}: the read deadline of {secs} s passed while this read was running; \
             {source}"
        )),
    );
    error.insert("read_deadline_secs".into(), json!(secs));
}

/// One constructor for per-op failures. Moving values avoids recursively
/// serializing a canonical result before its depth has been checked.
/// The entry-level disposition comes from the same authoritative argument as
/// the nested error, so callers inspecting `ok` also see the domain outcome.
pub(super) fn failure_entry(
    tool: impl Into<String>,
    error: Value,
    disposition: DomainDisposition,
) -> Value {
    khive_runtime::failure_entry_parts(khive_runtime::FailureEntrySource::Value {
        error,
        disposition,
    })
    .into_entry(tool)
}

pub(super) fn aborted_entry(tool: impl Into<String>, message: Option<String>) -> Value {
    let mut entry = serde_json::Map::new();
    entry.insert("ok".into(), Value::Bool(false));
    entry.insert("tool".into(), Value::String(tool.into()));
    entry.insert("aborted".into(), Value::Bool(true));
    entry.insert(
        "domain_disposition".into(),
        json!(DomainDisposition::NotCommitted.as_str()),
    );
    if let Some(message) = message {
        entry.insert("message".into(), Value::String(message));
    }
    Value::Object(entry)
}

/// Missing/foreign disposition is uncertainty, never permission to replay.
pub(super) fn error_disposition(error: &Value) -> DomainDisposition {
    khive_runtime::failure_error_disposition(error)
}

pub(super) fn error_with_disposition(error: Value, disposition: DomainDisposition) -> Value {
    khive_runtime::failure_entry_parts(khive_runtime::FailureEntrySource::Value {
        error,
        disposition,
    })
    .into_error()
}
