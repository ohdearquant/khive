//! Store access for the forms verbs: a snapshot of the forms graph for reads,
//! and one transaction for every write.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use khive_changeset::{
    ChangeSet, CreateOp, CreateTarget, DeleteOp, DeletePreimage, EntityCreateFields, EntityPatch,
    EntityPreimage, Envelope, LinkOp, NoteCreateFields, Op, UpdateOp, UpdatePatch, UpdatePreimage,
};
use khive_runtime::{
    canonical_edge_record, canonical_entity_record, canonical_note_record, AtomicOpFailure,
    AtomicRunOutcome, EdgeListFilter, KhiveRuntime, NamespaceToken, RuntimeError, VerbRegistry,
    ENTITY_KEY_ABSENCE_LABEL, ENTITY_KEY_ADD_HELD_LABEL,
};
use khive_storage::types::SqlValue;
use khive_storage::{Edge, Entity, EntityFilter, Note};
use khive_types::{
    Details, EdgeRelation, EntityKind, Id128, KhiveError, Namespace, PropertyValue, Timestamp,
};
use serde_json::{Map, Value};
use uuid::Uuid;

#[cfg(test)]
mod graph_tests;

use crate::text::normalize;
use crate::vocab::{
    self, DOCUMENT_TYPE, FIELD, FIELD_VALUE, FORM, FORM_ISSUER, FORM_ITEM, FORM_RULE, FORM_SECTION,
    FORM_SUBJECT, FORM_TERM,
};

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

const ENTITY_PAGE: u32 = 500;

/// How many forms graphs this process has loaded. A test reads it before and after a call to
/// count the loads the call made (ADR-222 A22.3).
static GRAPH_LOADS: AtomicU64 = AtomicU64::new(0);

/// The number of forms graphs this process has loaded so far.
pub fn graph_loads() -> u64 {
    GRAPH_LOADS.load(Ordering::Relaxed)
}

/// The relations the forms graph is drawn with.
pub(crate) const GRAPH_RELATIONS: [EdgeRelation; 8] = [
    EdgeRelation::Contains,
    EdgeRelation::VariantOf,
    EdgeRelation::LinksTo,
    EdgeRelation::CompetesWith,
    EdgeRelation::ComposedWith,
    EdgeRelation::Precedes,
    EdgeRelation::DependsOn,
    EdgeRelation::Enables,
];

pub(crate) fn invalid(message: impl Into<String>) -> RuntimeError {
    RuntimeError::InvalidInput(message.into())
}

/// A string or a number, as text; anything else is absent.
pub(crate) fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The entity's properties as an object, empty when it has none.
pub(crate) fn props(entity: &Entity) -> Map<String, Value> {
    match &entity.properties {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

pub(crate) fn prop<'a>(entity: &'a Entity, key: &str) -> Option<&'a Value> {
    entity.properties.as_ref()?.get(key)
}

/// A string or number property as non-blank text.
pub(crate) fn prop_text(entity: &Entity, key: &str) -> Option<String> {
    prop(entity, key).and_then(nonblank_scalar)
}

fn nonblank_scalar(value: &Value) -> Option<String> {
    scalar(value).filter(|text| !text.trim().is_empty())
}

/// The strings of a list value; absent or other shapes read as empty.
pub(crate) fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn aliases(entity: &Entity) -> Vec<String> {
    strings(prop(entity, "aliases"))
}

/// A general field keeps a shared wording and contains the fields it may mean.
pub(crate) fn is_general(entity: &Entity) -> bool {
    prop(entity, "general").and_then(Value::as_bool) == Some(true)
}

pub(crate) fn type_of(entity: &Entity) -> &str {
    entity.entity_type.as_deref().unwrap_or("")
}

/// Every wording that names a field: its canonical name and its aliases, folded.
pub(crate) fn wordings(entity: &Entity) -> Vec<String> {
    let mut out = vec![normalize(&entity.name)];
    for alias in aliases(entity) {
        let folded = normalize(&alias);
        if !out.contains(&folded) {
            out.push(folded);
        }
    }
    out
}

pub(crate) fn definition(entity: &Entity) -> Option<String> {
    prop_text(entity, "definition").or_else(|| entity.description.clone())
}

/// The printed label of a section or item.
pub(crate) fn label(entity: &Entity) -> String {
    prop_text(entity, "label").unwrap_or_else(|| entity.name.clone())
}

/// The premises a rule could not bind when it was loaded: each a field wording
/// and an optional value name, waiting for that wording to be decided.
pub(crate) fn pending_premises(rule: &Entity) -> Vec<(String, Option<String>)> {
    if let Some(groups) = prop(rule, "premise_groups") {
        return groups
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|leaf| {
                let pending = leaf.get("pending")?;
                Some((
                    pending.get("field")?.as_str()?.to_owned(),
                    pending
                        .get("value")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                ))
            })
            .collect();
    }
    prop(rule, "premises_pending")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|entry| {
                    let field = entry.get("field")?.as_str()?.to_owned();
                    let value = entry
                        .get("value")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Some((field, value))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One pending premise as a rule stores it.
pub(crate) fn pending_premise(field: &str, value: Option<&str>) -> Value {
    match value {
        Some(value) => serde_json::json!({"field": field, "value": value}),
        None => serde_json::json!({"field": field}),
    }
}

/// What joins a form id to its revision in a form key and in every
/// `form_id@revision` a caller writes.
pub(crate) const FORM_KEY_SEPARATOR: char = '@';

/// The content key of one form revision.
pub(crate) fn form_key(form_id: &str, revision: &str) -> String {
    format!("form:{form_id}{FORM_KEY_SEPARATOR}{revision}")
}

/// The ADR-221 claim for a form's checked content key.
pub(crate) fn form_revision_entity_key(key: &str) -> Result<String, RuntimeError> {
    let revision = key
        .strip_prefix("form:")
        .ok_or_else(|| invalid(format!("{key:?} is not a form revision key")))?;
    Ok(format!("forms/form/{revision}"))
}

/// The ADR-221 claim a document type holds on the id its documents give it,
/// so that two loads that read the namespace at once make it once.
pub(crate) fn document_type_entity_key(document_type_id: &str) -> String {
    format!("forms/document_type/{document_type_id}")
}

/// The ADR-221 claim an issuer holds on its folded name, for the same reason.
pub(crate) fn issuer_entity_key(name: &str) -> String {
    format!("forms/issuer/{}", normalize(name))
}

/// The content key of one document type.
pub(crate) fn document_type_key(document_type_id: &str) -> String {
    format!("document_type:{document_type_id}")
}

/// What a line does with its field: `asks` (the default), `states`,
/// `requires` or `computes`.
pub(crate) fn line_relation(item: &Entity) -> String {
    prop_text(item, "relation").unwrap_or_else(|| "asks".to_owned())
}

/// Whether a line states its field rather than asking for it.
pub(crate) fn is_stating(item: &Entity) -> bool {
    line_relation(item) == "states"
}

/// The ADR-221 key a field holds for one of its names in a vocabulary
/// (ADR-222 A2.5). The forms pack writes these keys; other packs read them.
pub(crate) fn field_name_key(vocabulary: &str, name: &str) -> String {
    format!("forms/{}/field/{}", normalize(vocabulary), normalize(name))
}

/// The prefix of a wording's claim.
pub(crate) const WORDING_KEY_PREFIX: &str = "forms/wording/";

/// The ADR-221 claim a field holds on a wording it was given, as its name or
/// as an alias, so that two writes that read the namespace at once cannot
/// give one wording to two fields. The claim stays with the field when the
/// wording later leaves it.
pub(crate) fn wording_key(wording: &str) -> String {
    format!("{WORDING_KEY_PREFIX}{}", normalize(wording))
}

/// The (vocabulary, name) pairs a field is known by, as its properties hold
/// them.
pub(crate) fn known_as_of(field: &Entity) -> Vec<(String, String)> {
    known_as_pairs(prop(field, "known_as"))
}

/// The (vocabulary, name) pairs of a stored `known_as` value.
pub(crate) fn known_as_pairs(value: Option<&Value>) -> Vec<(String, String)> {
    value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|entry| {
                    Some((
                        entry.get("vocabulary")?.as_str()?.to_owned(),
                        entry.get("name")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The `known_as` property a field stores for these pairs.
pub(crate) fn known_as_value(pairs: &[(String, String)]) -> Value {
    Value::Array(
        pairs
            .iter()
            .map(|(vocabulary, name)| serde_json::json!({"vocabulary": vocabulary, "name": name}))
            .collect(),
    )
}

/// Whether a document type is an outside system's record schema.
pub(crate) fn is_system(document_type: &Entity) -> bool {
    prop(document_type, "system").and_then(Value::as_bool) == Some(true)
}

pub(crate) fn quoted_names(entities: &[&Entity]) -> String {
    entities
        .iter()
        .map(|e| format!("\"{}\"", e.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The key shared by export and replay. A field value takes its prefix from its parent.
pub(crate) fn node_content_key<'a>(
    entity_type: &str,
    name: &str,
    text: impl Fn(&str) -> Option<String>,
    parent_field_name: impl FnOnce() -> Option<&'a str>,
) -> Option<String> {
    let label = || text("label").unwrap_or_else(|| name.to_owned());
    Some(match entity_type {
        FORM_ISSUER => format!("issuer:{}", normalize(name)),
        FORM => form_key(&text("form_id")?, &text("revision")?),
        FORM_SECTION => format!("{}/section:{}", text("form_key")?, normalize(&label())),
        FORM_ITEM => format!(
            "{}/item:{}:{}",
            text("form_key")?,
            text("order")?,
            normalize(&label())
        ),
        FIELD => format!("field:{}", normalize(name)),
        FIELD_VALUE => format!(
            "field:{}/value:{}",
            normalize(parent_field_name()?),
            normalize(name)
        ),
        FORM_RULE if text("origin").as_deref() == Some("learned") => format!(
            "{}/learned-rule:{}",
            text("form_key")?,
            normalize(&text("text").unwrap_or_else(|| name.to_owned()))
        ),
        FORM_RULE => format!(
            "{}/rule:{}:{}",
            text("form_key")?,
            text("source_page")?,
            normalize(&text("text").unwrap_or_else(|| name.to_owned()))
        ),
        FORM_SUBJECT => format!(
            "{}/subject:{}",
            text("form_key")?,
            normalize(&text("subject_id")?)
        ),
        FORM_TERM => format!("term:{}:{}", text("list")?, normalize(name)),
        DOCUMENT_TYPE => document_type_key(&text("document_type_id")?),
        _ => return None,
    })
}

/// What one `forms.load` names, for [`Graph::load_for_document`].
pub(crate) struct DocumentReads {
    /// Every text the document holds, folded.
    wordings: HashSet<String>,
    /// Every text the document holds that is an id.
    ids: HashSet<Uuid>,
    /// The ids of the document types the document names.
    document_types: Vec<String>,
}

impl DocumentReads {
    /// The reads of `document`: every text it holds, at any depth, and `document_types`.
    pub(crate) fn new(document: &Value, document_types: Vec<String>) -> Self {
        let mut reads = Self {
            wordings: HashSet::new(),
            ids: HashSet::new(),
            document_types,
        };
        let mut pending = vec![document];
        while let Some(value) = pending.pop() {
            match value {
                Value::String(text) => {
                    if let Ok(id) = Uuid::parse_str(text) {
                        reads.ids.insert(id);
                    }
                    reads.wordings.insert(normalize(text));
                }
                Value::Array(values) => pending.extend(values),
                Value::Object(map) => pending.extend(map.values()),
                _ => {}
            }
        }
        reads
    }

    /// Whether the document names `field`, by its id or by a wording it answers to. A field
    /// the load reaches some other way has no edges in the graph read for the document; an
    /// edge query on it is recorded as a miss (see [`Graph::load_for_document`]).
    fn names(&self, field: &Entity) -> bool {
        self.ids.contains(&field.id)
            || wordings(field)
                .iter()
                .any(|wording| self.wordings.contains(wording))
    }
}

/// The concept entities of one forms type.
fn typed(entity_type: &str) -> EntityFilter {
    EntityFilter {
        kinds: vec!["concept".to_owned()],
        entity_types: vec![entity_type.to_owned()],
        legacy_entity_type_fallback: true,
        ..Default::default()
    }
}

/// Read every entity `filter` matches into `nodes`, keeping the live ones of `entity_type`
/// in the token's write namespace, as [`Graph::load_written`] keeps them.
async fn read_written(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    filter: EntityFilter,
    entity_type: &str,
    nodes: &mut HashMap<Uuid, Entity>,
) -> Result<(), RuntimeError> {
    let written = token.namespace().as_str();
    let mut after = None;
    loop {
        let (page, next) = runtime
            .list_entities_after_filtered(token, filter.clone(), after, ENTITY_PAGE)
            .await?;
        for entity in page {
            if entity.namespace == written
                && entity.deleted_at.is_none()
                && entity.merged_into.is_none()
                && entity.entity_type.as_deref() == Some(entity_type)
            {
                nodes.insert(entity.id, entity);
            }
        }
        if next.is_none() {
            return Ok(());
        }
        after = next;
    }
}

/// Whether an edge query went past the edges its graph read. A write holds a clone while the
/// graph is moved into an attempt, and reads it when the attempt ends.
#[derive(Clone, Default)]
pub(crate) struct EdgeMiss(Arc<AtomicBool>);

impl EdgeMiss {
    /// Whether a query on the graph asked for edges the graph did not read.
    pub(crate) fn happened(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn record(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The edges [`Graph::load_for_document`] read, by the fields they were read for.
struct EdgeReads {
    /// Fields whose outgoing `contains` edges were read: the fields the document names.
    outgoing: HashSet<Uuid>,
    /// Fields whose incoming `contains` edges were read: those, and each ordinary field up
    /// the chain of narrows from one.
    incoming: HashSet<Uuid>,
}

/// Only a miss permits looking up the same spelling as a field or term.
#[derive(Debug)]
pub(crate) enum FormLookupError {
    Missing(String),
    Ambiguous(String),
}

impl From<FormLookupError> for RuntimeError {
    fn from(error: FormLookupError) -> Self {
        match error {
            FormLookupError::Missing(message) | FormLookupError::Ambiguous(message) => {
                invalid(message)
            }
        }
    }
}

/// Every live forms node of a namespace and the forms edges between them.
pub(crate) struct Graph {
    nodes: HashMap<Uuid, Entity>,
    edges: Vec<(Uuid, EdgeRelation, Uuid)>,
    edge_positions: HashMap<Uuid, Vec<usize>>,
    /// On a graph read for one document, which edges were read; absent on a whole graph.
    edge_reads: Option<EdgeReads>,
    edge_miss: EdgeMiss,
}

impl Graph {
    fn from_parts(nodes: HashMap<Uuid, Entity>, edges: Vec<(Uuid, EdgeRelation, Uuid)>) -> Self {
        let mut edge_positions: HashMap<Uuid, Vec<usize>> = HashMap::new();
        for (position, &(source, _, target)) in edges.iter().enumerate() {
            edge_positions.entry(source).or_default().push(position);
            if source != target {
                edge_positions.entry(target).or_default().push(position);
            }
        }
        Self {
            nodes,
            edges,
            edge_positions,
            edge_reads: None,
            edge_miss: EdgeMiss::default(),
        }
    }

    /// A graph of `nodes` and `edges` that answers edge queries only as far as `reads` goes,
    /// recording every query past it.
    fn read_for_document(
        nodes: HashMap<Uuid, Entity>,
        edges: Vec<(Uuid, EdgeRelation, Uuid)>,
        outgoing: HashSet<Uuid>,
        incoming: HashSet<Uuid>,
    ) -> Self {
        let mut graph = Self::from_parts(nodes, edges);
        graph.edge_reads = Some(EdgeReads { outgoing, incoming });
        graph
    }

    pub(crate) async fn load(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
    ) -> Result<Self, RuntimeError> {
        Ok(Self::load_with_receipt(runtime, token).await?.0)
    }

    /// [`Self::load`] cut to the nodes of the token's write namespace, and the edges between
    /// them. A forms write decides what is already there from the namespace it writes, so a
    /// form another namespace the request reads holds is never taken as one this write would
    /// claim again: the entity-key lookups a write makes read that namespace alone too.
    pub(crate) async fn load_written(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
    ) -> Result<Self, RuntimeError> {
        let (graph, _) = Self::load_with_receipt(runtime, token).await?;
        let written = token.namespace().as_str();
        let nodes: HashMap<Uuid, Entity> = graph
            .nodes
            .into_iter()
            .filter(|(_, entity)| entity.namespace == written)
            .collect();
        let edges = graph
            .edges
            .into_iter()
            .filter(|(source, _, target)| nodes.contains_key(source) && nodes.contains_key(target))
            .collect();
        Ok(Self::from_parts(nodes, edges))
    }

    /// [`Self::load`], with the number of edge rows the store returned.
    async fn load_with_receipt(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
    ) -> Result<(Self, usize), RuntimeError> {
        GRAPH_LOADS.fetch_add(1, Ordering::Relaxed);
        let mut nodes = HashMap::new();
        for entity_type in vocab::ALL_TYPES {
            let mut after = None;
            loop {
                let (page, next) = runtime
                    .list_entities_after(
                        token,
                        Some("concept"),
                        Some(entity_type),
                        &[],
                        after,
                        ENTITY_PAGE,
                    )
                    .await?;
                for entity in page {
                    if entity.deleted_at.is_none()
                        && entity.merged_into.is_none()
                        && entity.entity_type.as_deref() == Some(entity_type)
                    {
                        nodes.insert(entity.id, entity);
                    }
                }
                if next.is_none() {
                    break;
                }
                after = next;
            }
        }
        // An edge joins two forms nodes only if it leaves one, so the read
        // seeks the nodes as sources and never visits the namespace's other
        // edges. Rows arrive in (creation time, ID) order.
        let sources: Vec<Uuid> = nodes.keys().copied().collect();
        let rows = runtime
            .list_edges_from_sources(token, &sources, &GRAPH_RELATIONS)
            .await?;
        let received = rows.len();
        let edges = rows
            .into_iter()
            .filter(|edge| {
                edge.deleted_at.is_none()
                    && nodes.contains_key(&edge.source_id)
                    && nodes.contains_key(&edge.target_id)
            })
            .map(|edge| (edge.source_id, edge.relation, edge.target_id))
            .collect();
        Ok((Self::from_parts(nodes, edges), received))
    }

    /// The part of the write namespace's forms graph one `forms.load` decides on, in place of
    /// [`Self::load_written`]. Every field, so the fields a wording may mean are every live
    /// field that answers to it; every form, so each form waiting on a relation to the one
    /// loaded is found; every term and issuer, which a document's own are resolved against; and
    /// the document types the document names, each read by its id. Edges are read only for
    /// the fields the document names: the values each holds and how those compete, the fields
    /// it contains, and the fields that contain it, up its chain of narrows. No section, item,
    /// rule or subject is read, nor any edge of a form.
    ///
    /// The graph answers an edge query only where those reads reach. Any other edge query,
    /// such as the values of a field the document does not name, answers empty and is
    /// recorded in [`Self::edge_miss`]; a write checks it before it commits
    /// ([`Self::answered_from_reads`]) and reads the whole namespace again.
    pub(crate) async fn load_for_document(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        reads: &DocumentReads,
    ) -> Result<Self, RuntimeError> {
        GRAPH_LOADS.fetch_add(1, Ordering::Relaxed);
        let mut nodes = HashMap::new();
        for entity_type in [FIELD, FORM, FORM_TERM, FORM_ISSUER] {
            read_written(runtime, token, typed(entity_type), entity_type, &mut nodes).await?;
        }
        for document_type_id in &reads.document_types {
            let filter = typed(DOCUMENT_TYPE).property_eq(
                "$.document_type_id",
                SqlValue::Text(document_type_id.clone()),
            );
            read_written(runtime, token, filter, DOCUMENT_TYPE, &mut nodes).await?;
        }

        let named: Vec<Uuid> = nodes
            .values()
            .filter(|entity| type_of(entity) == FIELD && reads.names(entity))
            .map(|entity| entity.id)
            .collect();
        let outgoing: HashSet<Uuid> = named.iter().copied().collect();
        let mut rows = runtime
            .list_edges_from_sources(token, &named, &[EdgeRelation::Contains])
            .await?;
        let values: Vec<Uuid> = rows
            .iter()
            .map(|edge| edge.target_id)
            .filter(|target| !nodes.contains_key(target))
            .collect();
        for chunk in values.chunks(KhiveRuntime::EDGE_SOURCE_CHUNK) {
            let filter = EntityFilter {
                ids: chunk.to_vec(),
                ..typed(FIELD_VALUE)
            };
            read_written(runtime, token, filter, FIELD_VALUE, &mut nodes).await?;
        }
        rows.extend(
            runtime
                .list_edges_from_sources(token, &values, &[EdgeRelation::CompetesWith])
                .await?,
        );
        // A field's broader field is an ordinary field that contains it, so the walk up a
        // chain of narrows reads each ordinary container in turn.
        let mut walked: HashSet<Uuid> = named.iter().copied().collect();
        let mut pending = named;
        while let Some(field) = pending.pop() {
            let mut offset = 0;
            loop {
                let page = runtime
                    .list_edges(
                        token,
                        EdgeListFilter {
                            target_id: Some(field),
                            relations: vec![EdgeRelation::Contains],
                            ..Default::default()
                        },
                        KhiveRuntime::EDGE_LIST_MAX_LIMIT,
                        offset,
                    )
                    .await?;
                let full = page.len() == KhiveRuntime::EDGE_LIST_MAX_LIMIT as usize;
                for edge in &page {
                    let ordinary = nodes
                        .get(&edge.source_id)
                        .is_some_and(|f| type_of(f) == FIELD && !is_general(f));
                    if edge.deleted_at.is_none() && ordinary && walked.insert(edge.source_id) {
                        pending.push(edge.source_id);
                    }
                }
                rows.extend(page);
                if !full {
                    break;
                }
                offset += KhiveRuntime::EDGE_LIST_MAX_LIMIT;
            }
        }

        let mut seen = HashSet::new();
        rows.retain(|edge: &Edge| edge.deleted_at.is_none() && seen.insert(Uuid::from(edge.id)));
        rows.sort_by_key(|edge| (edge.created_at, Uuid::from(edge.id)));
        let edges = rows
            .into_iter()
            .filter(|edge| {
                nodes.contains_key(&edge.source_id) && nodes.contains_key(&edge.target_id)
            })
            .map(|edge| (edge.source_id, edge.relation, edge.target_id))
            .collect();
        Ok(Self::read_for_document(nodes, edges, outgoing, walked))
    }

    /// The record of edge queries past what this graph read; never set on a whole graph.
    pub(crate) fn edge_miss(&self) -> EdgeMiss {
        self.edge_miss.clone()
    }

    /// Refused once an edge query on this graph went past what it read, so a write never
    /// commits what it decided on an edge answer its read could not give.
    pub(crate) fn answered_from_reads(&self) -> Result<(), RuntimeError> {
        if self.edge_miss.happened() {
            return Err(invalid(
                "forms_partial_read: an edge query went past the part of the namespace this write read",
            ));
        }
        Ok(())
    }

    /// Record a query for the edges of `id` under `relation` (outgoing, incoming or both)
    /// that the read for one document did not make. Those reads hold, for each field the
    /// document names, its `contains` edges both ways; for each field up the chain of
    /// narrows from one, its incoming `contains`; and for each value of a named field, the
    /// `contains` edge from its field and its outgoing `competes_with` edges. A value's
    /// `competes_with` edges with every other value the graph holds are therefore read both
    /// ways; one with a value of a field the document does not name is not in the graph, and
    /// only a question about that other field could need it, which its own field query
    /// records. Every field, form, term and issuer is held, so an id the graph does not hold
    /// is a node this write stages (which has no stored edges on any graph) or a node of a
    /// type the read skips; the load reaches no such node except through an edge of a held
    /// node, and that query is recorded.
    fn note_query(&self, id: Uuid, relation: EdgeRelation, outgoing: bool, incoming: bool) {
        let Some(reads) = &self.edge_reads else {
            return;
        };
        let read = match self.get(id).map(type_of) {
            None => true,
            Some(FIELD) => {
                relation == EdgeRelation::Contains
                    && (!outgoing || reads.outgoing.contains(&id))
                    && (!incoming || reads.incoming.contains(&id))
            }
            Some(FIELD_VALUE) => {
                relation == EdgeRelation::CompetesWith
                    || (relation == EdgeRelation::Contains && !outgoing)
            }
            Some(_) => false,
        };
        if !read {
            self.edge_miss.record();
        }
    }

    pub(crate) fn get(&self, id: Uuid) -> Option<&Entity> {
        self.nodes.get(&id)
    }

    pub(crate) fn is(&self, id: Uuid, entity_type: &str) -> bool {
        self.get(id).is_some_and(|e| type_of(e) == entity_type)
    }

    pub(crate) fn nodes(&self) -> impl Iterator<Item = &Entity> {
        self.nodes.values()
    }

    pub(crate) fn edges(&self) -> &[(Uuid, EdgeRelation, Uuid)] {
        &self.edges
    }

    /// Incident rows in the original snapshot order, including parallel edges.
    pub(crate) fn incident_edges(
        &self,
        id: Uuid,
    ) -> impl Iterator<Item = &(Uuid, EdgeRelation, Uuid)> {
        self.edge_positions
            .get(&id)
            .into_iter()
            .flatten()
            .map(move |&index| &self.edges[index])
    }

    fn sorted(&self, ids: impl Iterator<Item = Uuid>) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = ids.filter(|id| self.nodes.contains_key(id)).collect();
        ids.sort_by(|a, b| self.nodes[a].name.cmp(&self.nodes[b].name).then(a.cmp(b)));
        ids.dedup();
        ids
    }

    /// Live nodes of one type, by name.
    pub(crate) fn of_type(&self, entity_type: &str) -> Vec<&Entity> {
        let mut out: Vec<&Entity> = self
            .nodes
            .values()
            .filter(|e| type_of(e) == entity_type)
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        out
    }

    pub(crate) fn out(&self, id: Uuid, relation: EdgeRelation) -> Vec<Uuid> {
        self.note_query(id, relation, true, false);
        self.sorted(
            self.incident_edges(id)
                .filter(|(s, r, _)| *s == id && *r == relation)
                .map(|(_, _, t)| *t),
        )
    }

    pub(crate) fn incoming(&self, id: Uuid, relation: EdgeRelation) -> Vec<Uuid> {
        self.note_query(id, relation, false, true);
        self.sorted(
            self.incident_edges(id)
                .filter(|(_, r, t)| *t == id && *r == relation)
                .map(|(s, _, _)| *s),
        )
    }

    /// Both directions, for the symmetric relations.
    pub(crate) fn either(&self, id: Uuid, relation: EdgeRelation) -> Vec<Uuid> {
        self.note_query(id, relation, true, true);
        self.sorted(
            self.incident_edges(id)
                .filter_map(|&(source, kind, target)| {
                    (kind == relation).then_some(if source == id { target } else { source })
                }),
        )
    }

    /// The content key a node is exported under; absent when the properties
    /// it is made of are missing.
    pub(crate) fn key(&self, id: Uuid) -> Option<String> {
        let node = self.get(id)?;
        node_content_key(
            type_of(node),
            &node.name,
            |key| prop_text(node, key),
            || Some(self.get(self.parent_field(id)?)?.name.as_str()),
        )
    }

    pub(crate) fn form_by_key(&self, key: &str) -> Option<&Entity> {
        self.of_type(FORM)
            .into_iter()
            .find(|f| self.key(f.id).as_deref() == Some(key))
    }

    /// A document type by the id its documents give it.
    pub(crate) fn document_type_by_id(&self, document_type_id: &str) -> Option<&Entity> {
        let key = document_type_key(document_type_id);
        self.of_type(DOCUMENT_TYPE)
            .into_iter()
            .find(|t| self.key(t.id).as_deref() == Some(key.as_str()))
    }

    /// The document type a form revision belongs to; absent for a form
    /// loaded before document types existed.
    pub(crate) fn document_type_of(&self, form: Uuid) -> Option<&Entity> {
        self.incoming(form, EdgeRelation::Contains)
            .into_iter()
            .filter_map(|t| self.get(t))
            .find(|t| type_of(t) == DOCUMENT_TYPE)
    }

    /// The form a section, item or rule belongs to.
    pub(crate) fn form_of(&self, node: &Entity) -> Option<&Entity> {
        prop_text(node, "form_key").and_then(|key| self.form_by_key(&key))
    }

    /// A form by id, by form id, or by `form_id@revision`.
    pub(crate) fn find_form(&self, spec: &str) -> Result<&Entity, FormLookupError> {
        if let Ok(id) = Uuid::parse_str(spec) {
            return self
                .get(id)
                .filter(|e| type_of(e) == FORM)
                .ok_or_else(|| FormLookupError::Missing(format!("no form has id {spec}")));
        }
        let (form_id, revision) = match spec.rsplit_once(FORM_KEY_SEPARATOR) {
            Some((form_id, revision)) => (form_id, Some(revision)),
            None => (spec, None),
        };
        let hits: Vec<&Entity> = self
            .of_type(FORM)
            .into_iter()
            .filter(|e| {
                prop_text(e, "form_id").as_deref() == Some(form_id)
                    && revision.is_none_or(|r| prop_text(e, "revision").as_deref() == Some(r))
            })
            .collect();
        match hits.as_slice() {
            [one] => Ok(one),
            [] => Err(FormLookupError::Missing(format!("no form {spec} is loaded"))),
            many => Err(FormLookupError::Ambiguous(format!(
                "form {form_id} is loaded at several revisions ({}); name one as {form_id}@<revision>",
                many.iter()
                    .filter_map(|e| prop_text(e, "revision"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// Live fields a wording names, as canonical name or alias.
    pub(crate) fn owners(&self, wording: &str, except: Option<Uuid>) -> Vec<&Entity> {
        let folded = normalize(wording);
        if folded.is_empty() {
            return Vec::new();
        }
        self.of_type(FIELD)
            .into_iter()
            .filter(|f| Some(f.id) != except && wordings(f).contains(&folded))
            .collect()
    }

    /// A field by id, or by the wording that names it.
    pub(crate) fn find_field(&self, spec: &str) -> Result<&Entity, RuntimeError> {
        if let Ok(id) = Uuid::parse_str(spec) {
            return self
                .get(id)
                .filter(|e| type_of(e) == FIELD)
                .ok_or_else(|| invalid(format!("no field has id {spec}")));
        }
        let folded = normalize(spec);
        let by_name: Vec<&Entity> = self
            .of_type(FIELD)
            .into_iter()
            .filter(|f| normalize(&f.name) == folded)
            .collect();
        if let [one] = by_name.as_slice() {
            return Ok(one);
        }
        let owners = self.owners(spec, None);
        match owners.as_slice() {
            [one] => Ok(one),
            [] => Err(invalid(format!("no field is named \"{spec}\""))),
            many => Err(invalid(format!(
                "\"{spec}\" names several fields ({}); pass the id of one",
                quoted_names(many)
            ))),
        }
    }

    pub(crate) fn fields_of_item(&self, item: Uuid) -> Vec<Uuid> {
        self.out(item, EdgeRelation::VariantOf)
            .into_iter()
            .filter(|f| self.is(*f, FIELD))
            .collect()
    }

    pub(crate) fn items_of_field(&self, field: Uuid) -> Vec<Uuid> {
        self.incoming(field, EdgeRelation::VariantOf)
            .into_iter()
            .filter(|i| self.is(*i, FORM_ITEM))
            .collect()
    }

    /// A field's values in their printed order.
    pub(crate) fn values_of_field(&self, field: Uuid) -> Vec<Uuid> {
        let mut values: Vec<Uuid> = self
            .out(field, EdgeRelation::Contains)
            .into_iter()
            .filter(|v| self.is(*v, FIELD_VALUE))
            .collect();
        values.sort_by_key(|v| {
            self.get(*v)
                .and_then(|e| prop(e, "order"))
                .and_then(Value::as_i64)
                .unwrap_or(i64::MAX)
        });
        values
    }

    /// The fields a field contains: those a general field may mean, and those that narrow an
    /// ordinary field.
    pub(crate) fn children_of_field(&self, field: Uuid) -> Vec<Uuid> {
        self.out(field, EdgeRelation::Contains)
            .into_iter()
            .filter(|f| self.is(*f, FIELD))
            .collect()
    }

    /// The fields that contain a field, split into the general wordings that may mean it and
    /// the ordinary fields it narrows (ADR-223 A1.4).
    pub(crate) fn containing_fields(&self, field: Uuid) -> (Vec<Uuid>, Vec<Uuid>) {
        self.incoming(field, EdgeRelation::Contains)
            .into_iter()
            .filter(|f| self.is(*f, FIELD))
            .partition(|f| self.get(*f).is_some_and(is_general))
    }

    /// The ordinary field a field narrows, if any.
    pub(crate) fn broader_of(&self, field: Uuid) -> Option<Uuid> {
        self.containing_fields(field).1.into_iter().next()
    }

    pub(crate) fn parent_field(&self, value: Uuid) -> Option<Uuid> {
        self.incoming(value, EdgeRelation::Contains)
            .into_iter()
            .find(|f| self.is(*f, FIELD))
    }

    /// Every item inside a form or section, nested sections included.
    pub(crate) fn items_in(&self, container: Uuid) -> Vec<Uuid> {
        let mut items = Vec::new();
        let mut pending = vec![container];
        let mut seen = vec![container];
        while let Some(next) = pending.pop() {
            for child in self.out(next, EdgeRelation::Contains) {
                if seen.contains(&child) {
                    continue;
                }
                seen.push(child);
                if self.is(child, FORM_ITEM) {
                    items.push(child);
                } else if self.is(child, FORM_SECTION) {
                    pending.push(child);
                }
            }
        }
        items
    }

    /// The subjects one form revision declares, by folded id.
    pub(crate) fn subjects_of(&self, form_key: &str) -> HashMap<String, &Entity> {
        self.of_type(FORM_SUBJECT)
            .into_iter()
            .filter(|s| prop_text(s, "form_key").as_deref() == Some(form_key))
            .filter_map(|s| prop_text(s, "subject_id").map(|id| (normalize(&id), s)))
            .collect()
    }

    /// The loaded terms of one list, by folded name and by each folded alias.
    pub(crate) fn terms(&self, list: &str) -> HashMap<String, &Entity> {
        self.of_type(FORM_TERM)
            .into_iter()
            .filter(|t| prop_text(t, "list").as_deref() == Some(list))
            .flat_map(|t| {
                std::iter::once(normalize(&t.name))
                    .chain(aliases(t).into_iter().map(|a| normalize(&a)))
                    .map(move |wording| (wording, t))
            })
            .collect()
    }
}

fn id128(id: Uuid) -> Id128 {
    Id128::from_bytes(*id.as_bytes())
}

pub(crate) fn property_map(
    map: Map<String, Value>,
) -> Result<BTreeMap<String, PropertyValue>, RuntimeError> {
    serde_json::from_value(Value::Object(map))
        .map_err(|e| invalid(format!("a property value cannot be stored: {e}")))
}

/// Project a staged scalar with the same JSON encoding the canonical writer uses.
pub(crate) fn staged_property_text(value: &PropertyValue) -> Option<String> {
    match value {
        PropertyValue::String(_) | PropertyValue::Integer(_) | PropertyValue::Float(_) => {
            nonblank_scalar(&serde_json::to_value(value).ok()?)
        }
        _ => None,
    }
}

/// What a committed write reports beside success.
pub(crate) struct Committed {
    /// Set when the rows committed but search indexing did not finish.
    pub(crate) index_warning: Option<String>,
}

pub(crate) struct CommitFailure {
    pub(crate) error: RuntimeError,
    pub(crate) tracked_key_held: bool,
}

impl From<RuntimeError> for CommitFailure {
    fn from(error: RuntimeError) -> Self {
        Self {
            error,
            tracked_key_held: false,
        }
    }
}

/// The reason of a write that a concurrent write beat: another entity took a
/// key it claims, or a row it updates changed after it read the namespace.
/// Nothing was written, and the verb reads the namespace again.
pub(crate) const WRITE_LOST: &str = "forms_write_lost";

pub(crate) fn lost_error(lost_on: &str, failure: &str) -> RuntimeError {
    KhiveError::conflict(format!(
        "{WRITE_LOST}: a concurrent write changed {lost_on} after this write read the namespace, and nothing was written: {failure}"
    ))
    .with_details(Details::new_owned([
        ("reason", WRITE_LOST.to_owned()),
        ("lost_on", lost_on.to_owned()),
    ]))
    .into()
}

/// What a write lost to a concurrent write, when `error` says it lost.
pub(crate) fn lost_on(error: &RuntimeError) -> Option<String> {
    let RuntimeError::Khive(error) = error else {
        return None;
    };
    let details = error.details()?;
    (details.get("reason") == Some(WRITE_LOST))
        .then(|| details.get("lost_on").unwrap_or_default().to_owned())
}

/// The most operations one forms write may stage (ADR-099 Amendment 9). A form loads, and a
/// namespace replays, as one atomic unit, so this bounds the largest form and export. Measured
/// on a file-backed store, a 4,096-item form is 15,373 operations and holds the writer about
/// 1.9 s, about 0.12 ms per operation.
pub(crate) const FORMS_MAX_OPS: usize = 16_000;

/// The key held while a replay is being written in units.
pub(crate) const REPLAY_KEY: &str = "forms/replay";

/// The staged operations of one forms write, committed together or not at all.
pub(crate) struct Writes {
    namespace: Namespace,
    ops: Vec<Op>,
    /// Keys to claim on entities, after the operations, in the same transaction.
    keys: Vec<(Uuid, String)>,
}

impl Writes {
    pub(crate) fn new(token: &NamespaceToken) -> Self {
        Self {
            namespace: token.namespace().clone(),
            ops: Vec::new(),
            keys: Vec::new(),
        }
    }

    /// Stage a claim of `key` on concept entity `id`, which this write may
    /// create. A key another live entity holds rolls the whole write back.
    pub(crate) fn add_key(&mut self, id: Uuid, key: String) {
        self.keys.push((id, key));
    }

    pub(crate) fn create_entity(
        &mut self,
        entity_type: &str,
        name: &str,
        description: Option<&str>,
        properties: Map<String, Value>,
    ) -> Result<Uuid, RuntimeError> {
        let id = Uuid::new_v4();
        self.create_entity_with_id(
            id,
            entity_type,
            name,
            description,
            property_map(properties)?,
        );
        Ok(id)
    }

    pub(crate) fn create_entity_with_id(
        &mut self,
        id: Uuid,
        entity_type: &str,
        name: &str,
        description: Option<&str>,
        properties: BTreeMap<String, PropertyValue>,
    ) {
        self.ops.push(Op::Create(CreateOp {
            id: id128(id),
            namespace: self.namespace.clone(),
            target: CreateTarget::Entity(EntityCreateFields {
                entity_kind: EntityKind::Concept,
                entity_type: Some(entity_type.to_owned()),
                name: name.to_owned(),
                description: description.map(str::to_owned),
                properties,
                tags: Vec::new(),
                key: None,
                aliases: vec![],
            }),
        }));
    }

    pub(crate) fn create_note(
        &mut self,
        note_kind: &str,
        content: &str,
        properties: Map<String, Value>,
    ) -> Result<Uuid, RuntimeError> {
        let id = Uuid::new_v4();
        self.create_note_with_id(id, note_kind, content, properties)?;
        Ok(id)
    }

    pub(crate) fn create_note_with_id(
        &mut self,
        id: Uuid,
        note_kind: &str,
        content: &str,
        properties: Map<String, Value>,
    ) -> Result<(), RuntimeError> {
        self.ops.push(Op::Create(CreateOp {
            id: id128(id),
            namespace: self.namespace.clone(),
            target: CreateTarget::Note(NoteCreateFields {
                note_kind: note_kind.to_owned(),
                content: content.to_owned(),
                properties: property_map(properties)?,
                tags: Vec::new(),
                salience: None,
                decay_factor: None,
            }),
        }));
        Ok(())
    }

    pub(crate) fn link(&mut self, source: Uuid, relation: EdgeRelation, target: Uuid) {
        self.link_with_id(Uuid::new_v4(), source, relation, target);
    }

    pub(crate) fn link_with_id(
        &mut self,
        id: Uuid,
        source: Uuid,
        relation: EdgeRelation,
        target: Uuid,
    ) {
        self.ops.push(Op::Link(LinkOp {
            id: id128(id),
            namespace: self.namespace.clone(),
            source: id128(source),
            target: id128(target),
            relation,
            weight: 1.0,
            properties: BTreeMap::new(),
        }));
    }

    /// Stage an update of `before`, carrying the touched fields' current values
    /// so the write refuses if the row changed since it was read.
    pub(crate) fn update_entity(
        &mut self,
        before: &Entity,
        name: Option<&str>,
        description: Option<&str>,
        properties: Option<Map<String, Value>>,
    ) -> Result<(), RuntimeError> {
        // An alias never equals its entity's name, so a rename onto a name the
        // entity holds as an alias carries the alias set without that name.
        let aliases = name
            .filter(|name| before.aliases.iter().any(|held| held.alias == *name))
            .map(|name| {
                before
                    .aliases
                    .iter()
                    .filter(|held| held.alias != name)
                    .cloned()
                    .collect::<Vec<_>>()
            });
        let patch = EntityPatch {
            name: name.map(str::to_owned),
            description: description.map(|d| Some(d.to_owned())),
            properties: properties.map(property_map).transpose()?,
            tags: None,
            entity_type: None,
            aliases: aliases.clone(),
        };
        let preimage = EntityPreimage {
            name: name.map(|_| before.name.clone()),
            description: description.map(|_| before.description.clone()),
            properties: match patch.properties {
                Some(_) => Some(property_map(props(before))?),
                None => None,
            },
            tags: None,
            entity_type: None,
            aliases: aliases.map(|_| before.aliases.clone()),
        };
        let op = UpdateOp::new(
            id128(before.id),
            UpdatePatch::Entity(patch),
            UpdatePreimage::Entity(preimage),
        )
        .map_err(invalid)?;
        self.ops.push(Op::Update(op));
        Ok(())
    }

    /// Stage the removal of `entity`, which holds `keys`. The write refuses if the row changed
    /// since it was read.
    pub(crate) fn delete_entity(
        &mut self,
        entity: &Entity,
        keys: Vec<String>,
    ) -> Result<(), RuntimeError> {
        let record = canonical_entity_record(entity, keys)?;
        self.ops.push(Op::Delete(DeleteOp {
            target_id: id128(entity.id),
            hard: true,
            preimage: DeletePreimage::Entity(Box::new(record)),
        }));
        Ok(())
    }

    /// Stage the removal of `note`. The write refuses if the row changed since it was read.
    pub(crate) fn delete_note(&mut self, note: &Note) -> Result<(), RuntimeError> {
        let record = canonical_note_record(note)?;
        self.ops.push(Op::Delete(DeleteOp {
            target_id: id128(note.id),
            hard: true,
            preimage: DeletePreimage::Note(Box::new(record)),
        }));
        Ok(())
    }

    /// Stage the removal of `edge`. The write refuses if the row changed since it was read.
    pub(crate) fn delete_edge(&mut self, edge: &Edge) -> Result<(), RuntimeError> {
        let record = canonical_edge_record(edge)?;
        self.ops.push(Op::Delete(DeleteOp {
            target_id: id128(Uuid::from(edge.id)),
            hard: true,
            preimage: DeletePreimage::Edge(Box::new(record)),
        }));
        Ok(())
    }

    /// How many operations and key claims are staged: what one write of them counts against
    /// [`FORMS_MAX_OPS`].
    pub(crate) fn staged(&self) -> usize {
        self.ops.len() + self.keys.len()
    }

    /// Stage everything `other` staged after what is staged here.
    pub(crate) fn append(&mut self, other: Writes) {
        self.ops.extend(other.ops);
        self.keys.extend(other.keys);
    }

    /// Commit every staged operation in one transaction.
    pub(crate) async fn commit(
        self,
        runtime: &KhiveRuntime,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Committed, RuntimeError> {
        self.commit_tracking_key(runtime, registry, token, None)
            .await
            .map_err(|failure| failure.error)
    }

    /// Keep the rollback reason for one caller-selected key claim.
    pub(crate) async fn commit_tracking_key(
        self,
        runtime: &KhiveRuntime,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        tracked_key: Option<(Uuid, &str)>,
    ) -> Result<Committed, CommitFailure> {
        self.commit_inner(runtime, registry, token, tracked_key, true)
            .await
    }

    /// Commit a replay unit, including its marker changes.
    pub(crate) async fn commit_replay(
        self,
        runtime: &KhiveRuntime,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Committed, RuntimeError> {
        self.commit_inner(runtime, registry, token, None, false)
            .await
            .map_err(|failure| failure.error)
    }

    async fn commit_inner(
        self,
        runtime: &KhiveRuntime,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        tracked_key: Option<(Uuid, &str)>,
        guard_replay: bool,
    ) -> Result<Committed, CommitFailure> {
        if self.ops.is_empty() && self.keys.is_empty() {
            return Ok(Committed {
                index_warning: None,
            });
        }
        let mut plans = if self.ops.is_empty() {
            Vec::new()
        } else {
            let staged_at = Timestamp::from_secs(chrono::Utc::now().timestamp().max(0) as u64);
            let producer = format!("{}:{}", token.actor().kind, token.actor().id);
            let changeset = ChangeSet::new(Envelope::new(producer, "forms", staged_at), self.ops);
            khive_runtime::prepare_canonical_changeset_within(
                runtime,
                registry,
                token,
                &changeset,
                FORMS_MAX_OPS,
            )
            .await
            .map_err(|error| match error {
                RuntimeError::CanonicalAdmission { op_index, source } => invalid(format!(
                "the forms write was refused at operation {op_index} and wrote nothing: {source}"
            )),
                other => other,
            })?
        };
        if guard_replay {
            plans.insert(
                0,
                khive_runtime::entity_key_absence_plan(self.namespace.as_str(), REPLAY_KEY)?,
            );
        }
        let at = chrono::Utc::now().timestamp_micros();
        let mut tracked_guard = None;
        let mut key_guards = Vec::new();
        for (id, key) in &self.keys {
            plans.extend(khive_runtime::entity_key_add_plans(
                self.namespace.as_str(),
                *id,
                "concept",
                key,
                at,
            )?);
            // The final plan checks that this entity holds its claimed key.
            let guard = plans.len() - 1;
            if tracked_key == Some((*id, key.as_str())) {
                tracked_guard = Some(guard);
            }
            key_guards.push((guard, key.clone()));
        }
        match khive_runtime::run_atomic_unit(runtime.sql().as_ref(), plans).await {
            Err(error) => Err(RuntimeError::Storage(error.0).into()),
            Ok(AtomicRunOutcome::RolledBack {
                failed_op_index,
                failure,
            }) => {
                if matches!(&failure, AtomicOpFailure::GuardFailed {
                    statement_label: Some(label),
                    observed: 0,
                    ..
                } if label == ENTITY_KEY_ABSENCE_LABEL)
                {
                    return Err(RuntimeError::from(KhiveError::conflict(
                        "forms_replay_in_progress: the namespace held a replay marker when the write reached its transaction; nothing was written",
                    )
                    .with_details(Details::new_owned([(
                        "reason",
                        "forms_replay_in_progress".to_owned(),
                    )])))
                    .into());
                }
                let held = matches!(&failure, AtomicOpFailure::GuardFailed {
                    statement_label: Some(label),
                    observed: 0,
                    ..
                } if label.as_str() == ENTITY_KEY_ADD_HELD_LABEL);
                let tracked_key_held = held && tracked_guard == Some(failed_op_index);
                let lost = if tracked_key_held {
                    None
                } else if held {
                    key_guards
                        .iter()
                        .find(|(guard, _)| *guard == failed_op_index)
                        .map(|(_, key)| key.clone())
                } else {
                    match &failure {
                        AtomicOpFailure::PreimageMismatch { target_id, .. } => {
                            Some(format!("entity {target_id}"))
                        }
                        _ => None,
                    }
                };
                Err(CommitFailure {
                    tracked_key_held,
                    error: match lost {
                        Some(lost_on) => lost_error(&lost_on, &failure.to_string()),
                        None => invalid(format!(
                            "the forms write rolled back at operation {failed_op_index} and wrote nothing: {failure}"
                        )),
                    },
                })
            }
            Ok(AtomicRunOutcome::Committed { post_commit }) => {
                let index_warning =
                    khive_runtime::atomic_prepare::apply_post_commit_effects_with_report(
                        runtime,
                        token,
                        post_commit,
                    )
                    .await
                    .err()
                    .map(|e| format!("written, but indexing for search did not finish: {e}"));
                Ok(Committed { index_warning })
            }
        }
    }
}
