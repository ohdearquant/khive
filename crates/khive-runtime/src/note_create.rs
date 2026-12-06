//! Shared note creation with explicit key-publication order.

use khive_storage::types::{Edge, LinkId, SqlValue};
use khive_storage::{EdgeRelation, SqlStatement};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::atomic_message::{
    prepare_atomic_notes, prepare_atomic_notes_admitted, AtomicNoteOptions, AtomicNoteSpec,
    PreparedAtomicNotes,
};
use crate::atomic_plan::{AffectedRowGuard, PlanStatement};
use crate::atomic_runner::AtomicOpPlan;
use crate::{KhiveRuntime, RuntimeError, RuntimeResult};

/// The effective tags for note creation, retaining their source so writers can
/// preserve the original properties when no top-level override is needed.
pub enum EffectiveCreateTags<'a> {
    TopLevel(&'a [String]),
    Properties(Option<&'a Value>),
}

impl EffectiveCreateTags<'_> {
    /// Project only the selected tags for a kind-specific validator. Property
    /// values remain untyped here; each note kind owns their validation.
    pub fn to_value(&self) -> Value {
        match self {
            Self::TopLevel(tags) => json!(tags),
            Self::Properties(tags) => tags.cloned().unwrap_or(Value::Null),
        }
    }
}

/// Resolve create-tag precedence once for writers and kind hooks.
///
/// Nonempty top-level tags override `properties.tags`; absent, null (already
/// deserialized as `None`), or empty top-level tags preserve that property.
/// This differs from update semantics, where an empty tag array clears tags.
pub fn effective_create_tags<'a>(
    tags: Option<&'a [String]>,
    properties: Option<&'a Value>,
) -> EffectiveCreateTags<'a> {
    match tags {
        Some(tags) if !tags.is_empty() => EffectiveCreateTags::TopLevel(tags),
        _ => EffectiveCreateTags::Properties(properties.and_then(|value| value.get("tags"))),
    }
}

pub(crate) enum KeyPublication {
    AtInsert,
    AfterDependents,
}

pub(crate) const KEY_CLAIM: &str = "memory-key-claim";
pub(crate) const KEYED_ANNOTATION_ENDPOINT: &str = "memory-annotation-endpoint";

pub(crate) enum NoteCreatePrepareError {
    MissingAnnotation(Uuid),
    Other(RuntimeError),
}

impl From<RuntimeError> for NoteCreatePrepareError {
    fn from(error: RuntimeError) -> Self {
        Self::Other(error)
    }
}

impl NoteCreatePrepareError {
    pub(crate) fn into_runtime(self) -> RuntimeError {
        match self {
            Self::MissingAnnotation(target) => {
                RuntimeError::NotFound(format!("create_note annotates target {target} not found"))
            }
            Self::Other(error) => error,
        }
    }
}

pub(crate) async fn prepare_note_create(
    runtime: &KhiveRuntime,
    spec: AtomicNoteSpec<'_>,
    options: AtomicNoteOptions<'_>,
    annotates: &[Uuid],
    publication: KeyPublication,
) -> RuntimeResult<(PreparedAtomicNotes, Vec<Uuid>)> {
    prepare_note_create_classified(runtime, spec, options, annotates, publication)
        .await
        .map_err(NoteCreatePrepareError::into_runtime)
}

pub(crate) async fn prepare_note_create_classified(
    runtime: &KhiveRuntime,
    spec: AtomicNoteSpec<'_>,
    mut options: AtomicNoteOptions<'_>,
    annotates: &[Uuid],
    publication: KeyPublication,
) -> Result<(PreparedAtomicNotes, Vec<Uuid>), NoteCreatePrepareError> {
    if let Some(key) = options.key {
        crate::secret_gate::check_at(key, "note", "key")?;
    }
    for target in annotates {
        if !runtime.substrate_exists_by_id(spec.token, *target).await? {
            return Err(NoteCreatePrepareError::MissingAnnotation(*target));
        }
    }
    // A6 compares the exact derived properties before preparation. Keyed
    // admission needs a separately specified retry representation; preserve
    // its existing equality and reservation-only behavior here.
    let keyed = options.key.is_some();
    let claim_last = match publication {
        KeyPublication::AtInsert => None,
        KeyPublication::AfterDependents => Some(
            options
                .key
                .take()
                .ok_or_else(|| {
                    RuntimeError::InvalidInput("deferred key publication requires a key".into())
                })?
                .to_owned(),
        ),
    };
    let mut prepared = if keyed {
        prepare_atomic_notes(runtime, vec![spec], options).await?
    } else {
        prepare_atomic_notes_admitted(
            runtime,
            vec![spec],
            options,
            crate::secret_gate_finalizer::note_admission::NoteEntryPoint::Create,
        )
        .await?
    };
    let note = &prepared.notes[0];
    let AtomicOpPlan::AddNote(plan) = &mut prepared.plans[0] else {
        return Err(RuntimeError::Internal("expected prepared note creation".into()).into());
    };
    if claim_last.is_some() {
        crate::secret_gate::reject_reserved_secret_gate_property(note.properties.as_ref())?;
        plan.statements[0].statement =
            khive_db::stores::note::note_insert_if_absent_statement(note);
    }
    let mut annotation_ids = Vec::with_capacity(annotates.len());
    for target in annotates {
        let now = chrono::Utc::now();
        let id = Uuid::new_v4();
        let edge = Edge {
            id: LinkId::from(id),
            namespace: note.namespace.clone(),
            source_id: note.id,
            target_id: *target,
            relation: EdgeRelation::Annotates,
            weight: 1.0,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        };
        let mut statement =
            khive_db::stores::graph::edge_insert_only_guarded_by_endpoints_statement(&edge);
        if claim_last.is_some() {
            statement.label = Some(KEYED_ANNOTATION_ENDPOINT.into());
        }
        plan.statements.push(PlanStatement {
            statement,
            guard: Some(AffectedRowGuard::exactly(1)),
        });
        annotation_ids.push(id);
    }
    if let Some(key) = claim_last {
        plan.statements.push(PlanStatement {
            statement: SqlStatement {
                sql: "UPDATE OR IGNORE notes SET key = ?1 WHERE id = ?2 AND namespace = ?3 \
                      AND kind = ?4 AND key IS NULL AND deleted_at IS NULL"
                    .into(),
                params: vec![
                    SqlValue::Text(key),
                    SqlValue::Text(note.id.to_string()),
                    SqlValue::Text(note.namespace.clone()),
                    SqlValue::Text(note.kind.clone()),
                ],
                label: Some(KEY_CLAIM.into()),
            },
            guard: Some(AffectedRowGuard::exactly(1)),
        });
    }
    Ok((prepared, annotation_ids))
}

#[cfg(test)]
#[path = "note_create_tests.rs"]
mod tests;
