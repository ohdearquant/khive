//! Namespace bindings (ADR-007): the exact actors that may read and write a namespace.
//!
//! A binding names one namespace and two lists of actor ids. In `observe` mode a
//! request a binding would refuse is admitted, and what it would have been refused
//! for is handed to the dispatcher to record on the request's audit row. In
//! `enforce` mode the gate refuses that request whole as `namespace_not_bound`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{classify_operation, ActorRef, GateRequest, OperationAccess};

/// How bindings apply. `observe` admits every request and records the ones a
/// binding would refuse; `enforce` refuses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamespaceBindingMode {
    Observe,
    Enforce,
}

impl NamespaceBindingMode {
    /// The configuration spelling of the mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Enforce => "enforce",
        }
    }
}

/// One configured row: a namespace, named exactly, and the actor ids that may
/// read it and write it. Every actor in `write` is also in `read`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespaceBinding {
    pub namespace: String,
    pub read: Vec<String>,
    pub write: Vec<String>,
}

/// The access a binding governs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingAccess {
    Read,
    Write,
}

impl BindingAccess {
    /// The access as one word: `read` or `write`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// A read or write of a bound namespace by an actor outside the matching list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WouldRefuse {
    /// The caller as one label (`ActorRef::label`).
    pub actor: String,
    pub namespace: String,
    pub access: BindingAccess,
}

/// A record of a bound namespace that an admitted call returned, or wrote by id,
/// for an actor outside the matching list. The request named neither that read
/// nor that write, so the gate could not see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WouldRefuseById {
    pub actor: String,
    pub namespace: String,
    pub access: BindingAccess,
    pub record_id: String,
    /// The argument that named the record, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter: Option<String>,
}

/// A binding table that cannot be served.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum NamespaceBindingError {
    #[error("namespace_bindings has rows and namespace_binding_mode is not set")]
    RowsWithoutMode,
    #[error("namespace_binding_mode is set and namespace_bindings has no rows")]
    ModeWithoutRows,
    #[error("a namespace_bindings row names `local`, which cannot be bound")]
    LocalNamespace,
    #[error("a namespace_bindings row names an empty namespace")]
    EmptyNamespace,
    #[error("two namespace_bindings rows name {0:?}")]
    DuplicateNamespace(String),
    #[error("the namespace_bindings row for {0:?} lists an empty actor id")]
    EmptyActorId(String),
    #[error("the namespace_bindings row for {0:?} lists {1:?} in write and not in read")]
    WriteOutsideRead(String, String),
}

#[derive(Clone, PartialEq, Eq)]
struct Lists {
    read: BTreeSet<String>,
    write: BTreeSet<String>,
}

/// A validated binding table and its mode.
#[derive(Clone, PartialEq, Eq)]
pub struct NamespaceBindings {
    mode: NamespaceBindingMode,
    rows: BTreeMap<String, Lists>,
}

/// Deepest level of a handler result searched for records.
const RESULT_DEPTH_LIMIT: usize = 128;
/// Shortest id prefix an argument may give for a record.
const SHORT_ID_MIN: usize = 8;

impl NamespaceBindings {
    /// Validate a mode and its rows. No mode and no rows is `Ok(None)`: the
    /// deployment has no bindings and the gate behaves as it does without them.
    pub fn new(
        mode: Option<NamespaceBindingMode>,
        rows: Vec<NamespaceBinding>,
    ) -> Result<Option<Self>, NamespaceBindingError> {
        let mode = match (mode, rows.is_empty()) {
            (None, true) => return Ok(None),
            (None, false) => return Err(NamespaceBindingError::RowsWithoutMode),
            (Some(_), true) => return Err(NamespaceBindingError::ModeWithoutRows),
            (Some(mode), false) => mode,
        };
        let mut table = BTreeMap::new();
        for row in rows {
            if row.namespace.is_empty() {
                return Err(NamespaceBindingError::EmptyNamespace);
            }
            if row.namespace == "local" {
                return Err(NamespaceBindingError::LocalNamespace);
            }
            if row.read.iter().chain(&row.write).any(String::is_empty) {
                return Err(NamespaceBindingError::EmptyActorId(row.namespace));
            }
            // A write of a namespace reads it, so a writer must also be a reader.
            if let Some(actor) = row.write.iter().find(|actor| !row.read.contains(actor)) {
                return Err(NamespaceBindingError::WriteOutsideRead(
                    row.namespace,
                    actor.clone(),
                ));
            }
            if table.contains_key(&row.namespace) {
                return Err(NamespaceBindingError::DuplicateNamespace(row.namespace));
            }
            let lists = Lists {
                read: row.read.into_iter().collect(),
                write: row.write.into_iter().collect(),
            };
            table.insert(row.namespace, lists);
        }
        Ok(Some(Self { mode, rows: table }))
    }

    pub fn mode(&self) -> NamespaceBindingMode {
        self.mode
    }

    /// Number of bound namespaces.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Always false for a validated table; present for the `len` convention.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Whether `namespace` is bound and `actor` is outside its list for `access`.
    /// The unattributed caller is never in a list.
    fn refuses(&self, namespace: &str, actor: &ActorRef, access: BindingAccess) -> bool {
        let Some(lists) = self.rows.get(namespace) else {
            return false;
        };
        let list = match access {
            BindingAccess::Read => &lists.read,
            BindingAccess::Write => &lists.write,
        };
        !matches!(actor.binding_id(), Some(id) if list.contains(id))
    }

    /// The reads and the write of bound namespaces that `req` makes outside the
    /// lists. Every namespace of `read_set` is a read; `write_namespace` is a
    /// write only for an operation that writes, so a read-only verb naming a
    /// bound namespace is a read of it and nothing more.
    pub fn would_refuse(&self, req: &GateRequest) -> Vec<WouldRefuse> {
        let entry = |namespace: &str, access| WouldRefuse {
            actor: req.actor.label(),
            namespace: namespace.to_owned(),
            access,
        };
        let reads: BTreeSet<&str> = req.read_set.iter().map(|ns| ns.as_str()).collect();
        let mut out: Vec<WouldRefuse> = reads
            .into_iter()
            .filter(|ns| self.refuses(ns, &req.actor, BindingAccess::Read))
            .map(|ns| entry(ns, BindingAccess::Read))
            .collect();
        if let Some(ns) = req.write_namespace.as_ref().map(|ns| ns.as_str()) {
            if writes(&req.verb) && self.refuses(ns, &req.actor, BindingAccess::Write) {
                out.push(entry(ns, BindingAccess::Write));
            }
        }
        out
    }

    /// The reason `enforce` refuses `req`: `namespace_not_bound`, naming the
    /// actor and each bound namespace it reads or writes outside the matching
    /// list, with the access. `None` in `observe` mode, and when no binding
    /// refuses the request.
    pub fn refusal(&self, req: &GateRequest) -> Option<String> {
        if self.mode != NamespaceBindingMode::Enforce {
            return None;
        }
        let refused = self.would_refuse(req);
        let actor = &refused.first()?.actor;
        let accesses: Vec<String> = refused
            .iter()
            .map(|entry| format!("{} {:?}", entry.access.as_str(), entry.namespace))
            .collect();
        Some(format!(
            "namespace_not_bound: {actor} may not {}",
            accesses.join(", ")
        ))
    }

    /// The records of bound namespaces in an admitted call's result that the
    /// request did not name. A record is any object of `result` carrying a
    /// string `id` and a string `namespace`. A record outside the request's
    /// `read_set` is a read of its namespace. A record named by an argument of
    /// an operation that writes, outside the request's `write_namespace`, is
    /// also a write. A record whose result object omits its namespace is not
    /// seen.
    pub fn would_refuse_by_id(
        &self,
        req: &GateRequest,
        result: &serde_json::Value,
    ) -> Vec<WouldRefuseById> {
        let scoped_reads: BTreeSet<&str> = req.read_set.iter().map(|ns| ns.as_str()).collect();
        let write_namespace = req.write_namespace.as_ref().map(|ns| ns.as_str());
        let writes = writes(&req.verb);
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        visit_records(result, 0, &mut |id, namespace| {
            if !self.rows.contains_key(namespace) {
                return;
            }
            let parameter = parameter_naming(&req.args, id);
            let mut push = |access| {
                if self.refuses(namespace, &req.actor, access)
                    && seen.insert((namespace.to_owned(), id.to_owned(), access))
                {
                    out.push(WouldRefuseById {
                        actor: req.actor.label(),
                        namespace: namespace.to_owned(),
                        access,
                        record_id: id.to_owned(),
                        parameter: parameter.clone(),
                    });
                }
            };
            if writes && parameter.is_some() && write_namespace != Some(namespace) {
                push(BindingAccess::Write);
            }
            if !scoped_reads.contains(namespace) {
                push(BindingAccess::Read);
            }
        });
        out
    }

    /// The bound namespaces a configured default read set puts in reach of an
    /// actor outside their `read` lists: the actor's own id and each entry of
    /// `[actor] visible_namespaces`. With no actor id the caller is unattributed.
    pub fn default_read_set_refusals(
        &self,
        actor_id: Option<&str>,
        visible_namespaces: &[String],
    ) -> Vec<WouldRefuse> {
        let actor = match actor_id {
            Some(id) if !id.is_empty() => ActorRef::new("actor", id),
            _ => ActorRef::anonymous(),
        };
        let set: BTreeSet<&str> = actor_id
            .into_iter()
            .chain(visible_namespaces.iter().map(String::as_str))
            .collect();
        set.into_iter()
            .filter(|ns| self.refuses(ns, &actor, BindingAccess::Read))
            .map(|ns| WouldRefuse {
                actor: actor.label(),
                namespace: ns.to_owned(),
                access: BindingAccess::Read,
            })
            .collect()
    }

    /// Layer the table onto an existing configuration fingerprint.
    pub(crate) fn fingerprint(&self, base: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"khive.namespace-bindings.v1\0");
        hash_field(&mut hasher, base);
        hash_field(&mut hasher, self.mode.as_str());
        hasher.update((self.rows.len() as u64).to_be_bytes());
        for (namespace, lists) in &self.rows {
            hash_field(&mut hasher, namespace);
            for list in [&lists.read, &lists.write] {
                hasher.update((list.len() as u64).to_be_bytes());
                for actor in list {
                    hash_field(&mut hasher, actor);
                }
            }
        }
        format!("sha256:{:x}", hasher.finalize())
    }
}

impl fmt::Debug for NamespaceBindings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NamespaceBindings")
            .field("mode", &self.mode)
            .field("binding_count", &self.rows.len())
            .finish_non_exhaustive()
    }
}

fn hash_field(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}

/// The operations the write test applies to: every operation not reviewed as a
/// read, the same rule `deny_writes_for` uses.
fn writes(verb: &str) -> bool {
    classify_operation(verb) != Some(OperationAccess::Read)
}

fn visit_records(value: &serde_json::Value, depth: usize, visit: &mut impl FnMut(&str, &str)) {
    if depth > RESULT_DEPTH_LIMIT {
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            if let (Some(serde_json::Value::String(id)), Some(serde_json::Value::String(ns))) =
                (map.get("id"), map.get("namespace"))
            {
                visit(id, ns);
            }
            for child in map.values() {
                visit_records(child, depth + 1, visit);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items {
                visit_records(child, depth + 1, visit);
            }
        }
        _ => {}
    }
}

/// The top-level argument whose string value, or one string of whose array
/// value, names `id` in full or by a prefix of at least eight characters.
fn parameter_naming(args: &serde_json::Value, id: &str) -> Option<String> {
    let names = |value: &str| value == id || (value.len() >= SHORT_ID_MIN && id.starts_with(value));
    args.as_object()?.iter().find_map(|(key, value)| {
        let hit = match value {
            serde_json::Value::String(value) => names(value),
            serde_json::Value::Array(items) => {
                items.iter().any(|item| item.as_str().is_some_and(names))
            }
            _ => false,
        };
        hit.then(|| key.clone())
    })
}

#[cfg(test)]
#[path = "bindings_tests.rs"]
mod tests;
