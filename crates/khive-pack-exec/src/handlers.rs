//! Verb handlers for the exec pack. `run` is the pipeline of ADR-181 with
//! Amendment 1: policy and identity checks first (every refusal writes a
//! receipt and touches no disk), then materialize, sandbox, bound, capture,
//! receipt.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::future::Future;
use std::io::Read;
use std::ops::Bound::{Included, Unbounded};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
#[cfg(unix)]
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

use khive_pack_tool::policy::{
    actor_label, decide_with_receipt, opt_u32 as opt_limit, spend_grant_use, DecisionCaller,
    DecisionInvocation, GrantSpend,
};
use khive_pack_tool::{registry_policy_inputs, RegistryPin};
use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::{micros_to_iso, KhiveRuntime, NamespaceToken, RuntimeError};
use khive_storage::ContentRef;

#[cfg(unix)]
use crate::capture::{drain_until, walk, CaptureRead, CaptureRoot, DrainStop, Drained, Tail};
use crate::changes;
#[cfg(unix)]
use crate::group_child::GroupChild;
use crate::membership::{MembershipWork, SuppliedRefs};
use crate::network;
use crate::process_cleanup::{ProcessCleanup, TreeQuiescence};
use crate::receipts;
use crate::sandbox::{self, check_binary, render_profile_for_tool, Resolved, ToolProfile};
use crate::tree::{self, digest_hex, Change, TreeEntry};

const MAX_RUN_INPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOOL_BINARY_BYTES: u64 = MAX_RUN_INPUT_BYTES;

#[cfg(unix)]
#[path = "staging.rs"]
pub(crate) mod staging;
#[cfg(unix)]
const OUTPUT_CLOSE_GRACE: Duration = Duration::from_millis(250);

#[cfg(test)]
type CaptureBeforeReadHook = (PathBuf, Arc<dyn Fn(&Path) + Send + Sync>);
#[cfg(test)]
static CAPTURE_BEFORE_READ_HOOK: Mutex<Vec<CaptureBeforeReadHook>> = Mutex::new(Vec::new());

// ── parameter helpers ────────────────────────────────────────────────────────

fn opt_str(params: &Value, key: &str) -> Result<Option<String>, RuntimeError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.to_string())),
        Some(other) => Err(RuntimeError::InvalidInput(format!(
            "{key} must be a string; got {}",
            mask_for_redaction_surface(RedactionSurface::GateProbe, &other.to_string())
        ))),
    }
}

fn req_str(params: &Value, key: &str) -> Result<String, RuntimeError> {
    match opt_str(params, key)? {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => Err(RuntimeError::InvalidInput(format!("{key} is required"))),
    }
}

fn opt_str_list(params: &Value, key: &str) -> Result<Option<Vec<String>>, RuntimeError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str().map(str::to_string).ok_or_else(|| {
                    RuntimeError::InvalidInput(format!("{key} must be an array of strings"))
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(RuntimeError::InvalidInput(format!(
            "{key} must be an array of strings"
        ))),
    }
}

// ── tree verbs ───────────────────────────────────────────────────────────────

pub async fn tree_store(rt: &KhiveRuntime, params: Value) -> Result<Value, RuntimeError> {
    let entries = params
        .get("entries")
        .ok_or_else(|| RuntimeError::InvalidInput("entries is required".into()))?;
    let tree_ref = tree::store_from_value(rt, entries).await?;
    Ok(json!({ "tree": tree_ref }))
}

/// One validated edit, held until every sibling has validated too. Content bytes are carried
fn edit_mode(edit: &Value, index: usize) -> Result<Option<u64>, RuntimeError> {
    match edit.get("mode") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let mode = value.as_u64().ok_or_else(|| {
                RuntimeError::InvalidInput(format!("edits[{index}].mode must be an integer"))
            })?;
            // Manifest modes are decimal spellings, not octal permission literals.
            if mode != 644 && mode != 755 && mode != 120000 {
                return Err(RuntimeError::InvalidInput(format!(
                    "edits[{index}].mode must be 644, 755 or 120000, got {mode}"
                )));
            }
            Ok(Some(mode))
        }
    }
}

/// The refusal for an edit under a directory another edit of the same call deletes recursively.
fn under_recursive_delete(dir_index: usize, dir: &str, index: usize, path: &str) -> RuntimeError {
    let (first, second) = (dir_index.min(index), dir_index.max(index));
    RuntimeError::InvalidInput(format!(
        "edits[{first}] and edits[{second}] overlap: edits[{dir_index}] deletes directory {dir:?} recursively and edits[{index}] names {path:?} under it; an edit under a recursively deleted directory is refused"
    ))
}

/// Apply a list of edits to a tree and return the new tree. The tree is an immutable manifest
/// blob, so this mints a new one and never mutates the input; a single-path edit is a list of one.
///
/// The atomicity promised is a property of the RESULT: one call yields exactly one new tree
/// reference or none, and a refusal on any entry leaves the blob store with no new object from
/// the call, including objects for entries that were fine. That is why content bytes are hashed
/// rather than written during validation. `digest_hex` is the same BLAKE3 the blob store keys on,
/// so a content edit's reference is known before the byte is stored, the whole candidate manifest
/// is validated through `tree::parse_entries`, and only a manifest that will parse causes a write.
pub async fn tree_put(rt: &KhiveRuntime, params: Value) -> Result<Value, RuntimeError> {
    let tree_ref = req_str(&params, "tree")?;
    let edits = params
        .get("edits")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            RuntimeError::InvalidInput("edits is required and must be an array".into())
        })?;
    // An empty list refuses rather than returning the input tree. An empty edit is almost always
    // a caller bug, and handing back the input would make a no-op look like work, which is the
    // same failure shape as silently accepting a delete of a path the tree does not hold.
    if edits.is_empty() {
        return Err(RuntimeError::InvalidInput(
            "edits is empty; an empty edit list is refused rather than returning the input tree"
                .into(),
        ));
    }
    // Refused here, before any write (Amendment 4 item 2).
    let limit = changes::changed_limit(&params)?;
    // An edit of a scoped tree is stored with the same scope (ADR-182 Amendment 24, item 3).
    let tree::Tree {
        entries: base,
        scope,
    } = tree::load_tree(rt, &tree_ref).await?;
    let mut entries: BTreeMap<String, (String, u64)> = base
        .iter()
        .map(|entry| {
            (
                entry.path.clone(),
                (entry.content_ref.clone(), u64::from(entry.mode)),
            )
        })
        .collect();

    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    // Directories deleted recursively so far, by the index of the edit that deleted them.
    let mut recursive_dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut pending: Vec<(String, Vec<u8>)> = Vec::new();
    let mut supplied_refs: Vec<String> = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        if !edit.is_object() {
            return Err(RuntimeError::InvalidInput(format!(
                "edits[{index}] must be an object"
            )));
        }
        let path = edit.get("path").and_then(Value::as_str).ok_or_else(|| {
            RuntimeError::InvalidInput(format!("edits[{index}].path is required"))
        })?;
        let path = tree::validate_relative_path(path, &format!("edits[{index}]"))?;
        // Duplicates refuse rather than last-one-wins: these lists are built by generated code and
        // by models, both of which produce duplicates, and last-one-wins makes the caller's second
        // intent vanish where nothing downstream can see that it happened.
        if let Some(first) = seen.get(&path) {
            return Err(RuntimeError::InvalidInput(format!(
                "edits[{first}] and edits[{index}] both name path {path:?}; duplicate paths are refused"
            )));
        }
        seen.insert(path.clone(), index);
        // An edit under a directory that another edit of this call deletes recursively is
        // refused in either order, naming both, as duplicates are: otherwise the result would
        // depend on the order of the list, and one of the two intents would vanish.
        if let Some((dir, dir_index)) = path
            .match_indices('/')
            .map(|(at, _)| &path[..at])
            .find_map(|dir| recursive_dirs.get(dir).map(|at| (dir.to_string(), *at)))
        {
            return Err(under_recursive_delete(dir_index, &dir, index, &path));
        }

        let deleting = match edit.get("delete") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(deleting)) => *deleting,
            Some(_) => {
                return Err(RuntimeError::InvalidInput(format!(
                    "edits[{index}].delete must be a boolean"
                )));
            }
        };
        let recursive = match edit.get("recursive") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(recursive)) => *recursive,
            Some(_) => {
                return Err(RuntimeError::InvalidInput(format!(
                    "edits[{index}].recursive must be a boolean"
                )));
            }
        };
        let reference = opt_str(edit, "ref")?;
        let content = opt_str(edit, "content")?;
        let named = usize::from(deleting)
            + usize::from(reference.is_some())
            + usize::from(content.is_some());
        if named != 1 {
            return Err(RuntimeError::InvalidInput(format!(
                "edits[{index}] names {named} of ref, content and delete; exactly one is required"
            )));
        }
        if recursive && !deleting {
            return Err(RuntimeError::InvalidInput(format!(
                "edits[{index}] sets recursive on an edit that is not a delete; recursive applies only with delete: true"
            )));
        }
        if deleting {
            if edit.get("mode").is_some_and(|mode| !mode.is_null()) {
                return Err(RuntimeError::InvalidInput(format!(
                    "edits[{index}] is a delete and cannot carry a mode"
                )));
            }
            // Matched by path component: `dir/` is the prefix, so `dir2` and `dir.txt` never
            // fall under `dir`.
            let prefix = format!("{path}/");
            if recursive {
                if let Some((under, under_index)) = seen
                    .range::<str, _>((Included(prefix.as_str()), Unbounded))
                    .next()
                    .filter(|(under, _)| under.starts_with(&prefix))
                {
                    return Err(under_recursive_delete(index, &path, *under_index, under));
                }
                if entries.contains_key(&path) {
                    return Err(RuntimeError::InvalidInput(format!(
                        "edits[{index}] deletes {path:?} recursively, but the tree holds {path:?} as a file or link entry, not a directory; delete it without recursive"
                    )));
                }
                // A link under the directory is removed as an entry: a tree stores a link as its
                // target text, so nothing it names is read or touched.
                let doomed: Vec<String> = entries
                    .range::<str, _>((Included(prefix.as_str()), Unbounded))
                    .map(|(entry, _)| entry)
                    .take_while(|entry| entry.starts_with(&prefix))
                    .cloned()
                    .collect();
                if doomed.is_empty() {
                    return Err(RuntimeError::InvalidInput(format!(
                        "edits[{index}] deletes directory {path:?} recursively, but the tree holds no entry under it"
                    )));
                }
                for entry in &doomed {
                    entries.remove(entry);
                }
                recursive_dirs.insert(path, index);
                continue;
            }
            // A delete of a path the tree does not hold refuses rather than succeeding quietly,
            // because a silent no-op is how a caller comes to believe it removed something.
            if entries.remove(&path).is_none() {
                let is_directory = entries
                    .range::<str, _>((Included(prefix.as_str()), Unbounded))
                    .next()
                    .is_some_and(|(entry, _)| entry.starts_with(&prefix));
                if is_directory {
                    return Err(RuntimeError::InvalidInput(format!(
                        "edits[{index}] deletes path {path:?}, which is a directory in the tree; set recursive: true to delete every entry under it"
                    )));
                }
                return Err(RuntimeError::InvalidInput(format!(
                    "edits[{index}] deletes path {path:?}, which the tree does not hold"
                )));
            }
            continue;
        }
        let mode = edit_mode(edit, index)?
            .or_else(|| entries.get(&path).map(|(_, mode)| *mode))
            .unwrap_or(644);
        let content_ref = match (reference, content) {
            (Some(reference), None) => {
                ContentRef::from_hex(&reference).map_err(|e| {
                    RuntimeError::InvalidInput(format!("edits[{index}].ref {reference:?}: {e}"))
                })?;
                supplied_refs.push(reference.clone());
                reference
            }
            (None, Some(content)) => {
                let bytes = content.into_bytes();
                let computed = digest_hex(&bytes);
                pending.push((computed.clone(), bytes));
                computed
            }
            _ => unreachable!("the exactly-one check above admits only these two shapes"),
        };
        entries.insert(path, (content_ref, mode));
    }

    // Validate the whole candidate manifest through the pack's one entry validator, which is what
    // enforces the file-versus-directory rule this verb could otherwise violate by construction.
    let candidate = Value::Array(
        entries
            .iter()
            .map(|(path, (content_ref, mode))| json!({"path": path, "ref": content_ref, "mode": mode}))
            .collect(),
    );
    let next = tree::parse_entries(&candidate)?;
    let supplied = SuppliedRefs::new(&supplied_refs, MembershipWork::for_runtime(rt));
    // A caller-supplied ref that names no object refuses here, still before any write.
    let referenced: Vec<TreeEntry> = next
        .iter()
        .filter(|entry| supplied.contains(&entry.content_ref))
        .cloned()
        .collect();
    tree::verify_blobs(rt, &referenced).await?;

    // Validation is complete, so from here every write is one the whole call has earned.
    let blobs = tree::blob_store(rt)?;
    for (expected, bytes) in pending {
        let stored = blobs.put(bytes).await?;
        debug_assert_eq!(
            stored.as_str(),
            expected,
            "blob store keys on a different digest"
        );
    }
    let next_ref = tree::store_tree(rt, &next, scope.as_deref()).await?;
    let changed: Vec<Value> = tree::diff(&base, &next)
        .iter()
        .map(Change::to_json)
        .collect();
    // No receipt row keeps this list, so the blob is written whenever the list is not empty.
    let changed_ref = changes::store_list(rt, &changed).await?;
    let mut reply = json!({ "tree": next_ref, "base": tree_ref, "entries": next.len() });
    // Present only on a scoped tree, so a whole tree's reply is unchanged.
    if let Some(scope) = &scope {
        reply["scope"] = json!(scope);
    }
    changes::bound_reply(&mut reply, &changed, changed_ref.as_deref(), limit);
    Ok(reply)
}

pub async fn tree_get(rt: &KhiveRuntime, params: Value) -> Result<Value, RuntimeError> {
    let tree_ref = req_str(&params, "tree")?;
    let loaded = tree::load_tree(rt, &tree_ref).await?;
    let mut reply = json!({ "tree": tree_ref, "entries": tree::entries_json(&loaded.entries) });
    if let Some(scope) = &loaded.scope {
        reply["scope"] = json!(scope);
    }
    Ok(reply)
}

pub async fn tree_diff(rt: &KhiveRuntime, params: Value) -> Result<Value, RuntimeError> {
    let base_ref = req_str(&params, "base")?;
    let head_ref = req_str(&params, "head")?;
    let limit = changes::changed_limit(&params)?;
    // A diff reads both trees and writes neither, so a scoped tree compares like a whole one.
    let base = tree::load_tree(rt, &base_ref).await?.entries;
    let head = tree::load_tree(rt, &head_ref).await?.entries;
    let changed: Vec<Value> = tree::diff(&base, &head)
        .iter()
        .map(Change::to_json)
        .collect();
    // The list can be computed again from the two trees, so the blob is written only when the
    // reply cuts the list.
    let cut = changes::prefix(&changed, limit, changes::CHANGED_BYTE_BOUND);
    let changed_ref = if cut.kept < changed.len() {
        changes::store_list(rt, &changed).await?
    } else {
        None
    };
    let mut reply = json!({ "base": base_ref, "head": head_ref });
    changes::bound_reply(&mut reply, &changed, changed_ref.as_deref(), limit);
    Ok(reply)
}

// ── receipts ─────────────────────────────────────────────────────────────────

pub async fn receipt(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let id = req_str(&params, "id")?;
    let limit = changes::changed_limit(&params)?;
    let mut value = receipts::get(rt, token.namespace().as_str(), &id).await?;
    let mut budget = changes::CHANGED_BYTE_BOUND;
    changes::bound_stored(&mut value, limit, &mut budget);
    Ok(value)
}

pub async fn runs(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let actor = req_str(&params, "actor")?;
    let tool = opt_str(&params, "tool")?;
    let session_id = opt_str(&params, "session_id")?;
    let limit = opt_limit(&params, "limit", 20, 500)?;
    let changed_limit = changes::changed_limit(&params)?;
    let mut rows = receipts::list(
        rt,
        token.namespace().as_str(),
        &actor,
        tool.as_deref(),
        session_id.as_deref(),
        limit,
    )
    .await?;
    // One byte bound across the whole reply, spent in the reply's order; changed_limit
    // applies to each row.
    let mut budget = changes::CHANGED_BYTE_BOUND;
    for row in &mut rows {
        changes::bound_stored(row, changed_limit, &mut budget);
    }
    Ok(json!({ "runs": rows, "count": rows.len() }))
}

pub async fn events(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let run_id = opt_str(&params, "run_id")?;
    let limit = opt_limit(&params, "limit", 200, 5000)?;
    let rows = receipts::events(rt, token, run_id.as_deref(), limit).await?;
    Ok(json!({ "events": rows, "count": rows.len() }))
}

pub fn identity(cfg: &Resolved) -> Value {
    let cache_roots = sandbox::current_cache_roots(&cfg.cache_roots);
    let network = network::identity(cfg);
    let roots: Vec<String> = cfg
        .read_roots
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    json!({
        "root": cfg.root.to_string_lossy(),
        "read_roots": roots,
        "read_roots_serialization": "compact JSON array of the sorted canonical read roots; digest = BLAKE3 hex",
        "read_roots_digest": sandbox::read_roots_digest(&cfg.read_roots),
        "cache_roots": cache_roots.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
        "cache_roots_digest": sandbox::cache_roots_digest(&cache_roots),
        "tool_profiles": cfg.tool_profiles.iter().map(sandbox::tool_profile_json).collect::<Vec<_>>(),
        "profile_template_digest": sandbox::template_digest(),
        "profile_template_digest_outbound": sandbox::template_digest_outbound(),
        "system_read_roots": sandbox::SYSTEM_READ_ROOTS,
        "system_root_links": sandbox::SYSTEM_ROOT_LINKS,
        "env_keys": cfg.env_keys,
        "never": cfg.never.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
        "max_output_bytes": cfg.max_output_bytes,
        "timeout_default_s": cfg.timeout_default_s,
        "timeout_max_s": cfg.timeout_max_s,
        "binary_digest_timeout_s": cfg.binary_digest_timeout_s,
        "policy_timeout_s": cfg.policy_timeout_s,
        "keep": cfg.keep,
        "limits": cfg.limits.to_json(),
        "digest": "blake3-hex",
        "network_enabled": network["network_enabled"],
        "network_os_builds": network["network_os_builds"],
        "os_build": network["os_build"],
        "network_os_build_listed": network["network_os_build_listed"],
        "network_loopback_addresses": network["network_loopback_addresses"],
        "network_loopback_measured": network["network_loopback_measured"],
    })
}

// ── run ──────────────────────────────────────────────────────────────────────

/// Everything a receipt carries; serialized once for the row and the wire.
struct Receipt {
    id: String,
    actor: String,
    tool: String,
    argv: Vec<String>,
    tree_in: String,
    tree_out: Option<String>,
    exit_code: Option<i64>,
    exit_signal: Option<i64>,
    limiting_resource: Option<&'static str>,
    // Deadline outcome only; detached descendants can outlive the run (ADR-181 Amendment 11).
    timed_out: bool,
    process_cleanup: ProcessCleanup,
    tree_quiescence: TreeQuiescence,
    denied: bool,
    success: bool,
    reason: Option<String>,
    refusal_code: &'static str,
    refusal_detail: Value,
    decision: Option<Value>,
    stdout_ref: Option<String>,
    stderr_ref: Option<String>,
    effective_max_output_bytes: u64,
    stdout_produced: u64,
    stderr_produced: u64,
    stdout_retained: u64,
    stderr_retained: u64,
    stdout_capture: &'static str,
    stderr_capture: &'static str,
    // "none" before capture runs, then "complete", "failed", or "degraded"
    // when the run directory no longer resolves to the pinned descriptor.
    tree_capture: &'static str,
    tree_capture_detail: Option<String>,
    changed: Vec<Change>,
    undeclared: Vec<String>,
    skipped: Vec<String>,
    cwd: String,
    env_keys: Vec<String>,
    // Caller keys whose value did not reach the child as given: not
    // allow-listed, or HOME or TMPDIR, which the server always replaces.
    env_dropped: Vec<String>,
    session_id: Option<String>,
    seq: Option<i64>,
    sandbox: Option<Value>,
    profile_ref: Option<String>,
    limits: Value,
    pids: Option<Value>,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    // Set after materialization to the canonical root used for the run.
    // A pre-existing UUID root is not ours to delete.
    #[cfg(unix)]
    owned_run_dir: Option<PathBuf>,
}

impl Receipt {
    fn to_json(&self) -> Value {
        let mut value = json!({
            "id": self.id,
            "actor": self.actor,
            "tool": self.tool,
            "argv": self.argv,
            "tree_in": self.tree_in,
            "tree_out": self.tree_out,
            "exit_code": self.exit_code,
            "exit_signal": self.exit_signal,
            "limiting_resource": self.limiting_resource,
            "timed_out": self.timed_out,
            "process_cleanup": self.process_cleanup,
            "tree_quiescence": self.tree_quiescence,
            "denied": self.denied,
            "success": self.success,
            "reason": self.reason,
            "decision": self.decision,
            "stdout_ref": self.stdout_ref,
            "stderr_ref": self.stderr_ref,
            "effective_max_output_bytes": self.effective_max_output_bytes,
            "stdout_produced_bytes": self.stdout_produced,
            "stderr_produced_bytes": self.stderr_produced,
            "stdout_retained_bytes": self.stdout_retained,
            "stderr_retained_bytes": self.stderr_retained,
            "stdout_capture": self.stdout_capture,
            "stderr_capture": self.stderr_capture,
            "tree_capture": self.tree_capture,
            "tree_capture_detail": self.tree_capture_detail,
            "changed": self.changed.iter().map(Change::to_json).collect::<Vec<_>>(),
            "undeclared_changes": self.undeclared,
            "skipped": self.skipped,
            "cwd": self.cwd,
            "env_keys": self.env_keys,
            "session_id": self.session_id,
            "seq": self.seq,
            "sandbox": self.sandbox,
            "profile_ref": self.profile_ref,
            "limits": self.limits,
            "pids": self.pids,
            "started_at": self.started_at.map(micros_to_iso),
            "finished_at": self.finished_at.map(micros_to_iso),
            "duration_ms": match (self.started_at, self.finished_at) {
                (Some(s), Some(f)) => Some((f - s) / 1000),
                _ => None,
            },
        });
        // Set outside the literal above: one more key there passes the macro's
        // recursion limit.
        value["env_dropped"] = json!(self.env_dropped);
        if self.refusal_code != "exec_refused" {
            value["refusal"] = json!({
                "code": self.refusal_code,
                "detail": self.refusal_detail,
            });
        }
        value
    }
}

fn append_failure_reason(receipt: &mut Receipt, detail: String) {
    receipt.success = false;
    receipt.reason = Some(match receipt.reason.take() {
        Some(existing) => format!("{existing}; {detail}"),
        None => detail,
    });
}

/// Parsed and validated run request, before any policy decision.
struct Request {
    tree_in: String,
    tool: String,
    args: Vec<String>,
    actor: String,
    cwd: String,
    env: BTreeMap<String, String>,
    timeout: Duration,
    session_id: Option<String>,
    declared: Option<Vec<String>>,
    changed_limit: usize,
}

fn parse_request(params: &Value, cfg: &Resolved) -> Result<Request, RuntimeError> {
    let tree_in = req_str(params, "tree")?;
    let tool = req_str(params, "tool")?;
    let actor = req_str(params, "actor")?;
    let args = opt_str_list(params, "args")?.unwrap_or_default();
    let cwd = opt_str(params, "cwd")?.unwrap_or_else(|| ".".into());
    let env = match params.get("env") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                let value = v.as_str().ok_or_else(|| {
                    RuntimeError::InvalidInput(format!("env[{k:?}] must be a string"))
                })?;
                out.insert(k.clone(), value.to_string());
            }
            out
        }
        Some(_) => return Err(RuntimeError::InvalidInput("env must be an object".into())),
    };
    let timeout_s = match params.get("timeout_s") {
        None | Some(Value::Null) => cfg.timeout_default_s,
        Some(v) => v.as_f64().filter(|t| *t > 0.0).ok_or_else(|| {
            RuntimeError::InvalidInput("timeout_s must be a positive number".into())
        })?,
    };
    if timeout_s > cfg.timeout_max_s {
        return Err(RuntimeError::InvalidInput(format!(
            "timeout_s {timeout_s} exceeds the configured ceiling {}",
            cfg.timeout_max_s
        )));
    }
    let timeout = Duration::try_from_secs_f64(timeout_s)
        .ok()
        .filter(|duration| !duration.is_zero() && Instant::now().checked_add(*duration).is_some())
        .ok_or_else(|| {
            RuntimeError::InvalidInput(
                "timeout_s must be positive, finite, and representable as a deadline".into(),
            )
        })?;
    let session_id = opt_str(params, "session_id")?.filter(|s| !s.is_empty());
    let declared = opt_str_list(params, "declared_write_paths")?;
    if let Some(list) = &declared {
        for p in list {
            tree::validate_relative_path(p, "declared_write_paths")?;
        }
    }
    let changed_limit = changes::changed_limit(params)?;
    Ok(Request {
        tree_in,
        tool,
        args,
        actor,
        cwd,
        env,
        timeout,
        session_id,
        declared,
        changed_limit,
    })
}

fn tool_binary(entity: &khive_storage::Entity) -> Result<String, RuntimeError> {
    let props = entity.properties.clone().unwrap_or(Value::Null);
    if entity.entity_type.as_deref() != Some("tool") {
        return Err(RuntimeError::InvalidInput(format!(
            "registry object {:?} is a {}, not a tool",
            entity.name,
            entity.entity_type.as_deref().unwrap_or("unknown kind")
        )));
    }
    let source = props
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match source.strip_prefix("exec:") {
        Some(path) if path.starts_with('/') => Ok(path.to_string()),
        _ => Err(RuntimeError::InvalidInput(format!(
            "tool {:?} has source {source:?}; exec.run needs source exec:<absolute path>",
            entity.name
        ))),
    }
}

#[derive(Clone, Copy)]
struct BinaryDigestBudget {
    started: Instant,
    timeout: Duration,
    max_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinaryDigestErrorKind {
    Read,
    ByteLimit,
    TimeLimit,
    Worker,
}

impl BinaryDigestErrorKind {
    fn code(self) -> &'static str {
        match self {
            Self::Read => "binary_digest_read",
            Self::ByteLimit => "binary_digest_byte_limit",
            Self::TimeLimit => "binary_digest_time_limit",
            Self::Worker => "binary_digest_worker",
        }
    }
}

#[derive(Default)]
struct BinaryDigestProgress {
    bytes_read: AtomicU64,
    path_class: Mutex<Option<&'static str>>,
}

#[derive(Debug)]
struct BinaryDigestError {
    kind: BinaryDigestErrorKind,
    elapsed_ms: u64,
    bytes_read: u64,
    byte_cap: u64,
    time_cap_ms: u64,
    path_class: Option<&'static str>,
    cause: Option<String>,
}

impl BinaryDigestError {
    fn new(
        kind: BinaryDigestErrorKind,
        budget: BinaryDigestBudget,
        progress: &BinaryDigestProgress,
        cause: Option<String>,
    ) -> Self {
        Self {
            kind,
            elapsed_ms: u64::try_from(budget.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            bytes_read: progress.bytes_read.load(Ordering::Relaxed),
            byte_cap: budget.max_bytes,
            time_cap_ms: u64::try_from(budget.timeout.as_millis()).unwrap_or(u64::MAX),
            path_class: *progress.path_class.lock().unwrap(),
            cause,
        }
    }

    fn detail(&self) -> Value {
        json!({
            "elapsed_ms": self.elapsed_ms,
            "bytes_read": self.bytes_read,
            "byte_cap": self.byte_cap,
            "time_cap_ms": self.time_cap_ms,
            "path_class": self.path_class,
            "cause": self.cause,
        })
    }
}

impl std::fmt::Display for BinaryDigestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            BinaryDigestErrorKind::Read | BinaryDigestErrorKind::Worker => write!(
                f,
                "{}: {}",
                self.kind.code(),
                self.cause
                    .as_deref()
                    .unwrap_or("registered tool could not be read")
            ),
            BinaryDigestErrorKind::ByteLimit => write!(
                f,
                "{}: registered tool exceeds {} bytes",
                self.kind.code(),
                self.byte_cap
            ),
            BinaryDigestErrorKind::TimeLimit => write!(
                f,
                "{}: registered tool digest exceeded {} ms",
                self.kind.code(),
                self.time_cap_ms
            ),
        }
    }
}

/// Counters of digest reads, one per registered path a test watches. A list,
/// so tests that run at once each keep their own.
#[cfg(test)]
type HashProbe = (PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>);

#[cfg(test)]
static HASH_PROBE: std::sync::Mutex<Vec<HashProbe>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
type DigestStall = (
    PathBuf,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<(Mutex<bool>, std::sync::Condvar)>,
);

#[cfg(test)]
static DIGEST_STALL: Mutex<Option<DigestStall>> = Mutex::new(None);

#[cfg(test)]
struct TestStalledReader<R> {
    inner: R,
    path: PathBuf,
}

#[cfg(test)]
impl<R: Read> Read for TestStalledReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let stall = DIGEST_STALL.lock().unwrap().clone();
        if let Some((target, entered, release)) = stall {
            if target == self.path {
                entered.store(true, Ordering::SeqCst);
                let (lock, signal) = &*release;
                let held = lock.lock().unwrap();
                let _held = signal
                    .wait_timeout_while(held, Duration::from_secs(4), |released| !*released)
                    .unwrap();
            }
        }
        self.inner.read(buffer)
    }
}

fn hash_tool_binary(
    path: &Path,
    budget: BinaryDigestBudget,
    progress: &BinaryDigestProgress,
) -> Result<String, BinaryDigestError> {
    #[cfg(test)]
    for (target, count) in HASH_PROBE.lock().unwrap().iter() {
        if target == path {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let failure = |kind, cause| BinaryDigestError::new(kind, budget, progress, cause);
    if budget.started.elapsed() >= budget.timeout {
        return Err(failure(BinaryDigestErrorKind::TimeLimit, None));
    }
    #[cfg(unix)]
    let file = khive_fs::opened_file::open_readonly_file_nofollow(path)
        .map_err(|error| failure(BinaryDigestErrorKind::Read, Some(error.to_string())))?;
    #[cfg(not(unix))]
    let file = std::fs::File::open(path)
        .map_err(|error| failure(BinaryDigestErrorKind::Read, Some(error.to_string())))?;
    let metadata = file
        .metadata()
        .map_err(|error| failure(BinaryDigestErrorKind::Read, Some(error.to_string())))?;
    let class = if metadata.is_file() {
        "regular_file"
    } else if metadata.is_dir() {
        "directory"
    } else if metadata.file_type().is_symlink() {
        "symlink"
    } else {
        "other"
    };
    *progress.path_class.lock().unwrap() = Some(class);
    if !metadata.is_file() {
        return Err(failure(
            BinaryDigestErrorKind::Read,
            Some("registered tool is not a regular file".into()),
        ));
    }
    #[cfg(test)]
    {
        let mut reader = TestStalledReader {
            inner: file,
            path: path.to_path_buf(),
        };
        hash_tool_binary_reader(&mut reader, budget, progress)
    }
    #[cfg(not(test))]
    {
        let mut file = file;
        hash_tool_binary_reader(&mut file, budget, progress)
    }
}

fn hash_tool_binary_reader(
    reader: &mut impl Read,
    budget: BinaryDigestBudget,
    progress: &BinaryDigestProgress,
) -> Result<String, BinaryDigestError> {
    let failure = |kind, cause| BinaryDigestError::new(kind, budget, progress, cause);
    let mut hasher = blake3::Hasher::new();
    let mut chunk = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        if budget.started.elapsed() >= budget.timeout {
            return Err(failure(BinaryDigestErrorKind::TimeLimit, None));
        }
        let remaining = budget.max_bytes.saturating_sub(total).saturating_add(1);
        let read_len = chunk
            .len()
            .min(usize::try_from(remaining).unwrap_or(chunk.len()));
        let read = reader
            .read(&mut chunk[..read_len])
            .map_err(|error| failure(BinaryDigestErrorKind::Read, Some(error.to_string())))?;
        total += read as u64;
        progress.bytes_read.store(total, Ordering::Relaxed);
        if budget.started.elapsed() >= budget.timeout {
            return Err(failure(BinaryDigestErrorKind::TimeLimit, None));
        }
        if read == 0 {
            break;
        }
        if total > budget.max_bytes {
            return Err(failure(BinaryDigestErrorKind::ByteLimit, None));
        }
        hasher.update(&chunk[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn refusal_error(reason: &str, receipt: &Receipt) -> RuntimeError {
    let mut detail = receipt
        .refusal_detail
        .as_object()
        .cloned()
        .unwrap_or_default();
    detail.insert(
        "effective_max_output_bytes".into(),
        json!(receipt.effective_max_output_bytes),
    );
    detail.insert("process_cleanup".into(), json!(receipt.process_cleanup));
    detail.insert("tree_quiescence".into(), json!(receipt.tree_quiescence));
    RuntimeError::RefusedWithReceipt(Box::new(khive_runtime::ReceiptRefusal {
        code: receipt.refusal_code,
        // Unchanged wording: the id stays inside the sentence for readers that
        // already parse it, and rides beside it as `receipt_id` for readers that
        // should not have to. `reason` and the resolved cap ride the same way,
        // so the envelope carries what the denied receipt records.
        message: format!("exec.run refused: {reason} (receipt_id={})", receipt.id),
        receipt_id: receipt.id.clone(),
        reason: reason.to_string(),
        detail: Value::Object(detail),
    }))
}

pub async fn run(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    cfg: &Resolved,
    params: Value,
) -> Result<Value, RuntimeError> {
    let ns = token.namespace().as_str().to_string();
    let id = Uuid::new_v4().to_string();
    // Parse failures before the actor is known cannot be attributed; they
    // are plain invalid input, not refusals.
    let req = parse_request(&params, cfg)?;
    let mut receipt = Receipt {
        id: id.clone(),
        actor: req.actor.clone(),
        tool: req.tool.clone(),
        argv: vec![],
        tree_in: req.tree_in.clone(),
        tree_out: None,
        exit_code: None,
        exit_signal: None,
        limiting_resource: None,
        timed_out: false,
        process_cleanup: ProcessCleanup::seatbelt_unobserved(),
        tree_quiescence: TreeQuiescence::Unverified,
        denied: false,
        success: false,
        reason: None,
        refusal_code: "exec_refused",
        refusal_detail: Value::Null,
        decision: None,
        stdout_ref: None,
        stderr_ref: None,
        effective_max_output_bytes: cfg.max_output_bytes,
        stdout_produced: 0,
        stderr_produced: 0,
        stdout_retained: 0,
        stderr_retained: 0,
        stdout_capture: "none",
        stderr_capture: "none",
        tree_capture: "none",
        tree_capture_detail: None,
        changed: vec![],
        undeclared: vec![],
        skipped: vec![],
        cwd: req.cwd.clone(),
        env_keys: vec![],
        env_dropped: vec![],
        session_id: req.session_id.clone(),
        seq: None,
        sandbox: None,
        profile_ref: None,
        limits: json!({ "requested": cfg.limits.to_json(), "enforced": Value::Null }),
        pids: None,
        started_at: None,
        finished_at: None,
        #[cfg(unix)]
        owned_run_dir: None,
    };

    match preflight(rt, token, cfg, &req, &mut receipt).await {
        Ok(ready) => {
            if let Err(error) = execute(rt, token, cfg, &req, ready, &mut receipt).await {
                // Hydration, profile/blob writes and spawn can fail after
                // policy allowed the call. They still need a durable receipt.
                receipt.success = false;
                receipt.tree_out = None;
                receipt.changed.clear();
                receipt.undeclared.clear();
                // Unconfigured is a wire error category whose Display suffix
                // ("is not set") is misleading for filesystem failures.
                let detail = match error {
                    RuntimeError::Unconfigured(detail) => detail,
                    other => other.to_string(),
                };
                append_failure_reason(&mut receipt, detail);
                receipt.finished_at.get_or_insert_with(receipts::now_micros);
                #[cfg(unix)]
                if let Some(run_dir) = receipt.owned_run_dir.clone() {
                    let profile_path = run_dir.with_extension("sb");
                    finish_cleanup(&mut receipt, &run_dir, &profile_path, false);
                }
            }
            // The full list goes to a blob before the row is written, so the row can name it and
            // exec.receipt and exec.runs read the reference without writing. A failed write
            // fails the run, as a failed output capture does: the receipt still lands, with the
            // full list, and says why.
            let full: Vec<Value> = receipt.changed.iter().map(Change::to_json).collect();
            let changed_ref = match changes::store_list(rt, &full).await {
                Ok(changed_ref) => changed_ref,
                Err(error) => {
                    append_failure_reason(
                        &mut receipt,
                        format!("the change list could not be written to the blob store: {error}"),
                    );
                    None
                }
            };
            let mut value = receipt.to_json();
            value["changed_count"] = json!(full.len());
            value["changed_ref"] = json!(changed_ref);
            let seq = receipts::insert(rt, &ns, &value).await?;
            value["seq"] = seq.map_or(Value::Null, Value::from);
            // The reply carries the list twice, at the top level and inside the receipt, and
            // both are the same bounded list with the same three fields.
            changes::bound_reply(&mut value, &full, changed_ref.as_deref(), req.changed_limit);
            let mut reply = json!({});
            for key in [
                "changed",
                "changed_count",
                "changed_truncated",
                "changed_ref",
            ] {
                reply[key] = value[key].clone();
            }
            reply["receipt"] = value;
            Ok(reply)
        }
        Err(reason) => {
            receipt.denied = true;
            receipt.success = false;
            receipt.reason = Some(reason.clone());
            let mut value = receipt.to_json();
            value["changed_count"] = json!(0);
            value["changed_ref"] = Value::Null;
            receipts::insert(rt, &ns, &value).await?;
            Err(refusal_error(&reason, &receipt))
        }
    }
}

/// What preflight hands to execution once every refusal rule passed.
struct Ready {
    binary_digest: String,
    registered: String,
    registry_id: Uuid,
    /// The operator's additions for this tool, when the run earned them.
    tool_profile: Option<ToolProfile>,
    entries: Vec<TreeEntry>,
    /// The input tree's scope, which `tree_out` keeps (ADR-182 Amendment 24, item 3).
    scope: Option<Vec<String>>,
    input_sizes: BTreeMap<String, u64>,
    /// Whether the registry row carries `network` (ADR-181 Amendment 13
    /// Decision item 6).
    network_declared: bool,
    /// Whether every condition of Amendment 14 item 5 held and the staged
    /// executable matched its digest: the decision the profile renders.
    network_honoured: bool,
    /// What an honoured networked run executes: its staged copy, or its
    /// registered path on the root snapshot. `None` for every other run, which
    /// executes the registered path. The staging directory goes when this is
    /// dropped, on every return.
    #[cfg(unix)]
    executable: Option<staging::Executable>,
}

fn checked_input_total(total: u64, next: u64, ceiling: u64) -> Result<u64, String> {
    total
        .checked_add(next)
        .filter(|sum| *sum <= ceiling)
        .ok_or_else(|| format!("input tree exceeds {ceiling} bytes"))
}

async fn preflight_input_sizes(
    rt: &KhiveRuntime,
    entries: &[TreeEntry],
) -> Result<BTreeMap<String, u64>, String> {
    let store = tree::blob_store(rt).map_err(|error| error.to_string())?;
    let mut sizes = BTreeMap::new();
    let mut total = 0_u64;
    for entry in entries {
        let size = if let Some(size) = sizes.get(&entry.content_ref) {
            *size
        } else {
            let reference = ContentRef::from_hex(&entry.content_ref)
                .map_err(|error| format!("entry {:?} ref: {error}", entry.path))?;
            let size = store
                .size(&reference)
                .await
                .map_err(|error| format!("input blob {}: {error}", entry.content_ref))?
                .ok_or_else(|| format!("entry {:?} references a missing blob", entry.path))?;
            if size > khive_storage::MAX_BLOB_WHOLE_BYTES {
                return Err(format!(
                    "entry {:?} exceeds the per-blob hydration limit",
                    entry.path
                ));
            }
            sizes.insert(entry.content_ref.clone(), size);
            size
        };
        // Count materialized entries, not just distinct references: two
        // paths sharing a blob still occupy bytes twice in the run tree.
        total = checked_input_total(total, size, MAX_RUN_INPUT_BYTES)?;
    }
    Ok(sizes)
}

fn preflight_registry_pin(entity: &khive_storage::Entity) -> Result<RegistryPin, RuntimeError> {
    let bytes =
        khive_types::canonical_json_bytes(&registry_policy_inputs(entity)).map_err(|error| {
            RuntimeError::Internal(format!("tool definition serialization: {error}"))
        })?;
    Ok(RegistryPin::from_canonical_bytes(entity.id, bytes))
}

async fn preflight_policy(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    actor: &str,
    entity: &khive_storage::Entity,
) -> Result<khive_pack_tool::policy::Decision, RuntimeError> {
    // Bind authorization to the same snapshot that supplied the executable.
    let pin = preflight_registry_pin(entity)?;
    let side_effect = entity
        .properties
        .as_ref()
        .and_then(|properties| properties.get("side_effect"))
        .and_then(Value::as_str);
    decide_with_receipt(
        rt,
        DecisionInvocation {
            token,
            actor,
            tool: &entity.name,
            registered: true,
            caller: DecisionCaller::ExecRun,
            // exec.run's argument vector is not bound, so a grant bound to
            // one call's arguments never admits a run (ADR-180 Amendment 14
            // item 3).
            args_digest: None,
        },
        side_effect,
        Some(&pin),
    )
    .await
}

/// The policy decision for this run, waited for at most `policy_timeout_s`.
///
/// A decision that has not arrived by then is dropped, and the run is refused
/// with `policy_time_limit`, the elapsed time and the cap. The wait ends when
/// the decision next yields, which it does while it waits for the store's
/// writer or a reader slot. The run reads nothing after the refusal and
/// spends no grant use. A decision event already handed to the store can
/// still be recorded after the refusal; it records a decision, and this run's
/// receipt records the refusal.
async fn bounded_policy(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    cfg: &Resolved,
    receipt: &mut Receipt,
    caller: &str,
    entity: &khive_storage::Entity,
) -> Result<khive_pack_tool::policy::Decision, String> {
    let maximum = khive_runtime::engine_config::MAX_EXEC_POLICY_TIMEOUT_S;
    if !(1..=maximum).contains(&cfg.policy_timeout_s) {
        return Err(format!(
            "policy_timeout_s is outside the configured 1..={maximum} second range"
        ));
    }
    let cap = Duration::from_secs(cfg.policy_timeout_s);
    let started = Instant::now();
    match tokio::time::timeout(cap, preflight_policy(rt, token, caller, entity)).await {
        Ok(decision) => decision.map_err(|e| format!("policy evaluation failed: {e}")),
        Err(_) => {
            receipt.refusal_code = "policy_time_limit";
            receipt.refusal_detail = json!({
                "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "time_cap_ms": u64::try_from(cap.as_millis()).unwrap_or(u64::MAX),
            });
            Err(format!(
                "policy evaluation did not finish within policy_timeout_s ({} s)",
                cfg.policy_timeout_s
            ))
        }
    }
}

/// Every rule that refuses before the disk is touched. `Err(reason)` is the
/// refusal reason; the receipt is filled with whatever was decided so far.
async fn preflight(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    cfg: &Resolved,
    req: &Request,
    receipt: &mut Receipt,
) -> Result<Ready, String> {
    // Identity: the actor parameter must be the authenticated caller, for
    // every token. An anonymous token may name only itself, by its label or
    // by its bare id, and everything after this point is decided under its
    // label, never under the string the request carried.
    let caller = actor_label(token);
    let names_itself =
        req.actor == caller || (token.actor().is_anonymous() && req.actor == token.actor().id);
    if !names_itself {
        return Err(format!(
            "actor {:?} does not match the authenticated caller {caller:?}",
            req.actor
        ));
    }
    // Registration.
    let entity = khive_pack_tool::resolve_registered(rt, token, &req.tool)
        .await
        .map_err(|e| format!("tool {:?} is not registered: {e}", req.tool))?;
    let registered = tool_binary(&entity).map_err(|e| e.to_string())?;
    // Binary identity (Amendment 1 item 8) before policy: a forbidden binary
    // is refused whatever the policy says.
    let binary = check_binary(&registered, &cfg.never).map_err(|e| e.to_string())?;
    receipt.argv = std::iter::once(registered.clone())
        .chain(req.args.iter().cloned())
        .collect();
    // Policy, under its own bound.
    let decision = bounded_policy(rt, token, cfg, receipt, &caller, &entity).await?;
    let decision_json = json!({
        "decision": decision.decision,
        "source": decision.source,
        "id": decision.grant_id.clone().or(decision.policy_id.clone()),
    });
    receipt.decision = Some(decision_json);
    if decision.decision != "allow" {
        return Err(format!(
            "tool.check({:?}, {:?}) = {} from {}",
            caller, entity.name, decision.decision, decision.source
        ));
    }
    // A row that declares network runs only when every condition of
    // ADR-181 Amendment 14 item 5 holds. They are read here, after the policy
    // refusal and before the binary is read, so a denied or asked run reads
    // none of them.
    let networked = network::declared(entity.properties.as_ref());
    if networked {
        network::check(
            cfg,
            entity.properties.as_ref(),
            &decision.source,
            token.actor().is_anonymous(),
        )?;
    }
    let tool_profile = honoured_tool_profile(
        cfg,
        &entity.name,
        &decision.source,
        token.actor().is_anonymous(),
    )?;
    let maximum_digest_timeout = khive_runtime::engine_config::MAX_EXEC_BINARY_DIGEST_TIMEOUT_S;
    if !(1..=maximum_digest_timeout).contains(&cfg.binary_digest_timeout_s) {
        return Err(format!(
            "binary_digest_timeout_s is outside the configured 1..={maximum_digest_timeout} second range"
        ));
    }
    // A networked run executes its staged copy, whose digest is the binary
    // digest (ADR-181 Amendment 14 item 1). Its staging directory goes with
    // `executable` on every later return, a refusal below included.
    #[cfg(unix)]
    let executable = if networked {
        Some(networked_executable(cfg, receipt, &registered, &binary, &entity).await?)
    } else {
        None
    };
    #[cfg(not(unix))]
    if networked {
        return Err(format!(
            "{} this host cannot stage the executable of a networked run",
            network::UNHONOURED
        ));
    }
    #[cfg(unix)]
    let staged_digest = executable
        .as_ref()
        .map(|executable| executable.digest.clone());
    #[cfg(not(unix))]
    let staged_digest: Option<String> = None;
    let binary_digest = match staged_digest {
        Some(digest) => digest,
        None => registered_binary_digest(cfg, receipt, binary).await?,
    };
    // Tree and cwd.
    let tree::Tree { entries, scope } = tree::load_tree(rt, &req.tree_in)
        .await
        .map_err(|e| format!("tree: {e}"))?;
    let input_sizes = preflight_input_sizes(rt, &entries).await?;
    let cwd = tree::resolve_cwd(rt, &entries, &req.cwd)
        .await
        .map_err(|e| e.to_string())?;
    receipt.cwd = cwd;
    // Sandbox backend, last: every more specific refusal above still wins, and
    // a host with no backend refuses here, naming the platform, instead of
    // materializing a tree that could only ever fail at spawn.
    sandbox::check_backend(sandbox::SANDBOX_EXEC)?;
    // A counted grant's use is spent after every pre-launch check has passed,
    // so a run refused by those checks spends none. A failure after this point
    // and before the child starts (materialization, the run's directories and
    // profile, spawn) does not give it back, and neither does a run that starts
    // and then fails (ADR-180 Amendment 9 item 7).
    if let (Some(_), Some(grant_id)) = (decision.uses_left, decision.grant_id.as_deref()) {
        let pin = preflight_registry_pin(&entity)
            .map_err(|e| format!("policy evaluation failed: {e}"))?;
        let spend = spend_grant_use(
            rt,
            token.namespace().as_str(),
            grant_id,
            &caller,
            &entity.name,
            Some(&pin),
            None,
        )
        .await
        .map_err(|e| format!("spending a use of grant {grant_id} failed: {e}"))?;
        match spend {
            GrantSpend::Consumed { uses_left } => {
                if let Some(decision) = receipt.decision.as_mut() {
                    decision["uses_left"] = json!(uses_left);
                }
            }
            GrantSpend::Uncounted => {}
            GrantSpend::NotLive => {
                receipt.refusal_code = "grant_spent";
                receipt.refusal_detail = json!({ "grant_id": grant_id });
                return Err(format!(
                    "grant {grant_id} no longer allows {:?}: its uses are spent, or it was revoked or expired after the decision",
                    entity.name
                ));
            }
        }
    }
    Ok(Ready {
        binary_digest,
        registered,
        registry_id: entity.id,
        tool_profile,
        entries,
        scope,
        input_sizes,
        network_declared: networked,
        // Every condition held and the executable matched: a declaration
        // that would not be honoured was refused above.
        network_honoured: networked,
        #[cfg(unix)]
        executable,
    })
}

/// The digest of a registered binary run by path, read under the Amendment
/// 10 budget (a run without network).
async fn registered_binary_digest(
    cfg: &Resolved,
    receipt: &mut Receipt,
    binary: PathBuf,
) -> Result<String, String> {
    let budget = BinaryDigestBudget {
        started: Instant::now(),
        timeout: Duration::from_secs(cfg.binary_digest_timeout_s),
        max_bytes: MAX_TOOL_BINARY_BYTES,
    };
    let progress = Arc::new(BinaryDigestProgress::default());
    let worker_progress = Arc::clone(&progress);
    let digest_result = match tokio::time::timeout_at(
        tokio::time::Instant::from_std(budget.started + budget.timeout),
        tokio::task::spawn_blocking(move || hash_tool_binary(&binary, budget, &worker_progress)),
    )
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(BinaryDigestError::new(
            BinaryDigestErrorKind::Worker,
            budget,
            &progress,
            Some(error.to_string()),
        )),
        Err(_) => Err(BinaryDigestError::new(
            BinaryDigestErrorKind::TimeLimit,
            budget,
            &progress,
            None,
        )),
    };
    digest_result.map_err(|error| {
        receipt.refusal_code = error.kind.code();
        receipt.refusal_detail = error.detail();
        error.to_string()
    })
}

/// A networked row's executable (ADR-181 Amendment 14 item 1): a copy staged
/// for this run, or the registered path on the root snapshot, digested under
/// one budget and compared with the stored `executable_digest` before the tree
/// is loaded. Every condition of item 5 holds when this runs, so the stored
/// digest is well formed.
#[cfg(unix)]
async fn networked_executable(
    cfg: &Resolved,
    receipt: &mut Receipt,
    registered: &str,
    canonical: &Path,
    entity: &khive_storage::Entity,
) -> Result<staging::Executable, String> {
    let stored = entity
        .properties
        .as_ref()
        .and_then(|properties| properties.get("executable_digest"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let timeout = Duration::from_secs(cfg.binary_digest_timeout_s);
    match staging::prepare(cfg, &receipt.id, registered, canonical, timeout).await {
        Ok(executable) if executable.digest == stored => Ok(executable),
        Ok(executable) => {
            receipt.refusal_detail = json!({
                "stored_executable_digest": stored,
                "executable_digest": executable.digest,
            });
            Err(format!(
                "{} the executable {registered:?} does not match its executable_digest: the stored digest is {stored} and the bytes this run would execute have {}",
                network::UNHONOURED,
                executable.digest
            ))
        }
        Err(staging::Refusal::Digest(error)) => {
            receipt.refusal_code = error.kind.code();
            receipt.refusal_detail = error.detail();
            Err(error.to_string())
        }
        Err(staging::Refusal::Staging(reason)) => Err(format!("{} {reason}", network::UNHONOURED)),
    }
}

/// The tool profile a run gets, or the reason it is refused. A tool with no
/// configured profile gets none. A configured profile is a wider sandbox, so
/// it is given only to a run a grant allowed for a named caller, and a run
/// that would not get it is refused rather than run without it: the tool
/// would fail later for a reason that reads as its own.
fn honoured_tool_profile(
    cfg: &Resolved,
    tool: &str,
    decision_source: &str,
    anonymous: bool,
) -> Result<Option<ToolProfile>, String> {
    let Some(profile) = sandbox::tool_profile_for(&cfg.tool_profiles, tool) else {
        return Ok(None);
    };
    if decision_source != "grant" {
        return Err(format!(
            "tool_profile_unhonoured: tool {tool:?} has a sandbox profile on this host, which a run gets only when a grant allows it; this run was allowed by {decision_source}"
        ));
    }
    if anonymous {
        return Err(format!(
            "tool_profile_unhonoured: tool {tool:?} has a sandbox profile on this host, which an anonymous caller does not get"
        ));
    }
    if profile.metal && profile.metal_cache.is_none() {
        return Err(format!(
            "tool_profile_unhonoured: tool {tool:?} is configured for Metal and this host did not name the user's cache folder"
        ));
    }
    Ok(Some(profile.clone()))
}

#[cfg(unix)]
struct PartialRunDir<'a> {
    path: &'a Path,
    complete: bool,
}

#[cfg(unix)]
impl Drop for PartialRunDir<'_> {
    fn drop(&mut self) {
        if !self.complete {
            let _ = std::fs::remove_dir_all(self.path);
        }
    }
}

/// Hydrate only the entry being written. Its admission lease stays held
/// through the write, then drops before the next blob is requested.
#[cfg(unix)]
async fn materialize_hydrated(
    rt: &KhiveRuntime,
    run_dir: &Path,
    entries: &[TreeEntry],
    input_sizes: &BTreeMap<String, u64>,
) -> Result<(), RuntimeError> {
    let hydrator = rt
        .blob_hydrator()
        .ok_or_else(|| RuntimeError::Unconfigured("exec blob hydrator is not installed".into()))?;
    std::fs::create_dir(run_dir).map_err(|error| {
        RuntimeError::Unconfigured(format!(
            "creating run directory {}: {error}",
            run_dir.display()
        ))
    })?;
    let mut partial = PartialRunDir {
        path: run_dir,
        complete: false,
    };

    // A manifest cannot name a file as another entry's parent. Create all
    // regular files before links so filesystem aliases cannot redirect a
    // later materialization write.
    for entry in entries.iter().filter(|entry| entry.mode != 120000) {
        let target = run_dir.join(&entry.path);
        let reference = ContentRef::from_hex(&entry.content_ref).map_err(|error| {
            RuntimeError::InvalidInput(format!("entry {:?} ref: {error}", entry.path))
        })?;
        let size = *input_sizes.get(&entry.content_ref).ok_or_else(|| {
            RuntimeError::Internal(format!("input size missing for entry {:?}", entry.path))
        })?;
        let blob = hydrator.hydrate_verified(&reference, size).await?;
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|error| {
                RuntimeError::Unconfigured(format!(
                    "creating input directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .await
            .map_err(|error| {
                RuntimeError::Unconfigured(format!("creating input {:?}: {error}", entry.path))
            })?;
        file.write_all(blob.bytes()).await.map_err(|error| {
            RuntimeError::Unconfigured(format!("writing input {:?}: {error}", entry.path))
        })?;
        let mode = if entry.mode == 755 { 0o755 } else { 0o644 };
        tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode))
            .await
            .map_err(|error| {
                RuntimeError::Unconfigured(format!("setting input mode {:?}: {error}", entry.path))
            })?;
    }
    for entry in entries.iter().filter(|entry| entry.mode == 120000) {
        let target = run_dir.join(&entry.path);
        let reference = ContentRef::from_hex(&entry.content_ref).map_err(|error| {
            RuntimeError::InvalidInput(format!("entry {:?} ref: {error}", entry.path))
        })?;
        let size = *input_sizes.get(&entry.content_ref).ok_or_else(|| {
            RuntimeError::Internal(format!("input size missing for entry {:?}", entry.path))
        })?;
        let blob = hydrator.hydrate_verified(&reference, size).await?;
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|error| {
                RuntimeError::Unconfigured(format!(
                    "creating input directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        use std::os::unix::ffi::OsStrExt;
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(blob.bytes()), &target).map_err(
            |error| {
                RuntimeError::Unconfigured(format!("creating input link {:?}: {error}", entry.path))
            },
        )?;
    }
    partial.complete = true;
    Ok(())
}

#[cfg(test)]
fn materialize(
    run_dir: &Path,
    entries: &[TreeEntry],
    bytes: &BTreeMap<String, Vec<u8>>,
) -> std::io::Result<()> {
    std::fs::create_dir(run_dir)?;
    let result = materialize_entries(run_dir, entries, bytes);
    if let Err(error) = result {
        // Remove only the fresh root we own, never a pre-existing root whose
        // create_dir failed. A partial input tree is not a keepable run.
        if let Err(cleanup) = std::fs::remove_dir_all(run_dir) {
            return Err(std::io::Error::new(
                error.kind(),
                format!(
                    "{error}; cleanup of partially materialized {} failed: {cleanup}",
                    run_dir.display()
                ),
            ));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
fn materialize_entries(
    run_dir: &Path,
    entries: &[TreeEntry],
    bytes: &BTreeMap<String, Vec<u8>>,
) -> std::io::Result<()> {
    use std::io::Write;

    // Populate directories and files before creating any links. Filesystem aliases
    // (including case-insensitive names) must not redirect a later materialization write.
    for entry in entries {
        let target = run_dir.join(&entry.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if entry.mode == 120000 {
            continue;
        }
        let data = bytes
            .get(&entry.content_ref)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        file.write_all(data)?;
        let mode = if entry.mode == 755 { 0o755 } else { 0o644 };
        #[cfg(unix)]
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        #[cfg(not(unix))]
        let _ = mode;
    }
    for entry in entries.iter().filter(|entry| entry.mode == 120000) {
        let data = bytes
            .get(&entry.content_ref)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            std::os::unix::fs::symlink(
                std::ffi::OsStr::from_bytes(data),
                run_dir.join(&entry.path),
            )?;
        }
        #[cfg(not(unix))]
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symlink materialization requires a unix host",
        ));
    }
    Ok(())
}

/// The resource identifier `setrlimit` takes: an enum-typed integer on glibc,
/// a plain `c_int` on every other unix libc.
#[cfg(all(unix, target_os = "linux", target_env = "gnu"))]
type RlimitResource = libc::__rlimit_resource_t;
#[cfg(all(unix, not(all(target_os = "linux", target_env = "gnu"))))]
type RlimitResource = libc::c_int;

#[cfg(unix)]
const LIMIT_REPORT_LEN: usize = 1 + 4 * std::mem::size_of::<u64>();

#[cfg(unix)]
#[derive(Clone, Copy)]
struct PreparedLimits {
    entries: [Option<(RlimitResource, u64)>; 4],
}

#[cfg(unix)]
impl PreparedLimits {
    fn new(limits: &sandbox::Limits) -> Self {
        Self {
            entries: [
                limits.cpu_seconds.map(|v| (libc::RLIMIT_CPU, v)),
                limits.file_size.map(|v| (libc::RLIMIT_FSIZE, v)),
                #[cfg(not(target_os = "macos"))]
                limits.address_space.map(|v| (libc::RLIMIT_AS, v)),
                #[cfg(target_os = "macos")]
                None,
                #[cfg(not(target_os = "macos"))]
                limits.nproc.map(|v| (libc::RLIMIT_NPROC, v)),
                #[cfg(target_os = "macos")]
                None,
            ],
        }
    }
}

#[cfg(unix)]
fn encode_limit_report(
    prepared: PreparedLimits,
    mut apply: impl FnMut(RlimitResource, u64) -> std::io::Result<u64>,
) -> std::io::Result<[u8; LIMIT_REPORT_LEN]> {
    let mut report = [0u8; LIMIT_REPORT_LEN];
    for (index, entry) in prepared.entries.into_iter().enumerate() {
        if let Some((resource, value)) = entry {
            let enforced = apply(resource, value)?;
            report[0] |= 1 << index;
            let start = 1 + index * std::mem::size_of::<u64>();
            report[start..start + std::mem::size_of::<u64>()]
                .copy_from_slice(&enforced.to_ne_bytes());
        }
    }
    Ok(report)
}

#[cfg(unix)]
fn set_and_read_limit(resource: RlimitResource, value: u64) -> std::io::Result<u64> {
    let lim = libc::rlimit {
        rlim_cur: value as libc::rlim_t,
        rlim_max: value as libc::rlim_t,
    };
    let mut back = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both pointers refer to stack-owned rlimit values.
    unsafe {
        if libc::setrlimit(resource, &lim) != 0 || libc::getrlimit(resource, &mut back) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // `rlim_t` varies in width and signedness across Unix targets. The cast
    // preserves the report's u64 wire format even when it is redundant here.
    #[allow(clippy::unnecessary_cast)]
    let enforced = back.rlim_cur as u64;
    Ok(enforced)
}

#[cfg(unix)]
fn decode_limit_report(report: &[u8; LIMIT_REPORT_LEN]) -> Value {
    let mut enforced = serde_json::Map::new();
    for (index, name) in ["cpu_seconds", "file_size", "address_space", "nproc"]
        .into_iter()
        .enumerate()
    {
        if report[0] & (1 << index) != 0 {
            let start = 1 + index * std::mem::size_of::<u64>();
            let mut bytes = [0u8; std::mem::size_of::<u64>()];
            bytes.copy_from_slice(&report[start..start + std::mem::size_of::<u64>()]);
            enforced.insert(name.into(), json!(u64::from_ne_bytes(bytes)));
        }
    }
    Value::Object(enforced)
}

/// Launching a tool needs a process group, resource limits, a close-on-exec
/// pipe for the limit report and the sandbox: unix facilities. On any other
/// host `exec.run` refuses before touching the store or the filesystem.
#[cfg(not(unix))]
async fn execute(
    _rt: &KhiveRuntime,
    _token: &NamespaceToken,
    _cfg: &Resolved,
    _req: &Request,
    _ready: Ready,
    _receipt: &mut Receipt,
) -> Result<(), RuntimeError> {
    Err(RuntimeError::Unconfigured(
        "exec.run launches tools on unix hosts only; this host provides none of the process-group, resource-limit and sandbox facilities the run contract requires".into(),
    ))
}

#[cfg(unix)]
async fn execute(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    cfg: &Resolved,
    req: &Request,
    ready: Ready,
    receipt: &mut Receipt,
) -> Result<(), RuntimeError> {
    let store = tree::blob_store(rt)?;
    std::fs::create_dir_all(&cfg.root).map_err(|e| {
        RuntimeError::Unconfigured(format!("exec root {}: {e}", cfg.root.display()))
    })?;
    let root = std::fs::canonicalize(&cfg.root).map_err(|e| {
        RuntimeError::Unconfigured(format!("exec root {}: {e}", cfg.root.display()))
    })?;
    // The cache roots in the form this check resolves now, not the form they
    // had when the configuration was loaded: the profile grants these and the
    // receipt's digest names them, so a cache root created after load, whose
    // configured text is not its canonical path, is writable under that path.
    let cache_roots = sandbox::resolve_cache_roots(&root, &cfg.read_roots, &cfg.cache_roots)
        .map_err(RuntimeError::Unconfigured)?;
    if let Some(conflict) =
        sandbox::tool_profile_conflict(&root, &cfg.read_roots, &cache_roots, &cfg.tool_profiles)
    {
        return Err(RuntimeError::Unconfigured(conflict));
    }
    let run_dir = root.join(&receipt.id);
    if let Err(error) = materialize_hydrated(rt, &run_dir, &ready.entries, &ready.input_sizes).await
    {
        receipt.success = false;
        receipt.reason = Some(format!("materialize {}: {error}", run_dir.display()));
        receipt.finished_at = Some(receipts::now_micros());
        // No profile or child exists yet. Return through run's receipt insertion.
        return Ok(());
    }
    receipt.owned_run_dir = Some(run_dir.clone());
    // The run's own temporary directory (ADR-181 Amendment 16): beside the run
    // directory, so nothing in it is captured, private to this run, and
    // removed with it by `cleanup`, which derives the same path.
    let scratch = sandbox::scratch_dir(&run_dir);
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&scratch)
            .map_err(|e| {
                RuntimeError::Unconfigured(format!(
                    "run temporary directory {}: {e}",
                    scratch.display()
                ))
            })?;
    }
    let capture_root = CaptureRoot::open(&run_dir).map_err(|error| {
        RuntimeError::Unconfigured(format!("open capture root {}: {error}", run_dir.display()))
    })?;
    if let Err(error) = receipts::event(
        rt,
        token,
        &receipt.id,
        "materialized",
        json!({ "run_dir": run_dir.to_string_lossy(), "entries": ready.entries.len() }),
    )
    .await
    {
        append_failure_reason(receipt, format!("materialized event write failed: {error}"));
    }

    // A networked run executes its staged copy, and the profile grants the
    // staging directory as a read-only root (ADR-181 Amendment 14 item 1);
    // a file on the root snapshot runs at its path. Every other run executes
    // the registered path.
    let mut read_roots = cfg.read_roots.clone();
    let program: &Path = match &ready.executable {
        Some(executable) => {
            if let Some(staging) = executable.staging_dir() {
                read_roots.push(staging.to_path_buf());
            }
            &executable.path
        }
        None => Path::new(&ready.registered),
    };
    // The template the run gets follows the honoured decision (ADR-181
    // Amendment 13 Decision item 5), and the receipt records that decision
    // beside the row's declaration (item 6).
    let outbound = ready.network_honoured;
    // Profile: rendered per run, stored as a blob, written beside the run
    // directory for sandbox-exec to read, removed with it.
    let profile = render_profile_for_tool(
        &run_dir,
        &read_roots,
        &cache_roots,
        &cfg.never,
        ready.tool_profile.as_ref(),
        outbound,
    );
    let profile_ref = store.put(profile.clone().into_bytes()).await?;
    let profile_path = root.join(format!("{}.sb", receipt.id));
    std::fs::write(&profile_path, &profile).map_err(|e| {
        RuntimeError::Unconfigured(format!("profile {}: {e}", profile_path.display()))
    })?;
    receipt.sandbox = Some(json!({
        "profile_digest": profile_ref.as_str(),
        "tool_binary_digest": ready.binary_digest,
        "tool_source": format!("exec:{}", ready.registered),
        "tool_registry_id": ready.registry_id.to_string(),
        "read_roots_digest": sandbox::read_roots_digest(&cfg.read_roots),
        "cache_roots_digest": sandbox::cache_roots_digest(&cache_roots),
        "tool_profile": ready.tool_profile.as_ref().map(sandbox::tool_profile_json),
        "network_declared": ready.network_declared,
        "network_honoured": outbound,
    }));
    receipt.profile_ref = Some(profile_ref.as_str().to_string());

    // Environment: caller values for allow-listed keys only, plus HOME and
    // TMPDIR. A caller key that does not pass, and a caller HOME or TMPDIR
    // (always replaced), is named on the receipt so the drop is visible to the
    // caller. TMPDIR is the run's own directory, never one runs share.
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut env_dropped: Vec<String> = Vec::new();
    for (k, v) in &req.env {
        if k != "HOME" && k != "TMPDIR" && cfg.env_keys.iter().any(|allowed| allowed == k) {
            env.insert(k.clone(), v.clone());
        } else {
            env_dropped.push(k.clone());
        }
    }
    env.insert("HOME".into(), run_dir.to_string_lossy().to_string());
    env.insert("TMPDIR".into(), scratch.to_string_lossy().to_string());
    receipt.env_keys = env.keys().cloned().collect();
    receipt.env_dropped = env_dropped;

    let work_dir = if receipt.cwd == "." {
        run_dir.clone()
    } else {
        run_dir.join(&receipt.cwd)
    };
    let mut command = Command::new(sandbox::SANDBOX_EXEC);
    command
        .arg("-f")
        .arg(&profile_path)
        .arg(program)
        .args(&req.args)
        .env_clear()
        .envs(&env)
        .current_dir(&work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A test seam holds the run here, after the digest comparison and before
    // the spawn, or fails the spawn.
    #[cfg(test)]
    staging::seams::before_spawn(cfg, program)
        .await
        .map_err(|error| {
            RuntimeError::Unconfigured(format!(
                "spawning sandbox-exec for {}: {error}",
                ready.registered
            ))
        })?;
    let prepared_limits = PreparedLimits::new(&cfg.limits);
    let (limit_reader, limit_writer) = limit_pipe()?;
    // SAFETY: the forked child uses fixed-size stack storage and only calls
    // async-signal-safe libc functions before exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let report = encode_limit_report(prepared_limits, set_and_read_limit)?;
            let written = libc::write(
                limit_writer,
                report.as_ptr() as *const libc::c_void,
                report.len(),
            );
            if written < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if written as usize != report.len() {
                return Err(std::io::Error::from_raw_os_error(libc::EIO));
            }
            libc::close(limit_writer);
            Ok(())
        });
    }

    let started = Instant::now();
    let wall_started = tokio::time::Instant::now();
    receipt.started_at = Some(receipts::now_micros());
    let spawn = GroupChild::spawn(&mut command);
    // Parent side of the pipe: close the writer, read the child's report.
    unsafe {
        libc::close(limit_writer);
    }
    let mut child = match spawn {
        Ok(c) => c,
        Err(e) => {
            unsafe {
                libc::close(limit_reader);
            }
            return Err(RuntimeError::Unconfigured(format!(
                "spawning sandbox-exec for {}: {e}",
                ready.registered
            )));
        }
    };
    let report_wait = req.timeout.min(Duration::from_secs(1));
    let pid = child.id() as i32;
    receipt.pids = Some(json!({ "child": pid, "pgid": pid }));
    if let Err(error) = receipts::event(
        rt,
        token,
        &receipt.id,
        "launched",
        json!({ "pid": pid, "pgid": pid, "argv": receipt.argv }),
    )
    .await
    {
        append_failure_reason(receipt, format!("launched event write failed: {error}"));
    }

    let stdout = child.take_stdout().expect("stdout piped");
    let stderr = child.take_stderr().expect("stderr piped");
    let cap = cfg.max_output_bytes;
    let deadline = wall_started + req.timeout;
    let out_task = tokio::spawn(async move { drain_until(stdout, cap, deadline).await });
    let err_task = tokio::spawn(async move { drain_until(stderr, cap, deadline).await });

    let (enforced, waited) = collect_report_and_wait(
        wall_started,
        req.timeout,
        collect_limit_report(limit_reader, report_wait),
        child.wait_unreaped(),
    )
    .await;
    receipt.limits = json!({ "requested": cfg.limits.to_json(), "enforced": enforced });
    let observed_exit = match waited {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            append_failure_reason(receipt, format!("child exit observation failed: {error}"));
            false
        }
        Err(_) => {
            receipt.timed_out = true;
            false
        }
    };
    let finished = child.finish().await;
    let (status, cleanup_error) =
        finished_child_outcome(observed_exit, finished, child.exit_status());
    if let Some(error) = cleanup_error {
        append_failure_reason(receipt, format!("process group cleanup failed: {error}"));
    }
    if let Some(status) = status {
        use std::os::unix::process::ExitStatusExt;
        // Only the delivered signal for a configured limit is observable
        // here. ENOMEM/EAGAIN inside a child and generic SIGKILL are not
        // resource evidence; timeout keeps the initial explicit null.
        receipt.limiting_resource = match status.signal() {
            Some(libc::SIGXCPU) if cfg.limits.cpu_seconds.is_some() => Some("cpu_seconds"),
            Some(libc::SIGXFSZ) if cfg.limits.file_size.is_some() => Some("file_size"),
            _ => None,
        };
    }
    let out = collect_stream(out_task, deadline, cap).await;
    let err = collect_stream(err_task, deadline, cap).await;
    if out.stop == DrainStop::Deadline || err.stop == DrainStop::Deadline {
        receipt.timed_out = true;
        append_failure_reason(receipt, "output collection reached the run deadline".into());
    }
    if out.stop == DrainStop::ReadError || err.stop == DrainStop::ReadError {
        append_failure_reason(receipt, "output collection failed to read a stream".into());
    }
    receipt.finished_at = Some(receipts::now_micros());
    // "exited" observes the directly waited child, not the whole process tree.
    if let Err(error) = receipts::event(
        rt,
        token,
        &receipt.id,
        "exited",
        json!({ "pid": pid, "timed_out": receipt.timed_out, "elapsed_ms": started.elapsed().as_millis() as u64 }),
    )
    .await
    {
        append_failure_reason(receipt, format!("exited event write failed: {error}"));
    }

    if let Some(status) = status {
        use std::os::unix::process::ExitStatusExt;
        receipt.exit_code = status.code().map(i64::from);
        receipt.exit_signal = status.signal().map(i64::from);
    }

    // Outputs.
    receipt.stdout_produced = out.tail.produced();
    receipt.stderr_produced = err.tail.produced();
    let out_bytes = out.tail.retained();
    let err_bytes = err.tail.retained();
    receipt.stdout_retained = out_bytes.len() as u64;
    receipt.stderr_retained = err_bytes.len() as u64;
    receipt.stdout_capture = if out.stop == DrainStop::Eof && out.tail.complete() {
        "complete"
    } else {
        "incomplete"
    };
    receipt.stderr_capture = if err.stop == DrainStop::Eof && err.tail.complete() {
        "complete"
    } else {
        "incomplete"
    };
    receipt.stdout_ref = Some(store.put(out_bytes).await?.as_str().to_string());
    receipt.stderr_ref = Some(store.put(err_bytes).await?.as_str().to_string());

    // Capture errors describe a completed, unsuccessful run. Finalize its
    // receipt rather than propagating past receipt insertion in `run`.
    let mut root_unconfirmed: Option<String> = None;
    let declared = req
        .declared
        .as_ref()
        .map(|paths| tree::DeclaredCoverage::new(paths, MembershipWork::for_runtime(rt)));
    let captured: Result<(), RuntimeError> = async {
        let (found, skipped) =
            walk(&capture_root)
                .map_err(|e| RuntimeError::Unconfigured(format!("capture tree: {e}")))?;
        // A run directory the tool removed, or removed and recreated, lists as
        // empty through the pinned descriptor. That is not evidence the tool
        // wrote nothing, so the walk result is withheld rather than published
        // as its output; so is one whose current path cannot be confirmed.
        match capture_root.missing_root() {
            Ok(None) => {}
            Ok(Some(detail)) => {
                root_unconfirmed = Some(detail);
                return Ok(());
            }
            // No descriptor-to-path query on this platform (ADR-181 Amendment 11).
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {}
            Err(error) => {
                return Err(RuntimeError::Unconfigured(format!(
                    "capture root check: {error}"
                )))
            }
        }
        receipt.skipped = skipped;
        let input: BTreeMap<&str, &TreeEntry> =
            ready.entries.iter().map(|e| (e.path.as_str(), e)).collect();
        let mut out_entries: Vec<TreeEntry> = Vec::new();
        let mut changes: Vec<Change> = Vec::new();
        let mut undeclared: BTreeSet<String> = BTreeSet::new();
        let mut refused_count = 0usize;
        let mut first_refusal: Option<String> = None;
        for (path, file) in &found {
            // A host filename can contain a backslash even though a tree
            // path cannot. Do not publish an output tree that its own load
            // path will reject; retain the input entry if there was one.
            if let Err(error) = tree::validate_relative_path(path, "capture entry") {
                receipt.skipped.push(path.clone());
                refused_count += 1;
                first_refusal.get_or_insert_with(|| error.to_string());
                if let Some(old) = input.get(path.as_str()) {
                    out_entries.push((*old).clone());
                }
                continue;
            }
            #[cfg(test)]
            if let Some(hook) = CAPTURE_BEFORE_READ_HOOK
                .lock()
                .unwrap()
                .iter()
                .find(|(root, _)| run_dir.starts_with(root))
                .map(|(_, hook)| Arc::clone(hook))
            {
                hook(&run_dir.join(path));
            }
            let captured = file
                .read_content_bounded(khive_storage::MAX_BLOB_WHOLE_BYTES)
                .map_err(|e| RuntimeError::Unconfigured(format!("capture entry {path:?}: {e}")))?;
            let (data, digest) = match captured {
                CaptureRead::Complete(content) => (content.bytes, content.digest),
                CaptureRead::TooLarge { observed_at_least } => {
                    receipt.skipped.push(path.clone());
                    refused_count += 1;
                    first_refusal.get_or_insert_with(|| format!(
                        "capture entry {path:?} exceeds the {}-byte whole-blob limit (observed at least {observed_at_least} bytes)",
                        khive_storage::MAX_BLOB_WHOLE_BYTES
                    ));
                    if let Some(old) = input.get(path.as_str()) {
                        out_entries.push((*old).clone());
                    }
                    continue;
                }
            };
            match input.get(path.as_str()) {
                Some(old) if old.content_ref == digest && old.mode == file.mode => {
                    out_entries.push((*old).clone());
                }
                existing => {
                    let allowed = declared
                        .as_ref()
                        .is_none_or(|d| d.covers(path));
                    if !allowed {
                        undeclared.insert(path.clone());
                        if let Some(old) = existing {
                            out_entries.push((*old).clone());
                        }
                        continue;
                    }
                    let stored = store.put(data).await?;
                    let entry = TreeEntry {
                        path: path.clone(),
                        content_ref: stored.as_str().to_string(),
                        mode: file.mode,
                    };
                    changes.push(Change {
                        path: path.clone(),
                        op: if existing.is_some() {
                            "modified"
                        } else {
                            "added"
                        },
                        content_ref: Some(entry.content_ref.clone()),
                        base_ref: existing.map(|e| e.content_ref.clone()),
                    });
                    out_entries.push(entry);
                }
            }
        }
        for (path, old) in &input {
            if found.contains_key(*path) {
                continue;
            }
            let allowed = declared
                .as_ref()
                .is_none_or(|d| d.covers(path));
            if !allowed {
                undeclared.insert(path.to_string());
                out_entries.push((*old).clone());
                continue;
            }
            changes.push(Change {
                path: path.to_string(),
                op: "deleted",
                content_ref: None,
                base_ref: Some(old.content_ref.clone()),
            });
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        receipt.changed = changes;
        receipt.undeclared = undeclared.into_iter().collect();
        receipt.tree_out = Some(tree::store_tree(rt, &out_entries, ready.scope.as_deref()).await?);
        receipt.success = !receipt.timed_out
            && receipt.exit_code == Some(0)
            && receipt.undeclared.is_empty()
            && refused_count == 0
            && receipt.reason.is_none();
        if let Some(first) = first_refusal {
            let detail = format!("capture refused {refused_count} output path(s); first: {first}");
            append_failure_reason(receipt, detail);
        }

        Ok(())
    }
    .await;
    if let Err(error) = captured {
        receipt.tree_capture = "failed";
        append_failure_reason(receipt, error.to_string());
        receipt.tree_out = None;
        receipt.changed.clear();
        receipt.undeclared.clear();
        // A partial capture is never retained as a purported output tree,
        // including when successful runs would otherwise be kept.
        finish_cleanup(receipt, &run_dir, &profile_path, false);
        return Ok(());
    }
    if let Some(detail) = root_unconfirmed {
        // The tool's own exit status stays as recorded; only capture's verdict
        // changes, and no output tree is claimed for the run.
        receipt.tree_capture = "degraded";
        append_failure_reason(receipt, format!("capture degraded: {detail}"));
        receipt.tree_capture_detail = Some(detail);
        receipt.tree_out = None;
        receipt.changed.clear();
        receipt.undeclared.clear();
        finish_cleanup(receipt, &run_dir, &profile_path, false);
        return Ok(());
    }

    receipt.tree_capture = "complete";
    finish_cleanup(receipt, &run_dir, &profile_path, cfg.keep);
    Ok(())
}

#[cfg(unix)]
fn cleanup(run_dir: &Path, profile_path: &Path, keep: bool) -> Vec<String> {
    let mut failures = Vec::new();
    if let Err(error) = std::fs::remove_file(profile_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            failures.push(format!(
                "remove profile {}: {error}",
                profile_path.display()
            ));
        }
    }
    // The run's temporary directory holds no output, so it goes even when the
    // run directory is kept.
    let scratch = sandbox::scratch_dir(run_dir);
    if let Err(error) = std::fs::remove_dir_all(&scratch) {
        if error.kind() != std::io::ErrorKind::NotFound {
            failures.push(format!(
                "remove run temporary directory {}: {error}",
                scratch.display()
            ));
        }
    }
    if !keep {
        if let Err(error) = std::fs::remove_dir_all(run_dir) {
            if error.kind() != std::io::ErrorKind::NotFound {
                failures.push(format!(
                    "remove run directory {}: {error}",
                    run_dir.display()
                ));
            }
        }
    }
    failures
}

#[cfg(unix)]
fn finish_cleanup(receipt: &mut Receipt, run_dir: &Path, profile_path: &Path, keep: bool) {
    for failure in cleanup(run_dir, profile_path, keep) {
        append_failure_reason(receipt, format!("exec cleanup failed: {failure}"));
    }
}

#[cfg(unix)]
fn limit_pipe() -> Result<(libc::c_int, libc::c_int), RuntimeError> {
    let mut fds = [0 as libc::c_int; 2];
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd"
    ))]
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(RuntimeError::Unconfigured(format!(
                "pipe2: {}",
                std::io::Error::last_os_error()
            )));
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd"
    )))]
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(RuntimeError::Unconfigured(format!(
                "pipe: {}",
                std::io::Error::last_os_error()
            )));
        }
        for fd in fds {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 {
                let error = std::io::Error::last_os_error();
                for fd in fds {
                    libc::close(fd);
                }
                return Err(RuntimeError::Unconfigured(format!(
                    "pipe close-on-exec: {error}"
                )));
            }
        }
    }
    Ok((fds[0], fds[1]))
}

#[cfg(unix)]
async fn collect_stream(
    mut task: tokio::task::JoinHandle<Drained>,
    deadline: tokio::time::Instant,
    cap: u64,
) -> Drained {
    match tokio::time::timeout_at(deadline + OUTPUT_CLOSE_GRACE, &mut task).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => Drained {
            tail: Tail::new(cap),
            stop: DrainStop::ReadError,
        },
        Err(_) => {
            task.abort();
            let _ = task.await;
            Drained {
                tail: Tail::new(cap),
                stop: DrainStop::Deadline,
            }
        }
    }
}

#[cfg(unix)]
async fn collect_report_and_wait<R, W, T>(
    started: tokio::time::Instant,
    timeout: Duration,
    report: R,
    wait: W,
) -> (Value, Result<T, tokio::time::error::Elapsed>)
where
    R: Future<Output = Value>,
    W: Future<Output = T>,
{
    let deadline = started + timeout;
    let enforced = tokio::time::timeout_at(deadline, report)
        .await
        .unwrap_or_else(|_| json!({}));
    (enforced, tokio::time::timeout_at(deadline, wait).await)
}

#[cfg(unix)]
async fn collect_limit_report(reader: libc::c_int, wait: Duration) -> Value {
    let task = tokio::task::spawn_blocking(move || read_limit_report(reader, wait));
    match tokio::time::timeout(wait, task).await {
        Ok(Ok(report)) => report,
        _ => json!({}),
    }
}

#[cfg(unix)]
fn read_limit_report(reader: libc::c_int, wait: Duration) -> Value {
    use std::os::unix::io::FromRawFd;
    // SAFETY: we own the descriptor and close it exactly once through File.
    let mut file = unsafe { std::fs::File::from_raw_fd(reader) };
    let deadline = Instant::now() + wait;
    let mut poll_fd = libc::pollfd {
        fd: reader,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return json!({});
        }
        let timeout_ms = remaining.as_millis().max(1).min(i32::MAX as u128) as libc::c_int;
        // SAFETY: poll_fd is valid for one descriptor owned by file.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
        if ready > 0 {
            break;
        }
        if ready == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return json!({});
        }
    }
    // The child writes one fixed-size report below POSIX PIPE_BUF. Read once
    // after poll so an inherited writer cannot keep this worker waiting for
    // more bytes or EOF. A short report cannot certify any enforced limit.
    let mut report = [0u8; LIMIT_REPORT_LEN];
    match file.read(&mut report) {
        Ok(LIMIT_REPORT_LEN) => decode_limit_report(&report),
        _ => json!({}),
    }
}

#[cfg(unix)]
fn finished_child_outcome(
    observed_exit: bool,
    finished: std::io::Result<std::process::ExitStatus>,
    reaped_status: Option<std::process::ExitStatus>,
) -> (Option<std::process::ExitStatus>, Option<std::io::Error>) {
    let (status, error) = match finished {
        Ok(status) => (Some(status), None),
        Err(error) => (reaped_status, Some(error)),
    };
    (if observed_exit { status } else { None }, error)
}

#[cfg(test)]
#[path = "parameter_helpers_tests.rs"]
mod parameter_helpers_tests;

#[cfg(test)]
#[path = "process_cleanup_tests.rs"]
mod process_cleanup_tests;

#[cfg(all(test, unix))]
mod finish_outcome_tests {
    use super::finished_child_outcome;
    use std::io;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    #[test]
    fn cleanup_error_preserves_observed_status_without_exposing_timeout_status() {
        for observed_exit in [true, false] {
            let (status, error) = finished_child_outcome(
                observed_exit,
                Err(io::Error::from_raw_os_error(libc::EIO)),
                Some(ExitStatus::from_raw(23 << 8)),
            );
            assert_eq!(
                status.and_then(|status| status.code()),
                observed_exit.then_some(23),
                "cleanup failure must retain observed status and keep timeout status private"
            );
            assert_eq!(
                error
                    .expect("cleanup failure must remain visible")
                    .raw_os_error(),
                Some(libc::EIO)
            );
        }
    }

    #[test]
    fn cleanup_failure_without_reaped_status_stays_unknown() {
        let (status, error) =
            finished_child_outcome(true, Err(io::Error::from_raw_os_error(libc::EPERM)), None);
        assert!(
            status.is_none(),
            "failed cleanup must not invent exit status"
        );
        assert_eq!(error.unwrap().raw_os_error(), Some(libc::EPERM));
    }
}

#[cfg(all(test, unix))]
#[path = "grant_pin_tests.rs"]
mod grant_pin_tests;

#[cfg(all(test, target_os = "macos"))]
#[path = "capture_run_tests.rs"]
mod capture_run_tests;

#[cfg(all(test, unix))]
#[path = "network_tests.rs"]
mod network_tests;

#[cfg(all(test, unix))]
#[path = "handlers/tests.rs"]
mod tests;

#[cfg(test)]
mod identity_cache_roots_tests {
    use super::*;
    use khive_runtime::engine_config::ExecSectionConfig;

    #[test]
    fn identity_carries_the_cache_roots_digest_and_it_follows_the_configuration() {
        let none = identity(&sandbox::resolve(&ExecSectionConfig::default()));
        assert_eq!(none["cache_roots"], json!([]));
        assert_eq!(
            none["cache_roots_digest"],
            json!(sandbox::cache_roots_digest(&[])),
            "no cache root reports the empty list's digest"
        );

        let dir = tempfile::tempdir().unwrap();
        let cache = std::fs::canonicalize(dir.path()).unwrap();
        let one = identity(&sandbox::resolve(&ExecSectionConfig {
            cache_roots: vec![cache.to_string_lossy().into_owned()],
            ..Default::default()
        }));
        assert_eq!(one["cache_roots"], json!([cache.to_string_lossy()]));
        assert_eq!(
            one["cache_roots_digest"],
            json!(sandbox::cache_roots_digest(std::slice::from_ref(&cache)))
        );
        assert_ne!(one["cache_roots_digest"], none["cache_roots_digest"]);
    }
}
