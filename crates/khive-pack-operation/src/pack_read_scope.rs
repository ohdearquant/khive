//! Which namespaces an operation call reads, and the refusals of a type lookup outside them
//! (ADR-007 declared verbs, ADR-222 section 10).

use serde_json::json;

use khive_runtime::{NamespaceToken, RuntimeError};

use super::{Params, Refusal};

pub(super) fn visible_namespaces_json(token: &NamespaceToken) -> String {
    json!(token.visible_namespace_strs()).to_string()
}

/// An explicitly named operation namespace selects operations there only; definitions still
/// resolve through the token's complete read set. Proposal population deliberately reads all.
pub(super) fn operation_namespaces(token: &NamespaceToken) -> Vec<&str> {
    match token.gate_explicit_namespace() {
        Some(namespace) if token.visible_namespace_strs().contains(&namespace) => vec![namespace],
        Some(_) => Vec::new(),
        None => token.visible_namespace_strs(),
    }
}

/// Where a call selects the operation it reads by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OperationSelection {
    /// The namespace the call names, or its whole read set when it names none.
    Named,
    /// The call's whole read set, whatever namespace it names.
    ReadSet,
}

impl OperationSelection {
    pub(super) fn namespaces(self, token: &NamespaceToken) -> Vec<&str> {
        match self {
            Self::Named => operation_namespaces(token),
            Self::ReadSet => token.visible_namespace_strs(),
        }
    }
}

/// What a call that names a namespace reads, and the way across two namespaces (ADR-222 section
/// 10, ADR-007 declared verbs). Both refusals of an operation type lookup end with it.
const ACROSS_NAMESPACES: &str = "operation.open and operation.resolve read types from the caller's read set, including a named namespace. When a verb accepts type_namespace, use it to select a publisher if the type appears in more than one readable namespace.";

/// Refuses a `type_namespace` the call does not read before anything is read, so the reply says
/// nothing about what that namespace holds.
pub(super) fn check_type_namespace_readable(
    params: &Params,
    token: &NamespaceToken,
    type_namespace: Option<&str>,
) -> Result<(), RuntimeError> {
    let Some(type_namespace) = type_namespace else {
        return Ok(());
    };
    let visible = token.visible_namespace_strs();
    if visible.contains(&type_namespace) {
        return Ok(());
    }
    Err(params.refused(Refusal::new(
        "type_namespace_not_visible",
        format!(
            "{type_namespace} is not a namespace this call reads ({}), so no type is looked up there. {ACROSS_NAMESPACES}",
            visible.join(", ")
        ),
    )))
}

/// An operation type found in none of the namespaces searched. It names only those namespaces,
/// all of which the call reads.
pub(super) fn type_not_found(
    params: &Params,
    token: &NamespaceToken,
    type_id: &str,
    version: Option<i64>,
    type_namespace: Option<&str>,
) -> RuntimeError {
    let searched = match type_namespace {
        Some(type_namespace) => type_namespace.to_owned(),
        None => token.visible_namespace_strs().join(", "),
    };
    let version = version.map(|v| format!(" version {v}")).unwrap_or_default();
    params.refused(Refusal::new(
        "type_not_found",
        format!(
            "no operation type {type_id}{version} is published in {searched}; a type in a namespace this call does not read is not found either. {ACROSS_NAMESPACES}"
        ),
    ))
}
