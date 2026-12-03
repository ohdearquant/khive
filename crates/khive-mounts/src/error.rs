use khive_runtime::RuntimeError;
use khive_types::{Details, KhiveError};

/// The bound on one frame in either direction, which a request or response
/// over it is refused against rather than shortened.
pub(crate) const MAX_FRAME: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Failure {
    pub class: &'static str,
    pub reason: &'static str,
    pub fatal: bool,
    /// Whether writing the call's request to the server had begun, so the
    /// server may have applied it whatever the reply.
    pub sent: bool,
}

impl Failure {
    pub fn error(reason: &'static str) -> Self {
        Self {
            class: "tool_error",
            reason,
            fatal: false,
            sent: false,
        }
    }
    pub fn malformed() -> Self {
        Self {
            class: "tool_malformed",
            reason: "invalid_response",
            fatal: true,
            sent: false,
        }
    }
    pub fn response_too_large() -> Self {
        Self {
            reason: "response_too_large",
            ..Self::malformed()
        }
    }
    pub fn timeout() -> Self {
        Self {
            class: "tool_timeout",
            reason: "deadline_exceeded",
            fatal: true,
            sent: false,
        }
    }
    pub fn io() -> Self {
        Self {
            class: "tool_error",
            reason: "transport_closed",
            fatal: true,
            sent: false,
        }
    }
    /// The error a caller sees: the class and reason, the mount, whether the
    /// request was sent, and the frame bound for a refusal on size.
    pub fn wire(self, mount: &str) -> RuntimeError {
        let mut pairs = vec![
            ("class", self.class.to_string()),
            ("reason", self.reason.to_string()),
            ("mount", mount.to_string()),
            ("sent", self.sent.to_string()),
        ];
        if matches!(self.reason, "request_too_large" | "response_too_large") {
            pairs.push(("limit_bytes", MAX_FRAME.to_string()));
        }
        KhiveError::unavailable(self.class)
            .with_details(Details::new_owned(pairs))
            .into()
    }
}
