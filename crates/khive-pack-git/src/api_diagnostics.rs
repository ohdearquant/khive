//! The platform's refusal evidence, cleaned before it crosses the transport boundary.

use serde_json::Value;

use super::RemoteError;

const MESSAGE_LIMIT: usize = 1_000;

/// An HTTP refusal's status and bounded, cleaned, credential-redacted platform message.
/// Raw response headers and unselected JSON fields are never retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRefusal {
    status: u16,
    message: Option<String>,
    message_cut: bool,
}

impl ApiRefusal {
    /// Extract only A30's message fields from a complete response body. A credential is supplied
    /// only when this request used one; download hosts receive none.
    pub fn from_response(status: u16, body: &[u8], credential: Option<&str>) -> Self {
        let message = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|value| platform_message(&value))
            .and_then(|message| clean(&message))
            .map(|message| redact_message(message, credential));
        let (message, message_cut) = match message {
            Some(message) => {
                let mut chars = message.chars();
                let kept: String = chars.by_ref().take(MESSAGE_LIMIT).collect();
                (Some(kept), chars.next().is_some())
            }
            None => (None, false),
        };
        Self {
            status,
            message,
            message_cut,
        }
    }

    pub fn status(&self) -> u16 {
        self.status
    }
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
    pub fn message_cut(&self) -> bool {
        self.message_cut
    }
}

/// Diagnostics travel beside the published, Copy `RemoteError`, never inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiFailure {
    Remote(RemoteError),
    Refused(ApiRefusal),
}

impl From<RemoteError> for ApiFailure {
    fn from(error: RemoteError) -> Self {
        Self::Remote(error)
    }
}

impl From<ApiFailure> for RemoteError {
    fn from(failure: ApiFailure) -> Self {
        match failure {
            ApiFailure::Remote(error) => error,
            ApiFailure::Refused(_) => Self::Refused,
        }
    }
}

fn clean(text: &str) -> Option<String> {
    let text: String = text
        .chars()
        .filter_map(|ch| {
            if ch.is_whitespace() {
                Some(' ')
            } else if crate::remote_handlers::hidden(ch) {
                None
            } else {
                Some(ch)
            }
        })
        .collect();
    let text = text
        .split(' ')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn field(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string)
}

fn platform_message(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    let top = field(object.get("message"));
    let errors = object
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            if let Some(text) = entry.as_str() {
                return (!text.trim().is_empty()).then(|| text.to_string());
            }
            let object = entry.as_object()?;
            field(object.get("message")).or_else(|| {
                let fields: Vec<_> = ["resource", "field", "code"]
                    .into_iter()
                    .filter_map(|name| field(object.get(name)))
                    .collect();
                (!fields.is_empty()).then(|| fields.join(" "))
            })
        })
        .collect::<Vec<_>>()
        .join("; ");
    match (top, errors.is_empty()) {
        (Some(top), false) => Some(format!("{top}: {errors}")),
        (Some(top), true) => Some(top),
        (None, false) => Some(errors),
        (None, true) => None,
    }
}

// Exact matches may overlap. Prefix links keep their discovery linear even for a repeated
// credential and repeated input; all offsets remain boundaries in the original UTF-8 text.
fn credential_spans(text: &str, credential: &str, spans: &mut Vec<(usize, usize)>) {
    let pattern = credential.as_bytes();
    if pattern.is_empty() || pattern.len() > text.len() {
        return;
    }
    let mut prefix = vec![0; pattern.len()];
    let mut matched = 0;
    for at in 1..pattern.len() {
        while matched > 0 && pattern[at] != pattern[matched] {
            matched = prefix[matched - 1];
        }
        if pattern[at] == pattern[matched] {
            matched += 1;
        }
        prefix[at] = matched;
    }
    matched = 0;
    for (at, byte) in text.bytes().enumerate() {
        while matched > 0 && byte != pattern[matched] {
            matched = prefix[matched - 1];
        }
        if byte == pattern[matched] {
            matched += 1;
        }
        if matched == pattern.len() {
            let start = at + 1 - pattern.len();
            // Collapse this ordered match stream as it is found, including repeated overlaps.
            if let Some((_, end)) = spans.last_mut().filter(|(_, end)| *end >= start) {
                *end = at + 1;
            } else {
                spans.push((start, at + 1));
            }
            matched = prefix[matched - 1];
        }
    }
}

fn redact_message(text: String, credential: Option<&str>) -> String {
    // Every matcher reads the same cleaned text. Applying one replacement before discovering
    // the other spans could split a larger token, userinfo, or exact credential occurrence.
    let mut spans = Vec::new();
    if let Some(credential) = credential {
        credential_spans(&text, credential, &mut spans);
    }
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let first = rest.chars().next().expect("at is before the end");
        if first.is_ascii_alphanumeric() || first == '_' {
            let len = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            let run = &rest[..len];
            if ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"]
                .iter()
                .any(|prefix| run.starts_with(prefix))
            {
                spans.push((at, at + len));
            }
            at += len;
        } else {
            at += first.len_utf8();
        }
    }
    let mut at = 0;
    while let Some(start) = text[at..].find("://") {
        at += start + 3;
        let rest = &text[at..];
        let end = rest.find(['/', ' ']).unwrap_or(rest.len());
        if let Some(end) = rest[..end].find('@').filter(|end| *end > 0) {
            spans.push((at, at + end));
        }
    }
    spans.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut union: Option<(usize, usize)> = None;
    for (start, end) in spans {
        match union {
            Some((old_start, old_end)) if start <= old_end => {
                union = Some((old_start, old_end.max(end)));
            }
            previous => {
                if let Some((old_start, old_end)) = previous {
                    out.push_str(&text[cursor..old_start]);
                    out.push_str("[redacted]");
                    cursor = old_end;
                }
                union = Some((start, end));
            }
        }
    }
    if let Some((start, end)) = union {
        out.push_str(&text[cursor..start]);
        out.push_str("[redacted]");
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
#[path = "api_diagnostics_tests.rs"]
mod tests;
