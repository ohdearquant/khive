//! `operation.contract` and `operation.approve` (ADR-222 A15.7, A21.3, A23.1, A25): the parts of
//! a version with the approvals that count for each, and the approval rows, the last of which
//! publishes a version 1 proposal.

use khive_storage::types::PageRequest;
use khive_storage::EventFilter;
use khive_types::EventKind;
use serde_json::json;
use uuid::Uuid;

use super::conformance::measured_type;
use super::in_force::{in_force_view, state_index, VersionState};
use super::proposing::{as_caller, digest_of, proposal_statuses};
use super::record_items::{prepare, Prepared};
use super::{
    boxed, check_type_namespace_readable, col_i64, col_opt_text, col_text, compile_document,
    format_time, held_same, insert_definition, newest_approver_list, now_us, refuse,
    step_type_refs, stmt, text, unit_value, visible_namespaces_json, ApproverList, AtomicUnitOp,
    Available, BTreeMap, BTreeSet, Document, HashMap, NamespaceToken, OperationPack, OperationType,
    Params, Payload, Publisher, Refusal, RuntimeError, SqlRow, SqlValue, StepType, StorageResult,
    Target, Value, VerbRegistry,
};

/// Where a version 1 proposal sits in kg's `ProposalCreated` payload (A23.1): the note its change
/// set would add, under `operation_proposal`. `contract` and `approve` read it there and never
/// from the note record.
pub(super) const PROPOSAL_BODY: &str = "/changeset/note/properties/operation_proposal";

/// The prefix of the part an approval of a removal names: `removed:<part>` (A37.2). No part a
/// version has is named with it, as every part name begins `slot:` or `requirement:` or is
/// `outcome`.
pub(super) const REMOVED: &str = "removed:";

/// An operation proposal as its kg change set holds it.
struct Proposal {
    id: String,
    namespace: String,
    proposer: String,
    type_id: String,
    version: i64,
    candidate: Value,
    candidate_digest: String,
    /// The published version a later proposal is proposed against and that version's digest,
    /// as its row holds them; none for a version 1 (A37.3).
    base_version: Option<i64>,
    base_digest: Option<String>,
    /// The time the version it publishes takes effect from, when the proposal names one (A44.6).
    effective_from_us: Option<i64>,
}

/// Refuses `proposal_digest_mismatch` when the candidate read from the proposal's change set does
/// not hash to the digest the proposal's `operation_proposals` row holds, the one `propose`
/// returned (A23.1). No sequence of verbs reaches it today, as kg keeps the change set as
/// submitted; it guards the stored candidate.
fn check_candidate_digest(params: &Params, proposal: &Proposal) -> Result<(), RuntimeError> {
    let held_digest = digest_of(&proposal.candidate)?;
    if held_digest != proposal.candidate_digest {
        return Err(params.refused(Refusal::new(
            "proposal_digest_mismatch",
            format!(
                "the candidate in proposal {} has the digest {held_digest}, not {}",
                proposal.id, proposal.candidate_digest
            ),
        )));
    }
    Ok(())
}

/// One stored approval row.
#[derive(Clone, PartialEq)]
pub(super) struct Approval {
    version: i64,
    part: String,
    part_digest: String,
    actor: String,
    role: String,
    proposal: Option<String>,
    approved_at: i64,
}

pub(super) fn approvals(rows: &[SqlRow]) -> StorageResult<Vec<Approval>> {
    rows.iter()
        .map(|row| {
            Ok(Approval {
                version: col_i64(row, "version")?,
                part: col_text(row, "part")?,
                part_digest: col_text(row, "part_digest")?,
                actor: col_text(row, "actor")?,
                role: col_text(row, "role")?,
                proposal: col_opt_text(row, "proposal_id")?,
                approved_at: col_i64(row, "approved_at_us")?,
            })
        })
        .collect()
}

pub(super) fn approvals_of_type(namespace: &str, type_id: &str) -> khive_storage::SqlStatement {
    stmt(
        include_str!("../sql/approvals-of-type.sql"),
        vec![text(namespace), text(type_id)],
    )
}

/// The rows a version takes from the versions below it (A44.6).
#[derive(Clone, Default)]
pub(super) struct Carry(Vec<Approval>);

impl Carry {
    /// An approval held for an earlier version reaches `version` only through the version it
    /// follows and through the newest approved version below it, an unapproved version between
    /// them aside: each passes on the rows it read for a part it has, by digest. So a version that
    /// keeps its base's bytes keeps the approvals its base read, approved or not, and a digest last
    /// held by an older version and changed since is asked again.
    pub(super) fn to(states: &[VersionState], version: i64) -> Self {
        let below = || states.iter().filter(move |state| state.version < version);
        let follows = below().max_by_key(|state| state.version);
        let approved = below()
            .filter(|state| state.approved)
            .max_by_key(|state| state.version);
        let mut rows: Vec<Approval> = Vec::new();
        for state in follows.into_iter().chain(approved) {
            let held: BTreeSet<&str> = state
                .parts
                .iter()
                .filter_map(|part| part["digest"].as_str())
                .collect();
            for row in &state.read {
                if held.contains(row.part_digest.as_str()) && !rows.contains(row) {
                    rows.push(row.clone());
                }
            }
        }
        Self(rows)
    }
}

/// The rows read for a part of `version`: those held for `version` or a later one, and those
/// `carry` passes on from the versions below it.
pub(super) fn carried_approvals(rows: &[Approval], version: i64, carry: &Carry) -> Vec<Approval> {
    rows.iter()
        .filter(|row| row.version >= version || carry.0.contains(row))
        .cloned()
        .collect()
}

/// The roles a part allows, as its `approvers` gives them.
fn allowed_roles(part: &Value) -> BTreeSet<String> {
    part["approvers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|role| role.as_str().map(str::to_owned))
        .collect()
}

/// Each part with the approvals that count for it and those that do not (A21.3): a row whose
/// digest is the part's counts when the version allows its role for the part and its actor is not
/// the version's author. The version is approved when every part has one that counts. A row that
/// approves a removal is not read for any part (A37.2).
fn with_approvals(
    parts: Vec<Value>,
    rows: &[Approval],
    author: Option<&str>,
) -> (Vec<Value>, bool) {
    counted_approvals(parts, rows, author, false)
}

/// The parts a later proposal removes, each with the approvals of its removal that count and
/// those that do not (A37.2): a row counts for a removed part only when it names the part as
/// `removed:<part>` and carries the part's base digest. True when every removal counts one, and
/// when the proposal removes nothing.
fn with_removal_approvals(
    removed: Vec<Value>,
    rows: &[Approval],
    author: Option<&str>,
) -> (Vec<Value>, bool) {
    counted_approvals(removed, rows, author, true)
}

/// Whether `row` is read for `part`: a removal row only for the removal of the part it names,
/// and any other row only for a part.
fn names_part(row: &Approval, part: &str, removal: bool) -> bool {
    match row.part.strip_prefix(REMOVED) {
        Some(removed) => removal && removed == part,
        None => !removal,
    }
}

pub(super) fn counted_approvals(
    parts: Vec<Value>,
    rows: &[Approval],
    author: Option<&str>,
    removal: bool,
) -> (Vec<Value>, bool) {
    let mut approved = removal || !parts.is_empty();
    let parts = parts
        .into_iter()
        .map(|mut part| {
            let allowed = allowed_roles(&part);
            let name = part["part"].as_str().unwrap_or_default().to_owned();
            let digest = part["digest"].as_str().unwrap_or_default().to_owned();
            let mut counted = Vec::new();
            let mut not_allowed = Vec::new();
            for row in rows
                .iter()
                .filter(|row| row.part_digest == digest && names_part(row, &name, removal))
            {
                let mut view = json!({
                    "actor": row.actor,
                    "role": row.role,
                    "version": row.version,
                    "proposal": row.proposal,
                    "approved_at": format_time(row.approved_at),
                });
                let by_author = author == Some(row.actor.as_str());
                if allowed.contains(&row.role) && !by_author {
                    counted.push(view);
                } else {
                    view["reason"] = json!(if by_author { "author" } else { "role" });
                    not_allowed.push(view);
                }
            }
            if counted.is_empty() {
                approved = false;
            }
            part["approvals"] = Value::Array(counted);
            part["approvals_not_allowed"] = Value::Array(not_allowed);
            part
        })
        .collect();
    (parts, approved)
}

/// The part `approve` names, checked against its digest, and the roles it allows.
fn find_part(
    params: &Params,
    parts: &[Value],
    part: &str,
    part_digest: &str,
) -> Result<BTreeSet<String>, RuntimeError> {
    let Some(held) = parts
        .iter()
        .find(|held| held["part"].as_str() == Some(part))
    else {
        let names: Vec<&str> = parts
            .iter()
            .filter_map(|held| held["part"].as_str())
            .collect();
        return Err(params.refused(Refusal::new(
            "part_unknown",
            format!(
                "the version has no part {part}; its parts are {}",
                names.join(", ")
            ),
        )));
    };
    let digest = held["digest"].as_str().unwrap_or_default();
    if digest != part_digest {
        return Err(params.refused(Refusal::new(
            "part_digest_mismatch",
            format!("part {part} has the digest {digest}, not {part_digest}; read it again with operation.contract"),
        )));
    }
    Ok(allowed_roles(held))
}

/// The refusals of A25.2 that read the approver list and the author, in their order.
fn check_approver(
    verb: &str,
    list: Option<ApproverList>,
    actor: &str,
    role: &str,
    part: &str,
    allowed: &BTreeSet<String>,
    author: Option<&str>,
) -> StorageResult<()> {
    let Some(list) = list.filter(|list| list.gives_any()) else {
        return Err(refuse(
            verb,
            Refusal::new(
                "no_approvers_listed",
                "the namespace the call writes publishes no approver list that gives an actor a role; operation.define loads one as approver_list",
            ),
        ));
    };
    if !list.holds(actor, role) {
        return Err(refuse(
            verb,
            Refusal::new(
                "role_not_held",
                format!(
                    "approver_list v{} does not give {actor} the role {role}",
                    list.version
                ),
            ),
        ));
    }
    if !allowed.contains(role) {
        let roles: Vec<&str> = allowed.iter().map(String::as_str).collect();
        return Err(refuse(
            verb,
            Refusal::new(
                "role_not_allowed",
                if roles.is_empty() {
                    format!("part {part} allows no role to approve it")
                } else {
                    format!(
                        "part {part} is approved by {}, not by {role}",
                        roles.join(", ")
                    )
                },
            ),
        ));
    }
    if author == Some(actor) {
        return Err(refuse(
            verb,
            Refusal::new(
                "approver_is_author",
                format!("{actor} wrote this version and does not approve it"),
            ),
        ));
    }
    Ok(())
}

fn proposal_unknown(params: &Params, id: &str) -> RuntimeError {
    params.refused(Refusal::new(
        "proposal_unknown",
        format!("no operation proposal {id} in the namespaces the call reads"),
    ))
}

fn parse_proposal(
    params: &Params,
    id: &str,
    namespace: &str,
    payload: &Value,
) -> Result<Proposal, RuntimeError> {
    let Some(body) = payload.pointer(PROPOSAL_BODY) else {
        return Err(proposal_unknown(params, id));
    };
    let field = |value: &Value, name: &str| {
        value[name].as_str().map(str::to_owned).ok_or_else(|| {
            RuntimeError::Internal(format!("operation proposal {id}: {name} is missing"))
        })
    };
    let held_namespace = field(body, "namespace")?;
    if held_namespace != namespace {
        return Err(RuntimeError::Internal(format!(
            "operation proposal {id} names {held_namespace} and is kept in {namespace}"
        )));
    }
    Ok(Proposal {
        id: id.to_owned(),
        namespace: namespace.to_owned(),
        proposer: field(payload, "proposer")?,
        type_id: field(body, "type")?,
        version: body["version"].as_i64().ok_or_else(|| {
            RuntimeError::Internal(format!("operation proposal {id}: version is missing"))
        })?,
        candidate: body["candidate"].clone(),
        candidate_digest: field(body, "candidate_digest")?,
        base_version: None,
        base_digest: None,
        effective_from_us: body["effective_from_us"].as_i64(),
    })
}

/// A closed proposal publishes nothing (A23.1): one withdrawn or rejected, or one kg no longer
/// lists whose event log holds no decision. kg's cleanup archives applied proposals as well as
/// rejected ones, so `proposal_status` reads the decision of an archived one from that log, and
/// one applied and then archived is not closed.
fn closed(status: Option<&str>) -> bool {
    matches!(status, None | Some("withdrawn" | "rejected"))
}

fn version_view(type_id: &str, version: i64, digest: &str) -> Value {
    json!({ "id": type_id, "version": version, "digest": digest })
}

impl OperationPack {
    pub(super) async fn contract(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let Some(id) = params.opt_str("proposal")? else {
            let type_id = params.str("type")?;
            let version = params
                .opt_i64("version")?
                .ok_or_else(|| params.invalid("version is required"))?;
            let type_namespace = params.opt_str("type_namespace")?;
            let approvals_namespace = token.namespace().as_str().to_owned();
            return self
                .published_contract(
                    &params,
                    token,
                    &type_id,
                    version,
                    type_namespace.as_deref(),
                    &approvals_namespace,
                )
                .await;
        };
        if params.opt_value("type_namespace").is_some() {
            return Err(params.invalid("type_namespace is not given with proposal"));
        }
        let proposal = self.read_proposal(&params, token, &id).await?;
        check_proposal_names(&params, &proposal)?;
        let status = self.proposal_status(registry, token, &proposal).await?;
        let proposal_view = json!({
            "id": proposal.id,
            "status": status,
            "closed": closed(status.as_deref()),
            "proposer": proposal.proposer,
            "candidate_digest": proposal.candidate_digest,
            "effective_from": proposal.effective_from_us.map(format_time),
        });

        // A version published from the proposal is read from its published bytes (A23.1), with
        // the approvals of the namespace the proposal is kept in, as before it published (A25.5).
        if let Some((namespace, version, _)) = self.published_from(&proposal.id).await? {
            let mut view = self
                .published_contract(
                    &params,
                    token,
                    &proposal.type_id,
                    version,
                    Some(&namespace),
                    &proposal.namespace,
                )
                .await?;
            view["proposal"] = proposal_view;
            view["published_from_proposal"] = json!(true);
            return Ok(view);
        }
        let held = self
            .published_step_types(&proposal.namespace, &step_type_refs(&proposal.candidate))
            .await?;
        let document = compile_document(&proposal.candidate, &held)
            .map_err(|refusal| params.refused(refusal))?;
        let parts = document_parts(&params, &document, &held)?;
        let (parts, removed, carry) = self
            .proposal_parts(&params, token, &proposal, parts)
            .await?;
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(approvals_of_type(&proposal.namespace, &proposal.type_id))
            .await?;
        drop(reader);
        let rows = carried_approvals(&approvals(&rows)?, proposal.version, &carry);
        let (parts, approved) = with_approvals(parts, &rows, Some(&proposal.proposer));
        let (removed, removals_approved) =
            with_removal_approvals(removed, &rows, Some(&proposal.proposer));
        let mut view = json!({
            "namespace": proposal.namespace,
            "id": proposal.type_id,
            "version": proposal.version,
            "author": proposal.proposer,
            "proposal": proposal_view,
            "published_from_proposal": false,
            "approvals_namespace": proposal.namespace,
            "parts": parts,
            "approved": approved && removals_approved,
        });
        // A later proposal names its base and lists the parts it removes, outside the digest of
        // the whole and of every part (A37.2).
        if let Some(base_version) = proposal.base_version {
            view["base_version"] = json!(base_version);
            view["base_digest"] = json!(proposal.base_digest);
            view["removed"] = Value::Array(removed);
        }
        Ok(view)
    }

    /// A proposal's parts with the roles that approve each, and the parts it removes (A37.2). For
    /// a later proposal the roles are read from the newest version up to the base that is approved
    /// or was published by an approval (A21.1, A44.6): a part that version has is approved by the
    /// roles it allows for the part, and any other part by those the proposal's approvers give.
    /// With no such version a part the base version has is approved by the roles the base version
    /// allows for it. A removed part is one the base version has and the proposed version does
    /// not, with its base digest and the roles that version allows for it, or the base version
    /// where that version does not have it. A version 1 proposal removes nothing. The third member
    /// is what the proposed version takes from the versions below it (A44.6); nothing for a
    /// version 1.
    async fn proposal_parts(
        &self,
        params: &Params,
        token: &NamespaceToken,
        proposal: &Proposal,
        mut parts: Vec<Value>,
    ) -> Result<(Vec<Value>, Vec<Value>, Carry), RuntimeError> {
        let Some(base_version) = proposal.base_version else {
            return Ok((parts, Vec::new(), Carry::default()));
        };
        let base = self
            .published_type(
                params,
                &proposal.type_id,
                base_version,
                Some(&proposal.namespace),
                token,
            )
            .await?;
        let base_parts =
            crate::definition::contract_parts::project(&base.definition, &base.step_types)
                .map_err(|refusal| params.refused(refusal))?;
        let names: BTreeSet<String> = parts
            .iter()
            .filter_map(|part| part["part"].as_str().map(str::to_owned))
            .collect();
        let states = self
            .version_states(
                params,
                token,
                &proposal.type_id,
                &proposal.namespace,
                &proposal.namespace,
            )
            .await?;
        let carry = Carry::to(&states, proposal.version);
        let source = states
            .iter()
            .rev()
            .filter(|state| state.version <= base_version)
            .find(|state| state.approved || state.proposal.is_some());
        let roles_from = |held: &[Value], name: &Value| {
            held.iter()
                .find(|held| held["part"] == *name)
                .map(|held| held["approvers"].clone())
        };
        for part in &mut parts {
            let roles = match source {
                Some(source) => roles_from(&source.parts, &part["part"]),
                None => roles_from(&base_parts, &part["part"]),
            };
            if let Some(roles) = roles {
                part["approvers"] = roles;
            }
        }
        let base_parts: Vec<Value> = base_parts
            .into_iter()
            .map(|mut held| {
                if let Some(roles) =
                    source.and_then(|source| roles_from(&source.parts, &held["part"]))
                {
                    held["approvers"] = roles;
                }
                held
            })
            .collect();
        let removed = base_parts
            .into_iter()
            .filter(|held| {
                !held["part"]
                    .as_str()
                    .is_some_and(|name| names.contains(name))
            })
            .map(|held| {
                json!({
                    "part": held["part"],
                    "content": held["content"],
                    "digest": held["digest"],
                    "approvers": held["approvers"],
                })
            })
            .collect();
        Ok((parts, removed, carry))
    }

    /// A published version's contract with the approvals of `approvals_namespace`: the namespace
    /// the call writes for a type, the one a proposal is kept in for a proposal (A25.5).
    pub(super) async fn published_contract(
        &self,
        params: &Params,
        token: &NamespaceToken,
        type_id: &str,
        version: i64,
        type_namespace: Option<&str>,
        approvals_namespace: &str,
    ) -> Result<Value, RuntimeError> {
        let mut view = self
            .contract_view(params, type_id, version, type_namespace, token)
            .await?;
        let publishing = view["namespace"].as_str().unwrap_or_default().to_owned();
        // Each part with the roles that may approve it, read with the versions before it
        // (A44.6), and the approvals that count.
        let states = self
            .version_states(params, token, type_id, &publishing, approvals_namespace)
            .await?;
        let index = state_index(&states, type_id, version)?;
        let state = &states[index];
        view["parts"] = Value::Array(state.parts.clone());
        view["approved"] = json!(state.approved);
        view["author"] = json!(state.author);
        view["approvals_namespace"] = json!(approvals_namespace);
        if let Some(id) = &state.proposal {
            view["proposal"] = json!({ "id": id });
        }
        // Read at the call's as_of, the call's time when it gives none.
        let as_of_us = params.time("as_of")?.unwrap_or_else(now_us);
        in_force_view(&mut view, &states, index, as_of_us);
        Ok(view)
    }

    /// A typing item of `operation.record` with the version it names resolved (A15.9): the
    /// namespace that publishes it and its digest. Refused unless the version is approved in the
    /// namespace the operation is written in, and refused when it is published there.
    pub(super) async fn resolve_typing(
        &self,
        params: &Params,
        target: &Target,
        item: Prepared,
        token: &NamespaceToken,
    ) -> Result<Prepared, RuntimeError> {
        let Payload::Typing {
            namespace: named,
            type_id,
            version,
            ..
        } = &item.payload
        else {
            return Err(RuntimeError::Internal(format!(
                "{}: a typing item was expected",
                item.key
            )));
        };
        let (type_id, version) = (type_id.clone(), *version);
        let named = (!named.is_empty()).then(|| named.clone());
        let contract = self
            .published_contract(
                params,
                token,
                &type_id,
                version,
                named.as_deref(),
                target.namespace(),
            )
            .await?;
        let field = |name: &str| {
            contract[name].as_str().map(str::to_owned).ok_or_else(|| {
                RuntimeError::Internal(format!(
                    "the contract of {type_id} v{version} gives no {name}"
                ))
            })
        };
        let publishing = field("namespace")?;
        let digest = field("digest")?;
        if publishing == target.namespace() {
            return Err(params.refused(Refusal::new(
                "instance_in_type_namespace",
                format!(
                    "{type_id} is published in {publishing}, where operation {} is written; an operation is typed from another namespace",
                    target.operation_id()
                ),
            )));
        }
        if contract["approved"] != json!(true) {
            return Err(params.refused(Refusal::new(
                "type_not_approved",
                format!(
                    "{type_id} v{version} of {publishing} is not approved in {}: each of its parts needs an approval that counts there (operation.contract)",
                    target.namespace()
                ),
            )));
        }
        let payload = Payload::Typing {
            namespace: publishing,
            type_id,
            version,
            digest,
        };
        prepare(params, payload, item.key, item.observed_at_us, item.change)
    }

    pub(super) async fn approve(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let type_id = params.str("type")?;
        let version = params
            .opt_i64("version")?
            .ok_or_else(|| params.invalid("version is required"))?;
        let part = params.str("part")?;
        let part_digest = params.str("part_digest")?;
        let role = params.str("role")?;
        let call = Call {
            namespace: token.namespace().as_str().to_owned(),
            actor: token.actor().id.clone(),
            type_id,
            version,
            part,
            part_digest,
            role,
        };
        match params.opt_str("proposal")? {
            Some(id) => {
                if params.opt_value("type_namespace").is_some() {
                    return Err(params.invalid("type_namespace is not given with proposal"));
                }
                self.approve_proposal(&params, registry, token, call, &id)
                    .await
            }
            None => self.approve_published(&params, token, call).await,
        }
    }

    /// An approval of a published version, written in the namespace the call writes (A15.7).
    async fn approve_published(
        &self,
        params: &Params,
        token: &NamespaceToken,
        call: Call,
    ) -> Result<Value, RuntimeError> {
        let type_namespace = params.opt_str("type_namespace")?;
        check_type_namespace_readable(params, token, type_namespace.as_deref())?;
        // A version not yet published is approved through its proposal.
        let mut reader = self.runtime.sql().reader().await?;
        let found = reader
            .query_all(stmt(
                include_str!("../sql/definition-find.sql"),
                vec![
                    text(&call.type_id),
                    text(&visible_namespaces_json(token)),
                    SqlValue::from_opt_text(type_namespace.as_deref()),
                    SqlValue::Integer(call.version),
                ],
            ))
            .await?;
        drop(reader);
        if found.is_empty() {
            return Err(params.refused(Refusal::new(
                "proposal_required",
                format!(
                    "{} v{} is not published in a namespace the call reads; a version not yet published is approved through its proposal",
                    call.type_id, call.version
                ),
            )));
        }
        let view = self
            .contract_view(
                params,
                &call.type_id,
                call.version,
                type_namespace.as_deref(),
                token,
            )
            .await?;
        let publishing = view["namespace"].as_str().unwrap_or_default().to_owned();
        // The roles that may approve each part, read with the versions before it (A44.6).
        let states = self
            .version_states(params, token, &call.type_id, &publishing, &call.namespace)
            .await?;
        let state = &states[state_index(&states, &call.type_id, call.version)?];
        let author = state.author.clone();
        let parts = state.parts.clone();
        let carry = Carry::to(&states, call.version);
        let allowed = find_part(params, &parts, &call.part, &call.part_digest)?;
        let verb = params.verb.clone();
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let list = newest_approver_list(&mut *writer, &call.namespace).await?;
                check_approver(
                    &verb,
                    list,
                    &call.actor,
                    &call.role,
                    &call.part,
                    &allowed,
                    author.as_deref(),
                )?;
                let written = call.write(&mut *writer, None).await?;
                let rows = writer
                    .query_all(approvals_of_type(&call.namespace, &call.type_id))
                    .await?;
                let rows = carried_approvals(&approvals(&rows)?, call.version, &carry);
                let (_, approved) = with_approvals(parts, &rows, author.as_deref());
                let mut reply = call.view(written);
                reply["type_namespace"] = json!(publishing);
                reply["approved"] = json!(approved);
                Ok(boxed(reply))
            })
        });
        let out = self.run_unit(op).await?;
        unit_value(out, &params.verb)
    }

    /// An approval through a version 1 proposal; the one after which every part counts publishes
    /// the candidate through `define`'s path in the same unit (A15.7, A23.1).
    async fn approve_proposal(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        mut call: Call,
        id: &str,
    ) -> Result<Value, RuntimeError> {
        let proposal = self.read_proposal(params, token, id).await?;
        if proposal.namespace != call.namespace {
            return Err(params.refused(Refusal::new(
                "proposal_not_in_write_namespace",
                format!(
                    "proposal {} is kept in {}, not in {}; an approval through a proposal is written where the proposal is",
                    proposal.id, proposal.namespace, call.namespace
                ),
            )));
        }
        if proposal.type_id != call.type_id || proposal.version != call.version {
            return Err(params.refused(Refusal::new(
                "proposal_type_mismatch",
                format!(
                    "proposal {} proposes {} v{}, not {} v{}",
                    proposal.id, proposal.type_id, proposal.version, call.type_id, call.version
                ),
            )));
        }
        check_candidate_digest(params, &proposal)?;
        let (document, held) = self
            .compile_for_read(params, proposal.candidate.clone(), registry, token)
            .await?;
        let parts = document_parts(params, &document, &held)?;
        let (parts, removed, carry) = self.proposal_parts(params, token, &proposal, parts).await?;
        // A removed part is approved by its name and its base digest, in a row that names it
        // removed:<part> (A37.2).
        let is_removed = removed
            .iter()
            .any(|held| held["part"].as_str() == Some(call.part.as_str()));
        let allowed = if is_removed {
            let allowed = find_part(params, &removed, &call.part, &call.part_digest)?;
            call.part = format!("{REMOVED}{}", call.part);
            allowed
        } else {
            find_part(params, &parts, &call.part, &call.part_digest)?
        };
        let base_version = proposal.base_version;
        let targets = crate::graph_write::targets(&document);
        let digest = document
            .operation_types
            .first()
            .map(|compiled| compiled.operation_type.digest.clone())
            .unwrap_or_default();
        // kg cannot review inside this unit, so the proposal's status is the one read here, as
        // late as the call allows: a withdrawal or rejection that commits after this read does
        // not stop the publish (A23.1).
        let status = self.proposal_status(registry, token, &proposal).await?;
        let closed_as = closed(status.as_deref())
            .then(|| status.clone().unwrap_or_else(|| "closed".to_owned()));
        let now = now_us();
        let verb = params.verb.clone();
        let proposer = proposal.proposer.clone();
        let proposal_id = proposal.id.clone();
        let effective_from_us = proposal.effective_from_us;
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                // Published from this proposal already, by an approval that committed first:
                // write nothing and answer with that version, whatever kg's status (A23.1).
                let from = writer
                    .query_all(stmt(
                        include_str!("../sql/definition-from-proposal.sql"),
                        vec![text(&proposal_id)],
                    ))
                    .await?;
                if let Some(row) = from.first() {
                    let list = newest_approver_list(&mut *writer, &call.namespace).await?;
                    check_approver(
                        &verb,
                        list,
                        &call.actor,
                        &call.role,
                        &call.part,
                        &allowed,
                        Some(&proposer),
                    )?;
                    // No row is written for this call: `already_approved` says whether its row
                    // was held already, and the version is approved.
                    let held = call.held(&mut *writer).await?;
                    let mut reply = call.view(false);
                    reply["already_approved"] = json!(held);
                    reply["approved"] = json!(true);
                    reply["proposal"] = json!(proposal_id);
                    reply["published"] = version_view(
                        &call.type_id,
                        col_i64(row, "version")?,
                        &col_text(row, "digest")?,
                    );
                    reply["type_namespace"] = json!(col_text(row, "namespace")?);
                    reply["already_published"] = json!(true);
                    return Ok(boxed(reply));
                }
                if let Some(status) = &closed_as {
                    return Err(refuse(
                        &verb,
                        Refusal::new(
                            "proposal_closed",
                            format!(
                                "proposal {proposal_id} is {status} in kg and publishes nothing"
                            ),
                        ),
                    ));
                }
                // Of two proposals that would publish the type, one publishes (A23.1); of two
                // later proposals from one base, the first to complete publishes (A37.3).
                let versions = writer
                    .query_all(stmt(
                        include_str!("../sql/definition-versions.sql"),
                        vec![text(&call.namespace), text(&call.type_id)],
                    ))
                    .await?;
                let mut newest = None;
                for row in &versions {
                    if col_text(row, "kind")? == "operation_type" {
                        newest = Some(col_i64(row, "version")?);
                        break;
                    }
                }
                match (base_version, newest) {
                    (None, Some(_)) => {
                        return Err(refuse(
                            &verb,
                            Refusal::new(
                                "type_published",
                                format!(
                                    "{} has a published version in {}; proposal {proposal_id} publishes nothing",
                                    call.type_id, call.namespace
                                ),
                            ),
                        ));
                    }
                    (Some(base), newest) if newest != Some(base) => {
                        return Err(refuse(
                            &verb,
                            Refusal::new(
                                "base_version_stale",
                                format!(
                                    "proposal {proposal_id} is proposed against {} v{base}, and the newest version {} publishes is {}; it publishes nothing",
                                    call.type_id,
                                    call.namespace,
                                    newest.map_or_else(|| "none".to_owned(), |version| format!("v{version}"))
                                ),
                            ),
                        ));
                    }
                    _ => {}
                }
                let list = newest_approver_list(&mut *writer, &call.namespace).await?;
                check_approver(
                    &verb,
                    list,
                    &call.actor,
                    &call.role,
                    &call.part,
                    &allowed,
                    Some(&proposer),
                )?;
                let written = call.write(&mut *writer, Some(&proposal_id)).await?;
                let rows = writer
                    .query_all(approvals_of_type(&call.namespace, &call.type_id))
                    .await?;
                let rows = carried_approvals(&approvals(&rows)?, call.version, &carry);
                let (_, approved) = with_approvals(parts, &rows, Some(&proposer));
                let (_, removals_approved) =
                    with_removal_approvals(removed, &rows, Some(&proposer));
                let approved = approved && removals_approved;
                let mut reply = call.view(written);
                reply["proposal"] = json!(proposal_id);
                reply["approved"] = json!(approved);
                reply["published"] = Value::Null;
                if approved {
                    let publisher = Publisher {
                        by: &proposer,
                        proposal: Some(&proposal_id),
                        effective_from_us,
                    };
                    for stored in &document.step_types {
                        if !held_same(&mut *writer, &verb, &call.namespace, stored).await? {
                            insert_definition(
                                &mut *writer,
                                &call.namespace,
                                stored,
                                now,
                                &publisher,
                            )
                            .await?;
                        }
                    }
                    for type_ in &document.operation_types {
                        for stored in type_
                            .step_types
                            .iter()
                            .chain(std::iter::once(&type_.operation_type))
                        {
                            if stored.kind == "step_type"
                                && held_same(&mut *writer, &verb, &call.namespace, stored).await?
                            {
                                continue;
                            }
                            insert_definition(
                                &mut *writer,
                                &call.namespace,
                                stored,
                                now,
                                &publisher,
                            )
                            .await?;
                        }
                    }
                    reply["published"] = version_view(&call.type_id, call.version, &digest);
                }
                Ok(boxed(reply))
            })
        });
        let out = self.run_unit(op).await?;
        let mut reply = unit_value(out, &params.verb)?;
        if !reply["published"].is_null() {
            // The publish has committed and stands whatever the graph write and the settling
            // review do (A2.10, A23.1). An approve that finds the version already published from
            // the proposal writes the graph again, so a stop before that write is mended.
            reply["graph"] = Value::Array(
                crate::graph_write::write_graphs(&self.runtime, registry, token, &targets).await,
            );
            reply["review"] = if status.as_deref() == Some("open") {
                self.settle(registry, token, &proposal).await
            } else {
                Value::Null
            };
        }
        Ok(reply)
    }

    /// The kg `review` that settles a proposal a publish came from (A23.1). Its outcome is
    /// reported, never raised: the publish has committed.
    async fn settle(
        &self,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        proposal: &Proposal,
    ) -> Value {
        match as_caller(
            registry,
            token,
            "review",
            // Named, so the review reads the namespace the proposal is kept in.
            json!({ "id": proposal.id, "decision": "approve", "namespace": proposal.namespace }),
        )
        .await
        {
            Ok(_) => json!({ "sent": true }),
            Err(error) => json!({ "sent": false, "error": error.to_string() }),
        }
    }

    /// The proposal's kg status. For a proposal kg no longer lists, the decision kg's event log
    /// holds for it in the namespace it is kept in (`withdrawn`, `rejected` or `applied`), as
    /// `propose`'s repeat check reads it; none when the log holds none (A23.1).
    async fn proposal_status(
        &self,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        proposal: &Proposal,
    ) -> Result<Option<String>, RuntimeError> {
        let wanted = BTreeSet::from([proposal.id.as_str()]);
        let mut statuses = proposal_statuses(registry, token, &proposal.namespace, &wanted).await?;
        if let Some(status) = statuses.remove(&proposal.id) {
            return Ok(Some(status));
        }
        let Some(kept) = std::iter::once(token.namespace())
            .chain(token.visible_namespaces())
            .find(|namespace| namespace.as_str() == proposal.namespace)
        else {
            return Ok(None);
        };
        let decision = self
            .logged_decision(&token.with_namespace(kept.clone()), &proposal.id)
            .await?;
        Ok(decision.map(str::to_owned))
    }

    /// A proposal read from kg's event log in the namespaces the call reads, the namespace it
    /// writes first. A proposal of this pack is a kg proposal with its `operation_proposals` row in
    /// the namespace kg keeps it in (A23.1): any other is unknown, and the type, version and
    /// candidate digest are the row's.
    async fn read_proposal(
        &self,
        params: &Params,
        token: &NamespaceToken,
        id: &str,
    ) -> Result<Proposal, RuntimeError> {
        let Ok(uuid) = Uuid::parse_str(id) else {
            return Err(proposal_unknown(params, id));
        };
        let id = uuid.to_string();
        let mut namespaces = vec![token.namespace().clone()];
        for namespace in token.visible_namespaces() {
            if !namespaces
                .iter()
                .any(|held| held.as_str() == namespace.as_str())
            {
                namespaces.push(namespace.clone());
            }
        }
        for namespace in namespaces {
            let name = namespace.as_str().to_owned();
            let events = self.runtime.events(&token.with_namespace(namespace))?;
            let page = events
                .query_events(
                    EventFilter {
                        kinds: vec![EventKind::ProposalCreated],
                        payload_proposal_id: Some(uuid),
                        ..Default::default()
                    },
                    PageRequest {
                        offset: 0,
                        limit: 1,
                    },
                )
                .await
                .map_err(RuntimeError::Storage)?;
            if let Some(event) = page.items.into_iter().next() {
                // The row first: a kg proposal no row names is unknown, whatever its note holds.
                let mut reader = self.runtime.sql().reader().await?;
                let row = reader
                    .query_row(stmt(
                        include_str!("../sql/operation-proposal-get.sql"),
                        vec![text(&id)],
                    ))
                    .await?;
                drop(reader);
                let Some(row) = row else {
                    return Err(proposal_unknown(params, &id));
                };
                if col_text(&row, "namespace")? != name {
                    return Err(proposal_unknown(params, &id));
                }
                let mut proposal = parse_proposal(params, &id, &name, &event.payload)?;
                proposal.type_id = col_text(&row, "type_id")?;
                proposal.version = col_i64(&row, "version")?;
                proposal.candidate_digest = col_text(&row, "candidate_digest")?;
                proposal.base_version = super::col_opt_i64(&row, "base_version")?;
                proposal.base_digest = col_opt_text(&row, "base_digest")?;
                return Ok(proposal);
            }
        }
        Err(proposal_unknown(params, &id))
    }

    /// The operation type published from a proposal, as (namespace, version, digest), or none.
    async fn published_from(
        &self,
        proposal: &str,
    ) -> Result<Option<(String, i64, String)>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let row = reader
            .query_row(stmt(
                include_str!("../sql/definition-from-proposal.sql"),
                vec![text(proposal)],
            ))
            .await?;
        drop(reader);
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some((
            col_text(&row, "namespace")?,
            col_i64(&row, "version")?,
            col_text(&row, "digest")?,
        )))
    }
}

impl OperationPack {
    /// The version `conform` reads a proposal as (A15.8, A23.1), with the proposal as `contract`
    /// gives it: the published bytes once a version has been published from it, and before that
    /// the candidate in its change set, open or closed.
    pub(super) async fn proposal_version(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        id: &str,
    ) -> Result<(Value, OperationType, HashMap<String, StepType>), RuntimeError> {
        let proposal = self.read_proposal(params, token, id).await?;
        check_proposal_names(params, &proposal)?;
        let status = self.proposal_status(registry, token, &proposal).await?;
        let proposal_view = json!({
            "id": proposal.id,
            "status": status,
            "closed": closed(status.as_deref()),
            "proposer": proposal.proposer,
            "candidate_digest": proposal.candidate_digest,
        });
        if let Some((namespace, version, _)) = self.published_from(&proposal.id).await? {
            let published = self
                .published_type(params, &proposal.type_id, version, Some(&namespace), token)
                .await?;
            let view = json!({
                "namespace": published.namespace,
                "id": proposal.type_id,
                "version": version,
                "digest": published.digest,
                "proposal": proposal_view,
                "published_from_proposal": true,
            });
            let step_types = published.step_types.into_iter().collect();
            return Ok((view, published.definition, step_types));
        }
        let held = self
            .published_step_types(&proposal.namespace, &step_type_refs(&proposal.candidate))
            .await?;
        let document = compile_document(&proposal.candidate, &held)
            .map_err(|refusal| params.refused(refusal))?;
        let (definition, step_types) = measured_type(params, &document, &held)?;
        let view = json!({
            "namespace": proposal.namespace,
            "id": proposal.type_id,
            "version": proposal.version,
            "digest": proposal.candidate_digest,
            "proposal": proposal_view,
            "published_from_proposal": false,
        });
        Ok((view, definition, step_types))
    }
}

/// The parts of the one operation type a compiled document holds (A21.1).
pub(super) fn document_parts(
    params: &Params,
    document: &Document,
    held: &Available,
) -> Result<Vec<Value>, RuntimeError> {
    let (definition, step_types) = measured_type(params, document, held)?;
    let step_types: BTreeMap<String, StepType> = step_types.into_iter().collect();
    crate::definition::contract_parts::project(&definition, &step_types)
        .map_err(|refusal| params.refused(refusal))
}

/// A `type` or `version` given beside `proposal` names what the proposal proposes.
fn check_proposal_names(params: &Params, proposal: &Proposal) -> Result<(), RuntimeError> {
    let type_id = params.opt_str("type")?;
    let version = params.opt_i64("version")?;
    if type_id.is_some_and(|type_id| type_id != proposal.type_id)
        || version.is_some_and(|version| version != proposal.version)
    {
        return Err(params.refused(Refusal::new(
            "proposal_type_mismatch",
            format!(
                "proposal {} proposes {} v{}",
                proposal.id, proposal.type_id, proposal.version
            ),
        )));
    }
    Ok(())
}

/// One `approve` call: who approves which part of which version, in which role, where.
struct Call {
    namespace: String,
    actor: String,
    type_id: String,
    version: i64,
    part: String,
    part_digest: String,
    role: String,
}

impl Call {
    /// True when the namespace holds this call's approval row already.
    async fn held(&self, writer: &mut dyn khive_storage::SqlWriter) -> StorageResult<bool> {
        let held = writer
            .query_all(stmt(
                include_str!("../sql/approval-held.sql"),
                vec![
                    text(&self.namespace),
                    text(&self.type_id),
                    SqlValue::Integer(self.version),
                    text(&self.part),
                    text(&self.part_digest),
                    text(&self.actor),
                    text(&self.role),
                ],
            ))
            .await?;
        Ok(!held.is_empty())
    }

    /// Write the approval row, or nothing when the same row is held (A15.7). True when written.
    async fn write(
        &self,
        writer: &mut dyn khive_storage::SqlWriter,
        proposal: Option<&str>,
    ) -> StorageResult<bool> {
        if self.held(&mut *writer).await? {
            return Ok(false);
        }
        writer
            .execute(stmt(
                include_str!("../sql/approval-insert.sql"),
                vec![
                    text(&self.namespace),
                    text(&self.type_id),
                    SqlValue::Integer(self.version),
                    text(&self.part),
                    text(&self.part_digest),
                    text(&self.actor),
                    text(&self.role),
                    SqlValue::from_opt_text(proposal),
                    SqlValue::Integer(now_us()),
                ],
            ))
            .await?;
        Ok(true)
    }

    fn view(&self, written: bool) -> Value {
        json!({
            "namespace": self.namespace,
            "type": self.type_id,
            "version": self.version,
            "part": self.part,
            "part_digest": self.part_digest,
            "actor": self.actor,
            "role": self.role,
            "written": written,
            "already_approved": !written,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal(candidate: Value, candidate_digest: String) -> Proposal {
        Proposal {
            id: "proposal-1".to_owned(),
            namespace: "types".to_owned(),
            proposer: "type-author".to_owned(),
            type_id: "sign-off".to_owned(),
            version: 1,
            candidate,
            candidate_digest,
            base_version: None,
            base_digest: None,
            effective_from_us: None,
        }
    }

    // A23.1: a candidate that no longer hashes to the digest propose returned is refused, and the
    // candidate as proposed passes.
    #[test]
    fn a_candidate_that_no_longer_hashes_to_its_digest_is_refused() {
        let params = Params::new("operation.approve", json!({})).expect("params");
        let candidate = json!({"operation_types": [{"id": "sign-off", "version": 1}]});
        let digest = digest_of(&candidate).expect("digest");
        check_candidate_digest(&params, &proposal(candidate.clone(), digest.clone()))
            .expect("the candidate as proposed");

        let mut changed = candidate;
        changed["operation_types"][0]["id"] = json!("sign-off-2");
        let error = check_candidate_digest(&params, &proposal(changed, digest))
            .expect_err("a changed candidate");
        assert!(
            error.to_string().contains("proposal_digest_mismatch"),
            "{error}"
        );
    }
}
