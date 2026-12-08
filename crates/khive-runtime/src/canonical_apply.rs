//! Ordered canonical changesets use ordinary atomic plans after writer-local checks.

use std::collections::HashMap;
use std::sync::Arc;

use khive_changeset::{
    CanonicalRecordRef, ChangeSet, CreateTarget, DeleteOp, DeletePreimage, Op, UpdateOp,
    UpdatePatch,
};
use khive_storage::{Edge, Entity, Note, SqlStatement, SqlValue, SqlWriter};
use khive_types::EdgeEndpointRule;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::atomic_runner::{AtomicOpFailure, AtomicOpPlan};
use crate::pack::CanonicalNoteHookLookup;
use crate::{
    EdgeEndpointKind, KhiveRuntime, NamespaceToken, Resolved, RuntimeError, RuntimeResult,
    VerbRegistry,
};

/// Change-set identifiers are `Id128`; runtime records key on `Uuid`. Both carry the same 16 bytes.
fn uuid(id: khive_types::Id128) -> Uuid {
    Uuid::from_bytes(*id.as_bytes())
}

fn id128(id: Uuid) -> khive_types::Id128 {
    khive_types::Id128::from_bytes(*id.as_bytes())
}

mod entities;
pub(crate) use entities::unchanged_entity_assertion_plan;
mod links;
mod notes;
mod projection;
mod restores;
mod rows;

/// An opaque, admitted operation. Only this module can construct its captured state.
#[derive(Clone)]
pub struct CanonicalMutationPlan {
    token: NamespaceToken,
    request_scope: Arc<NamespaceToken>,
    target_id: Uuid,
    now: i64,
    mutation: Mutation,
}

impl std::fmt::Debug for CanonicalMutationPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Preserve the admitted operation's existing fields without formatting caller scope.
        f.debug_struct("CanonicalMutationPlan")
            .field("token", &self.token)
            .field("target_id", &self.target_id)
            .field("now", &self.now)
            .field("mutation", &self.mutation)
            .finish()
    }
}

#[derive(Clone, Debug)]
enum Mutation {
    Create(Box<AtomicOpPlan>),
    Link {
        edge: Edge,
        rules: Vec<EdgeEndpointRule>,
    },
    Entity {
        op: UpdateOp,
        prepared: Box<entities::PreparedEntityUpdate>,
    },
    Note {
        op: UpdateOp,
        prepared: Box<notes::PreparedCanonicalNote>,
        lookup: CanonicalNoteHookLookup,
    },
    Edge {
        op: UpdateOp,
        rules: Vec<EdgeEndpointRule>,
    },
    Delete {
        op: DeleteOp,
        plan: Box<AtomicOpPlan>,
    },
    Restore(DeleteOp),
    Unresolved(Op),
}

#[derive(Clone, Debug)]
enum Record {
    Entity(Entity),
    Note(Note),
    Edge(Edge),
    Event,
}
impl Record {
    fn live(&self) -> bool {
        match self {
            Self::Entity(x) => x.deleted_at.is_none() && x.merged_into.is_none(),
            Self::Note(x) => x.deleted_at.is_none(),
            Self::Edge(x) => x.deleted_at.is_none(),
            Self::Event => true,
        }
    }
    fn resolved(&self) -> Option<Resolved> {
        match self {
            Self::Entity(x) => Some(Resolved::Entity(x.clone())),
            Self::Note(x) => Some(Resolved::Note(x.clone())),
            _ => None,
        }
    }
    fn kind(&self) -> EdgeEndpointKind {
        match self {
            Self::Entity(_) => EdgeEndpointKind::Entity,
            Self::Note(_) => EdgeEndpointKind::Note,
            Self::Edge(_) => EdgeEndpointKind::Edge,
            Self::Event => EdgeEndpointKind::Event,
        }
    }
    fn check_update(&self, op: &UpdateOp) -> Result<(), AtomicOpFailure> {
        let result = match self {
            Self::Entity(x) => {
                // An update never reads keys, so none are read for it.
                let mut live = entity_record(x, Vec::new())?;
                if let khive_changeset::UpdatePreimage::Entity(captured) = op.preimage() {
                    omit_unclaimed_reserved(
                        captured.properties.as_ref(),
                        &mut live.entity.properties,
                    );
                }
                khive_changeset::check_update(op, CanonicalRecordRef::Entity(&live))
            }
            Self::Note(x) => {
                let mut live = projection::note(x).map_err(storage)?;
                if let khive_changeset::UpdatePreimage::Note(captured) = op.preimage() {
                    omit_unclaimed_reserved(captured.properties.as_ref(), &mut live.properties);
                }
                khive_changeset::check_update(op, CanonicalRecordRef::Note(&live))
            }
            Self::Edge(x) => khive_changeset::check_update(
                op,
                CanonicalRecordRef::Edge(&projection::edge(x).map_err(storage)?),
            ),
            Self::Event => return Err(mismatch(uuid(op.target_id()), "substrate")),
        };
        result.map_err(|e| mismatch(uuid(op.target_id()), &e.field_path))
    }
    /// `keys` are the keys the live row holds; only an entity holds any.
    fn check_delete(&self, op: &DeleteOp, keys: Vec<String>) -> Result<(), AtomicOpFailure> {
        let result = match self {
            Self::Entity(x) => khive_changeset::check_delete(
                op,
                CanonicalRecordRef::Entity(&entity_record(x, keys)?),
            ),
            Self::Note(x) => khive_changeset::check_delete(
                op,
                CanonicalRecordRef::Note(&projection::note(x).map_err(storage)?),
            ),
            Self::Edge(x) => khive_changeset::check_delete(
                op,
                CanonicalRecordRef::Edge(&projection::edge(x).map_err(storage)?),
            ),
            Self::Event => return Err(mismatch(uuid(op.target_id), "substrate")),
        };
        result.map_err(|e| mismatch(uuid(op.target_id), &e.field_path))
    }
}

/// The change-set record of stored entity `row`, which holds `keys`: the preimage a delete of
/// it carries, so the delete refuses if the row changed since it was read.
pub fn canonical_entity_record(
    row: &Entity,
    keys: Vec<String>,
) -> RuntimeResult<khive_changeset::EntityRecord> {
    Ok(khive_changeset::EntityRecord {
        entity: projection::entity(row)?,
        keys,
        aliases: row.aliases.clone(),
    })
}

/// The change-set record of stored note `row`: the preimage a delete of it carries, so the
/// delete refuses if the row changed since it was read.
pub fn canonical_note_record(row: &Note) -> RuntimeResult<khive_types::Note> {
    Ok(projection::note(row)?)
}

/// The change-set record of stored edge `row`: the preimage a delete of it carries, so the
/// delete refuses if the row changed since it was read.
pub fn canonical_edge_record(row: &Edge) -> RuntimeResult<khive_types::Link> {
    Ok(projection::edge(row)?)
}

/// The change-set view of a stored entity: its fields, the keys it holds and
/// its aliases with their origins.
fn entity_record(
    row: &Entity,
    keys: Vec<String>,
) -> Result<khive_changeset::EntityRecord, AtomicOpFailure> {
    Ok(khive_changeset::EntityRecord {
        entity: projection::entity(row).map_err(storage)?,
        keys,
        aliases: row.aliases.clone(),
    })
}

/// The keys a live record holds, read on the writer: an entity's held keys,
/// none for any other record.
async fn live_keys(
    writer: &mut dyn SqlWriter,
    live: &Record,
) -> Result<Vec<String>, AtomicOpFailure> {
    match live {
        Record::Entity(row) => rows::held_keys(writer, &row.namespace, row.id)
            .await
            .map_err(storage),
        _ => Ok(Vec::new()),
    }
}

/// Keys taken by the creates prepared so far in one change set, and the
/// entities its earlier operations delete, whose keys those deletes release.
#[derive(Default)]
struct KeyLedger {
    claimed: HashMap<(String, String, String), Uuid>,
    released_by: HashMap<Uuid, Option<PlannedRelease>>,
}

struct PlannedRelease {
    entity: Entity,
    keys: Vec<String>,
}

impl KeyLedger {
    /// Refuse `key` under `kind` as `key_conflict` when an earlier create in
    /// the change set took it, or a live entity holds it that no earlier
    /// operation deletes; otherwise record it as taken by `id`. The refusal
    /// names the key and not the holder.
    async fn claim(
        &mut self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        kind: &str,
        key: &str,
        id: Uuid,
    ) -> RuntimeResult<()> {
        let slot = (
            token.namespace().as_str().to_owned(),
            kind.to_owned(),
            key.to_owned(),
        );
        if self.claimed.contains_key(&slot) {
            return Err(crate::operations::entity_key_conflict(key, None));
        }
        if let Some(holder) = runtime.get_entity_by_key(token, kind, key).await? {
            if !self.released_by.contains_key(&holder.id) {
                return Err(crate::operations::entity_key_conflict(key, None));
            }
        }
        self.claimed.insert(slot, id);
        Ok(())
    }

    /// An entity deleted by an earlier operation gives up its keys, those
    /// held in the store and those a create earlier in the change set took.
    fn release(&mut self, row: &Entity, op: &DeleteOp) {
        let id = row.id;
        let restorable = match &op.preimage {
            DeletePreimage::Entity(expected) if !op.hard => Some(PlannedRelease {
                entity: row.clone(),
                keys: expected.keys.clone(),
            }),
            _ => None,
        };
        self.released_by.insert(id, restorable);
        self.claimed.retain(|_, holder| *holder != id);
    }

    fn restore(&mut self, row: &Entity, keys: &[String]) {
        self.released_by.remove(&row.id);
        for key in keys {
            self.claimed
                .entry((row.namespace.clone(), row.kind.clone(), key.clone()))
                .or_insert(row.id);
        }
    }
}

/// Prepare a bounded canonical changeset without admitting any writer work.
///
/// Schema, count, and unsupported operation checks run before asynchronous preparation.
/// Every constituent is authorized with the applying caller. The returned opaque
/// plans must run together through [`crate::run_atomic_unit`]. The changeset may hold at
/// most [`khive_types::pack::ATOMIC_MAX_OPS_DEFAULT`] operations.
pub async fn prepare_canonical_changeset(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    changeset: &ChangeSet,
) -> RuntimeResult<Vec<AtomicOpPlan>> {
    prepare_canonical_changeset_within(
        runtime,
        registry,
        token,
        changeset,
        khive_types::pack::ATOMIC_MAX_OPS_DEFAULT,
    )
    .await
}

/// [`prepare_canonical_changeset`] with the caller's own operation maximum (ADR-099
/// Amendment 9). The maximum bounds how long the atomic unit holds the writer, so a caller
/// passes one above the default only for a write that cannot be split.
pub async fn prepare_canonical_changeset_within(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    changeset: &ChangeSet,
    max_ops: usize,
) -> RuntimeResult<Vec<AtomicOpPlan>> {
    validate(changeset, max_ops)?;
    let now = chrono::Utc::now().timestamp_micros();
    let mut shadow: HashMap<Uuid, Option<Record>> = HashMap::new();
    let mut plans = Vec::with_capacity(changeset.ops.len());
    let mut hook_links: HashMap<String, (usize, Vec<crate::LinkSpec>)> = HashMap::new();
    let mut keys = KeyLedger::default();
    // Operation tokens narrow visibility; retain the caller scope only for diagnostic disclosure.
    let request_scope = Arc::new(token.clone());
    for (op_index, op) in changeset.ops.iter().enumerate() {
        let prepared: RuntimeResult<AtomicOpPlan> = async {
            let (verb, id, args) = gate_args(op)?;
            let op_token = registry
                .authorize_canonical_operation(token, verb, args.clone(), id)
                .await?;
            let mutation = match op {
                Op::Create(create) => {
                    if shadow.contains_key(&id) {
                        return Err(RuntimeError::InvalidInput(
                            "canonical staged id is reused".into(),
                        ));
                    }
                    // Repeat the immutable owner draft check at this public
                    // runtime boundary, without dispatching create lifecycle hooks.
                    validate_create_owner(registry, create)?;
                    let (record, plan) = match &create.target {
                        CreateTarget::Entity(fields) => {
                            // ADR-221 sections 1 and 2: the key and every alias are
                            // validated and secret-gated before any read.
                            if let Some(key) = &fields.key {
                                crate::operations::validate_entity_key(key)?;
                            }
                            let aliases = crate::EntityAliasChange::replace(&fields.aliases)?;
                            let (mut row, plan) = crate::atomic_prepare::prepare_add_entity_record(
                                runtime,
                                &op_token,
                                &args,
                                Some(id),
                            )
                            .await?;
                            crate::atomic_prepare::canonical_refuse_registry_tags(
                                &row.tags, "create",
                            )?;
                            let plan = if fields.key.is_none() && fields.aliases.is_empty() {
                                plan
                            } else {
                                if let Some(key) = &fields.key {
                                    keys.claim(runtime, &op_token, &row.kind, key, id).await?;
                                }
                                crate::atomic_prepare::canonical_entity_create_plan(
                                    &mut row,
                                    fields.key.as_deref(),
                                    &aliases,
                                )?
                            };
                            (Record::Entity(row), plan)
                        }
                        CreateTarget::Note(_) => {
                            let (row, mut plan) = crate::atomic_prepare::prepare_add_note_record(
                                runtime,
                                &op_token,
                                &args,
                                Some(id),
                            )
                            .await?;
                            if let AtomicOpPlan::AddNote(plan) = &mut plan {
                                if let Some(guard) = &mut plan.note_guard {
                                    guard.use_supersede_read_scope(&request_scope);
                                }
                            }
                            projection::note(&row)?;
                            (Record::Note(row), plan)
                        }
                    };
                    shadow.insert(id, Some(record));
                    Mutation::Create(Box::new(plan))
                }
                Op::Link(link) => {
                    if shadow.contains_key(&id) {
                        return Err(RuntimeError::InvalidInput(
                            "canonical staged id is reused".into(),
                        ));
                    }
                    let source = read_prepare(runtime, &op_token, uuid(link.source), &mut shadow)
                        .await?
                        .ok_or_else(|| RuntimeError::NotFound("canonical link source".into()))?;
                    let target = read_prepare(runtime, &op_token, uuid(link.target), &mut shadow)
                        .await?
                        .ok_or_else(|| RuntimeError::NotFound("canonical link target".into()))?;
                    let rules = runtime.pack_edge_rules();
                    links::endpoints(&source, &target, link.relation, &rules)?;
                    if let (Record::Note(source_note), Record::Note(target_note)) =
                        (&source, &target)
                    {
                        KhiveRuntime::ensure_memory_note_edge_namespace(
                            request_scope.as_ref(),
                            "apply_changeset",
                            op_token.namespace().as_str(),
                            (uuid(link.source), uuid(link.target)),
                            link.relation,
                            source_note,
                            target_note,
                        )?;
                    }
                    let edge = links::draft(link, &source, &target, now)?;
                    if let Record::Note(note) = source {
                        hook_links
                            .entry(note.kind)
                            .or_insert_with(|| (op_index, Vec::new()))
                            .1
                            .push(crate::LinkSpec {
                                namespace: Some(link.namespace.as_str().into()),
                                source_id: uuid(link.source),
                                target_id: uuid(link.target),
                                relation: link.relation,
                                weight: link.weight,
                                metadata: edge.metadata.clone(),
                                resurrect: false,
                            });
                    }
                    shadow.insert(id, Some(Record::Edge(edge.clone())));
                    Mutation::Link { edge, rules }
                }
                Op::Update(update) => {
                    reject_note_alias(update)?;
                    let current = read_prepare(runtime, &op_token, id, &mut shadow).await?;
                    match (update.patch(), current) {
                        (UpdatePatch::Entity(_), Some(Record::Entity(row))) => {
                            let prepared =
                                entities::prepare(runtime, &op_token, row, update).await?;
                            shadow.insert(id, Some(Record::Entity(prepared.projected(now)?)));
                            Mutation::Entity {
                                op: update.clone(),
                                prepared: Box::new(prepared),
                            }
                        }
                        (UpdatePatch::Note(_), Some(Record::Note(row))) => {
                            reject_note_alias(update)?;
                            let prepared =
                                notes::prepare(runtime, registry, &op_token, row, update).await?;
                            shadow.insert(id, Some(Record::Note(prepared.projected(now)?)));
                            Mutation::Note {
                                op: update.clone(),
                                prepared: Box::new(prepared),
                                lookup: registry.canonical_note_hook_lookup(),
                            }
                        }
                        (UpdatePatch::Edge(patch), Some(Record::Edge(mut row))) => {
                            if let Some(relation) = patch.relation {
                                if row.source_id == row.target_id {
                                    return Err(RuntimeError::InvalidInput(
                                        "self-loop edges are not allowed".into(),
                                    ));
                                }
                                let source =
                                    read_prepare(runtime, &op_token, row.source_id, &mut shadow)
                                        .await?
                                        .ok_or_else(|| {
                                            RuntimeError::NotFound("edge source".into())
                                        })?;
                                let target =
                                    read_prepare(runtime, &op_token, row.target_id, &mut shadow)
                                        .await?
                                        .ok_or_else(|| {
                                            RuntimeError::NotFound("edge target".into())
                                        })?;
                                links::validate_updated_relation(
                                    request_scope.as_ref(),
                                    &row,
                                    relation,
                                    &source,
                                    &target,
                                    &runtime.pack_edge_rules(),
                                )?;
                                row.relation = relation;
                            }
                            if let Some(weight) = patch.weight {
                                crate::operations::validate_edge_weight(weight)?;
                                row.weight = weight;
                            }
                            let (source_id, target_id) =
                                crate::operations::canonical_edge_endpoints(
                                    row.relation,
                                    row.source_id,
                                    row.target_id,
                                );
                            row.source_id = source_id;
                            row.target_id = target_id;
                            let next = row
                                .updated_at
                                .timestamp_micros()
                                .checked_add(1)
                                .ok_or_else(|| {
                                    RuntimeError::InvalidInput("edge revision exhausted".into())
                                })?;
                            row.updated_at = chrono::DateTime::from_timestamp_micros(now.max(next))
                                .ok_or_else(|| {
                                    RuntimeError::InvalidInput("invalid edge revision".into())
                                })?;
                            shadow.insert(id, Some(Record::Edge(row)));
                            Mutation::Edge {
                                op: update.clone(),
                                rules: runtime.pack_edge_rules(),
                            }
                        }
                        _ => Mutation::Unresolved(op.clone()),
                    }
                }
                Op::Delete(delete) => {
                    reject_delete_alias(delete)?;
                    let current = read_prepare(runtime, &op_token, id, &mut shadow).await?;
                    if let Some(Record::Entity(row)) = &current {
                        keys.release(row, delete);
                    }
                    let plan = match current {
                        Some(Record::Entity(row)) => Some(
                            crate::atomic_prepare::prepare_delete_from_snapshot(
                                runtime,
                                &op_token,
                                &args,
                                None,
                                Some(Resolved::Entity(row)),
                            )
                            .await?,
                        ),
                        Some(Record::Note(row)) => {
                            registry
                                .validate_note_delete_hook(runtime, &op_token, &row, delete.hard)
                                .await?;
                            Some(
                                crate::atomic_prepare::prepare_delete_from_snapshot(
                                    runtime,
                                    &op_token,
                                    &args,
                                    None,
                                    Some(Resolved::Note(row)),
                                )
                                .await?,
                            )
                        }
                        Some(Record::Edge(row)) => Some(
                            crate::atomic_prepare::prepare_delete_edge(
                                &op_token,
                                id,
                                row,
                                delete.hard,
                                &format!("{}:{}", op_token.actor().kind, op_token.actor().id),
                            )
                            .await?,
                        ),
                        _ => None,
                    };
                    shadow.insert(id, None);
                    match plan {
                        Some(plan) => Mutation::Delete {
                            op: delete.clone(),
                            plan: Box::new(plan),
                        },
                        None => Mutation::Unresolved(op.clone()),
                    }
                }
                Op::Restore(restore) => {
                    let DeletePreimage::Entity(expected) = restore.record() else {
                        unreachable!("validated before prepare");
                    };
                    let captured = DeleteOp {
                        target_id: restore.target_id(),
                        hard: false,
                        preimage: restore.record().clone(),
                    };
                    let projected_release = keys.released_by.get(&id).and_then(Option::as_ref);
                    let tombstone = if let Some(release) = projected_release {
                        let mut row = release.entity.clone();
                        row.deleted_at = Some(now);
                        row.version = row.version.checked_add(1).ok_or_else(|| {
                            RuntimeError::InvalidInput("entity version overflow".into())
                        })?;
                        row
                    } else {
                        let Some(Record::Entity(row)) =
                            read_prepare(runtime, &op_token, id, &mut shadow).await?
                        else {
                            return Err(RuntimeError::NotFound(id.to_string()));
                        };
                        row
                    };
                    let row = restores::prepare(
                        runtime,
                        &op_token,
                        tombstone,
                        &captured,
                        projected_release.map(|release| release.keys.as_slice()),
                        now,
                    )
                    .await?;
                    keys.restore(&row, &expected.keys);
                    shadow.insert(id, Some(Record::Entity(row)));
                    Mutation::Restore(captured)
                }
                Op::Merge(_) => unreachable!("validated before prepare"),
            };
            Ok(AtomicOpPlan::Canonical(Box::new(CanonicalMutationPlan {
                token: op_token,
                request_scope: Arc::clone(&request_scope),
                target_id: id,
                now,
                mutation,
            })))
        }
        .await;
        plans.push(prepared.map_err(|source| RuntimeError::CanonicalAdmission {
            op_index,
            source: Box::new(source),
        })?);
    }
    // Preserve the owner hook's batch view so cycles spanning several links
    // are checked together, including links from earlier staged notes.
    for (kind, (op_index, specs)) in hook_links {
        if let Some(hook) = registry.find_kind_hook(&kind) {
            hook.validate_links(runtime, token, &specs)
                .await
                .map_err(|source| RuntimeError::CanonicalAdmission {
                    op_index,
                    source: Box::new(source),
                })?;
        }
    }
    Ok(plans)
}

fn validate(changeset: &ChangeSet, max: usize) -> RuntimeResult<()> {
    if changeset.envelope.schema_version != khive_changeset::CURRENT_SCHEMA_VERSION {
        return Err(RuntimeError::InvalidInput(
            "unsupported canonical schema_version".into(),
        ));
    }
    if changeset.ops.len() > max {
        return Err(RuntimeError::InvalidInput(format!(
            "canonical changeset has {} operations; maximum is {max}",
            changeset.ops.len()
        )));
    }
    for (op_index, op) in changeset.ops.iter().enumerate() {
        match op {
            Op::Restore(restore) if !matches!(restore.record(), DeletePreimage::Entity(_)) => {
                return Err(RuntimeError::CanonicalUnsupportedOperation {
                    op_index,
                    operation: "restore",
                });
            }
            Op::Merge(_) => {
                return Err(RuntimeError::CanonicalAdmission {
                    op_index,
                    source: Box::new(RuntimeError::InvalidInput(
                        "KnownUnimplemented: canonical merge".into(),
                    )),
                });
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_create_owner(
    registry: &VerbRegistry,
    create: &khive_changeset::CreateOp,
) -> RuntimeResult<()> {
    match &create.target {
        CreateTarget::Entity(fields) => {
            if let Some(hook) = registry.find_kind_hook(fields.entity_kind.name()) {
                hook.validate_proposal_entity(&khive_types::EntityDraft {
                    kind: fields.entity_kind.name().into(),
                    name: fields.name.clone(),
                    description: fields.description.clone(),
                    properties: Some(serde_json::to_value(&fields.properties).map_err(|_| {
                        RuntimeError::InvalidInput("invalid canonical properties".into())
                    })?),
                    tags: fields.tags.clone(),
                })?;
            }
        }
        CreateTarget::Note(fields) => {
            if let Some(hook) = registry.find_kind_hook(&fields.note_kind) {
                hook.validate_proposal_note(&khive_types::NoteDraft {
                    kind: fields.note_kind.clone(),
                    content: fields.content.clone(),
                    name: None,
                    properties: Some(serde_json::to_value(&fields.properties).map_err(|_| {
                        RuntimeError::InvalidInput("invalid canonical properties".into())
                    })?),
                })?;
            }
        }
    }
    Ok(())
}

fn gate_args(op: &Op) -> RuntimeResult<(&'static str, Uuid, Value)> {
    Ok(match op {
        Op::Create(x) => {
            let mut args = match &x.target {
                CreateTarget::Entity(e) => {
                    let mut args = json!({"kind":e.entity_kind.name(),"name":e.name,"description":e.description,
                "entity_type":e.entity_type,"properties":e.properties,"tags":e.tags});
                    if let Some(key) = &e.key {
                        args["key"] = json!(key);
                    }
                    if !e.aliases.is_empty() {
                        args["aliases"] = json!(e.aliases);
                    }
                    args
                }
                CreateTarget::Note(n) => {
                    if n.properties.contains_key("tags") {
                        return Err(RuntimeError::InvalidInput(
                            "canonical note properties contain tags storage alias".into(),
                        ));
                    }
                    let mut properties = serde_json::to_value(&n.properties)
                        .map_err(|_| RuntimeError::InvalidInput("invalid properties".into()))?;
                    if !n.tags.is_empty() {
                        properties["tags"] = json!(n.tags);
                    }
                    json!({"kind":n.note_kind,"content":n.content,"properties":properties,"salience":n.salience,"decay_factor":n.decay_factor})
                }
            };
            args["namespace"] = json!(x.namespace.as_str());
            ("create", uuid(x.id), args)
        }
        Op::Link(x) => (
            "link",
            uuid(x.id),
            json!({"namespace":x.namespace.as_str(),"source_id":x.source,"target_id":x.target,
            "relation":x.relation,"weight":x.weight,"metadata":x.properties}),
        ),
        Op::Update(x) => {
            let mut args = serde_json::to_value(x.patch())
                .map_err(|_| RuntimeError::InvalidInput("invalid canonical patch".into()))?;
            args.as_object_mut()
                .expect("typed patch is an object")
                .remove("target");
            args["id"] = json!(x.target_id());
            ("update", uuid(x.target_id()), args)
        }
        Op::Delete(x) => (
            "delete",
            uuid(x.target_id),
            json!({"id":x.target_id,"hard":x.hard}),
        ),
        Op::Restore(op) => (
            "restore",
            uuid(op.target_id()),
            json!({"id":op.target_id()}),
        ),
        Op::Merge(_) => {
            return Err(RuntimeError::InvalidInput(
                "KnownUnimplemented: canonical merge".into(),
            ))
        }
    })
}

async fn read_prepare(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    id: Uuid,
    shadow: &mut HashMap<Uuid, Option<Record>>,
) -> RuntimeResult<Option<Record>> {
    if let Some(row) = shadow.get(&id) {
        return Ok(row.clone());
    }
    let row = match runtime.resolve_by_id_including_deleted(token, id).await? {
        Some(Resolved::Entity(x)) => Some(Record::Entity(x)),
        Some(Resolved::Note(x)) => Some(Record::Note(x)),
        Some(Resolved::Event(_)) => Some(Record::Event),
        Some(Resolved::PackRecord { .. }) => {
            return Err(RuntimeError::InvalidInput(
                "pack-private record is not a canonical target".into(),
            ))
        }
        None => runtime
            .get_edge_including_deleted(token, id)
            .await?
            .map(Record::Edge),
    };
    shadow.insert(id, row.clone());
    Ok(row)
}

pub(crate) async fn materialize(
    writer: &mut dyn SqlWriter,
    plan: &CanonicalMutationPlan,
) -> Result<AtomicOpPlan, AtomicOpFailure> {
    let id = plan.target_id;
    match &plan.mutation {
        Mutation::Create(ordinary) => {
            identity_absent(writer, id).await?;
            Ok((**ordinary).clone())
        }
        Mutation::Link { edge, rules } => {
            identity_absent(writer, id).await?;
            links::materialize(
                writer,
                &plan.token,
                plan.request_scope.as_ref(),
                edge,
                rules,
            )
            .await
        }
        mutation => {
            let live = read_writer(writer, id)
                .await?
                .ok_or_else(|| mismatch(id, "id"))?;
            match mutation {
                Mutation::Entity { op, prepared } => {
                    live.check_update(op)?;
                    if !live.live() {
                        return Err(failure("canonical update target is not live"));
                    }
                    let Record::Entity(row) = live else {
                        return Err(mismatch(id, "substrate"));
                    };
                    entities::materialize(&plan.token, row, prepared, plan.now)
                }
                Mutation::Note {
                    op,
                    prepared,
                    lookup,
                } => {
                    live.check_update(op)?;
                    if !live.live() {
                        return Err(failure("canonical update target is not live"));
                    }
                    let Record::Note(row) = live else {
                        return Err(mismatch(id, "substrate"));
                    };
                    let has_owner = lookup.has_hook(&row.kind);
                    let snapshot = prepared.snapshot();
                    if has_owner != prepared.prepared_with_owner()
                        || has_owner
                            && (row.updated_at != snapshot.updated_at
                                || row.deleted_at != snapshot.deleted_at
                                || row.version != snapshot.version)
                    {
                        return Err(AtomicOpFailure::OwnerSnapshotConflict {
                            target_id: id,
                            kind: row.kind,
                        });
                    }
                    notes::materialize(&plan.token, &plan.request_scope, row, prepared, plan.now)
                }
                Mutation::Edge { op, rules } => {
                    live.check_update(op)?;
                    if !live.live() {
                        return Err(failure("canonical update target is not live"));
                    }
                    let Record::Edge(mut row) = live else {
                        return Err(mismatch(id, "substrate"));
                    };
                    let UpdatePatch::Edge(patch) = op.patch() else {
                        return Err(mismatch(id, "substrate"));
                    };
                    let old_updated = row.updated_at;
                    let old_deleted = row.deleted_at;
                    let mut changed = Vec::new();
                    if let Some(relation) = patch.relation {
                        if row.source_id == row.target_id {
                            return Err(failure("self-loop edges are not allowed"));
                        }
                        let source = read_writer(writer, row.source_id)
                            .await?
                            .ok_or_else(|| failure("edge source is missing"))?;
                        let target = read_writer(writer, row.target_id)
                            .await?
                            .ok_or_else(|| failure("edge target is missing"))?;
                        links::validate_updated_relation(
                            plan.request_scope.as_ref(),
                            &row,
                            relation,
                            &source,
                            &target,
                            rules,
                        )
                        .map_err(|e| failure(e.to_string()))?;
                        row.relation = relation;
                        changed.push("relation");
                    }
                    if let Some(weight) = patch.weight {
                        row.weight = weight;
                        changed.push("weight");
                    }
                    crate::atomic_prepare::prepare_update_edge_plan(
                        &plan.token,
                        id,
                        row,
                        old_updated,
                        old_deleted,
                        changed,
                        plan.now,
                    )
                    .map_err(|e| failure(e.to_string()))
                }
                Mutation::Delete { op, plan: ordinary } => {
                    let keys = live_keys(writer, &live).await?;
                    live.check_delete(op, keys)?;
                    Ok((**ordinary).clone())
                }
                Mutation::Restore(expected) => {
                    let Record::Entity(row) = live else {
                        return Err(mismatch(id, "substrate"));
                    };
                    restores::materialize(writer, &plan.token, row, expected, plan.now).await
                }
                Mutation::Unresolved(Op::Update(op)) => {
                    live.check_update(op)?;
                    Err(failure("canonical target changed after preparation"))
                }
                Mutation::Unresolved(Op::Delete(op)) => {
                    let keys = live_keys(writer, &live).await?;
                    live.check_delete(op, keys)?;
                    Err(failure("canonical target changed after preparation"))
                }
                _ => Err(failure("invalid canonical mutation plan")),
            }
        }
    }
}

async fn identity_absent(writer: &mut dyn SqlWriter, id: Uuid) -> Result<(), AtomicOpFailure> {
    let rows = writer
        .query_all(
            SqlStatement::new(
                include_str!("../sql/canonical_identity_exists.sql"),
                vec![SqlValue::Text(id.to_string())],
            )
            .labelled("canonical-id-collision"),
        )
        .await
        .map_err(storage)?;
    if rows.is_empty() {
        Ok(())
    } else {
        Err(failure("canonical staged id already exists"))
    }
}
async fn read_writer(
    writer: &mut dyn SqlWriter,
    id: Uuid,
) -> Result<Option<Record>, AtomicOpFailure> {
    let entity = rows::entity(writer, id).await.map_err(storage)?;
    let note = rows::note(writer, id).await.map_err(storage)?;
    let edge = rows::edge(writer, id).await.map_err(storage)?;
    if usize::from(entity.is_some()) + usize::from(note.is_some()) + usize::from(edge.is_some()) > 1
    {
        return Err(failure("canonical record identity is ambiguous"));
    }
    if let Some(row) = entity {
        return Ok(Some(Record::Entity(row)));
    }
    if let Some(row) = note {
        return Ok(Some(Record::Note(row)));
    }
    if let Some(row) = edge {
        return Ok(Some(Record::Edge(row)));
    }
    let events = writer
        .query_all(
            SqlStatement::new(
                include_str!("../sql/canonical_event_exists.sql"),
                vec![SqlValue::Text(id.to_string())],
            )
            .labelled("canonical-event-endpoint"),
        )
        .await
        .map_err(storage)?;
    Ok((!events.is_empty()).then_some(Record::Event))
}
/// ADR-115 §4 applied to a W1 property preimage, the same rule as the incoming map: a captured
/// map that omits a reserved key makes no claim about it, so the live value leaves the
/// comparison; a captured reserved value is compared like any other key.
fn omit_unclaimed_reserved(
    captured: Option<&std::collections::BTreeMap<String, khive_types::PropertyValue>>,
    live: &mut std::collections::BTreeMap<String, khive_types::PropertyValue>,
) {
    if let Some(captured) = captured {
        for key in crate::secret_gate::RESERVED_PROPERTY_KEYS {
            if !captured.contains_key(key) {
                live.remove(key);
            }
        }
    }
}
fn mismatch(target_id: Uuid, field_path: &str) -> AtomicOpFailure {
    AtomicOpFailure::PreimageMismatch {
        target_id,
        field_path: field_path.into(),
    }
}
fn storage(error: khive_storage::StorageError) -> AtomicOpFailure {
    failure(error.to_string())
}
fn failure(message: impl Into<String>) -> AtomicOpFailure {
    AtomicOpFailure::SqlError {
        statement_label: Some("canonical-materialize".into()),
        message: message.into(),
    }
}
fn reject_note_alias(op: &UpdateOp) -> RuntimeResult<()> {
    let conflict = matches!(op.patch(),UpdatePatch::Note(p) if p.properties.as_ref().is_some_and(|m|m.contains_key("tags")))
        || matches!(op.preimage(),khive_changeset::UpdatePreimage::Note(p) if p.properties.as_ref().is_some_and(|m|m.contains_key("tags")));
    if conflict {
        return Err(RuntimeError::InvalidInput(
            "canonical note properties contain tags storage alias".into(),
        ));
    }
    Ok(())
}
fn reject_delete_alias(op: &DeleteOp) -> RuntimeResult<()> {
    if matches!(&op.preimage,khive_changeset::DeletePreimage::Note(n) if n.properties.contains_key("tags"))
    {
        return Err(RuntimeError::InvalidInput(
            "canonical note properties contain tags storage alias".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod max_ops_tests;
#[cfg(test)]
mod reserved_property_tests;
#[cfg(test)]
mod tests;
