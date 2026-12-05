//! Closed fetch diagnostics. Native text is inspected here and never leaves this module.

use super::RemoteError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchTransportClass {
    Dns,
    Connect,
    Tls,
    Http,
    Auth,
    Timeout,
    Spawn,
    Io,
    Unclassified,
}

impl FetchTransportClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Connect => "connect",
            Self::Tls => "tls",
            Self::Http => "http",
            Self::Auth => "auth",
            Self::Timeout => "timeout",
            Self::Spawn => "spawn",
            Self::Io => "io",
            Self::Unclassified => "unclassified",
        }
    }
}

/// An observed HTTP status is retained independently of its class (401 is auth with 401).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchDiagnostic {
    class: FetchTransportClass,
    http_status: Option<u16>,
}

impl FetchDiagnostic {
    pub fn new(class: FetchTransportClass) -> Self {
        Self {
            class,
            http_status: None,
        }
    }

    pub fn http(status: u16) -> Option<Self> {
        (400..=599).contains(&status).then_some(Self {
            class: if status == 401 {
                FetchTransportClass::Auth
            } else {
                FetchTransportClass::Http
            },
            http_status: Some(status),
        })
    }

    /// Preserve only a separately observed HTTP error status, never a reason phrase or body.
    pub fn with_http_status(self, status: u16) -> Option<Self> {
        (400..=599).contains(&status).then_some(Self {
            http_status: Some(status),
            ..self
        })
    }

    pub fn class(self) -> FetchTransportClass {
        self.class
    }

    pub fn http_status(self) -> Option<u16> {
        self.http_status
    }
}

/// An additive seam; the published exhaustive `RemoteError` stays unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchFailure {
    Remote(RemoteError),
    Transport(FetchDiagnostic),
}

impl From<RemoteError> for FetchFailure {
    fn from(error: RemoteError) -> Self {
        match error {
            RemoteError::Unavailable => {
                Self::Transport(FetchDiagnostic::new(FetchTransportClass::Unclassified))
            }
            other => Self::Remote(other),
        }
    }
}

impl From<FetchFailure> for RemoteError {
    fn from(failure: FetchFailure) -> Self {
        match failure {
            FetchFailure::Remote(error) => error,
            FetchFailure::Transport(_) => Self::Unavailable,
        }
    }
}

pub(super) fn failure(class: FetchTransportClass) -> FetchFailure {
    FetchFailure::Transport(FetchDiagnostic::new(class))
}

/// Recognize native Git/curl cause phrases, never a hostname or a free-standing number.
/// Conflicting causes, conflicting statuses, invalid UTF-8 and unfamiliar text stay unknown.
pub(super) fn classify(stderr: &[u8]) -> FetchDiagnostic {
    use FetchTransportClass as Class;
    let unknown = FetchDiagnostic::new(Class::Unclassified);
    if stderr.len() > 64 * 1024 {
        return unknown;
    }
    let Ok(text) = std::str::from_utf8(stderr) else {
        return unknown;
    };
    let text = text.to_ascii_lowercase();
    let mut causes = Vec::new();
    for (class, phrases) in [
        (
            Class::Dns,
            &["could not resolve host:", "could not resolve proxy:"][..],
        ),
        (
            Class::Connect,
            &["failed to connect to ", "couldn't connect to server"][..],
        ),
        (
            Class::Tls,
            &[
                "ssl certificate problem:",
                "gnutls_handshake() failed:",
                "ssl connect error",
                "server certificate verification failed",
            ][..],
        ),
        (
            Class::Auth,
            &[
                "authentication failed",
                "could not read username for ",
                "could not read password for ",
            ][..],
        ),
    ] {
        if phrases.iter().any(|phrase| text.contains(phrase)) {
            causes.push(class);
        }
    }
    let mut status = None;
    for tail in text.split("the requested url returned error: ").skip(1) {
        let token = tail.split_whitespace().next().unwrap_or_default();
        if token.len() != 3 || !token.bytes().all(|byte| byte.is_ascii_digit()) {
            return unknown;
        }
        let Some(parsed) = token
            .parse::<u16>()
            .ok()
            .filter(|s| (400..=599).contains(s))
        else {
            return unknown;
        };
        if status.is_some_and(|prior| prior != parsed) {
            return unknown;
        }
        status = Some(parsed);
    }
    if let Some(code) = status {
        // A 403 alone says HTTP, not which permission was missing. Independent auth evidence
        // can identify authentication; unrelated/conflicting causes still refuse classification.
        let class = if code == 401 || (code == 403 && causes.contains(&Class::Auth)) {
            Class::Auth
        } else {
            Class::Http
        };
        if !causes.contains(&class) {
            causes.push(class);
        }
    }
    let class = if causes.len() == 1 {
        causes[0]
    } else {
        Class::Unclassified
    };
    FetchDiagnostic {
        class,
        http_status: status,
    }
}

#[cfg(test)]
#[path = "fetch_diagnostics_tests.rs"]
mod tests;
