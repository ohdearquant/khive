//! The working type graph (ADR-222 section 2, Amendment 2 A2.10): the nodes and edges that
//! show the published definitions in the type namespace, built from the published bytes of each
//! definition's shown version.
//!
//! A node is one per key and its key carries no version. An operation type and a published step
//! type show the highest version published under their id; a shorthand step type, and every
//! slot, requirement and edge, belong to the definition that holds them and follow its shown
//! version. Every derived read works from published bytes, never from this graph.

use std::collections::{BTreeMap, BTreeSet};

use khive_types::{EdgeEndpointRule, EdgeRelation, EndpointKind, EntityKind, EntityTypeDef};
use serde_json::{json, Map, Value};

use crate::definition::{OperationType, Refusal, StepType, Term};

/// An operation type, by its id.
pub(crate) const OPERATION_TYPE: &str = "operation_type";
/// A slot of one operation type.
pub(crate) const SLOT: &str = "slot";
/// A step type, published alone or given inside an operation type.
pub(crate) const STEP_TYPE: &str = "step_type";
/// A value a step type requires, or a requirement of an operation type (ADR-222 A3.7).
pub(crate) const REQUIREMENT: &str = "requirement";
/// A status word an operation type declares.
pub(crate) const STATUS_WORD: &str = "status_word";
/// The forms pack's field, which requirements and products name.
pub(crate) const FIELD: &str = "field";

/// ADR-221's longest key.
pub(crate) const MAX_KEY_BYTES: usize = 512;

const fn concept(type_name: &'static str) -> EntityTypeDef {
    EntityTypeDef {
        kind: EntityKind::Concept,
        type_name,
        aliases: &[],
    }
}

/// The node types this pack writes.
pub(crate) static OPERATION_ENTITY_TYPES: [EntityTypeDef; 5] = [
    concept(OPERATION_TYPE),
    concept(SLOT),
    concept(STEP_TYPE),
    concept(REQUIREMENT),
    concept(STATUS_WORD),
];

const fn typed(entity_type: &'static str) -> EndpointKind {
    EndpointKind::EntityOfType {
        kind: "concept",
        entity_type,
    }
}

const fn rule(
    relation: EdgeRelation,
    source: &'static str,
    target: &'static str,
) -> EdgeEndpointRule {
    EdgeEndpointRule {
        relation,
        source: typed(source),
        target: typed(target),
    }
}

/// The typed edges of the working graph (A2.10).
pub(crate) static OPERATION_EDGE_RULES: [EdgeEndpointRule; 9] = [
    rule(EdgeRelation::Contains, OPERATION_TYPE, SLOT),
    rule(EdgeRelation::Contains, OPERATION_TYPE, STEP_TYPE),
    rule(EdgeRelation::Contains, STEP_TYPE, REQUIREMENT),
    rule(EdgeRelation::LinksTo, REQUIREMENT, FIELD),
    rule(EdgeRelation::LinksTo, STEP_TYPE, FIELD),
    rule(EdgeRelation::Contains, OPERATION_TYPE, REQUIREMENT),
    rule(EdgeRelation::Contains, OPERATION_TYPE, STATUS_WORD),
    rule(EdgeRelation::LinksTo, REQUIREMENT, STATUS_WORD),
    rule(EdgeRelation::LinksTo, STATUS_WORD, STEP_TYPE),
];

/// A field name or a name in a vocabulary, written so it adds no segment to a key.
pub(crate) fn escape(name: &str) -> String {
    name.replace('%', "%25").replace('/', "%2F")
}

/// The key of an operation type or a step type. A shorthand step type's id is
/// `<operation type>/<step>`, so its key is `operation/step_type/<operation type>/<step>`.
pub(crate) fn definition_key(entity_type: &str, id: &str) -> String {
    format!("operation/{entity_type}/{id}")
}

pub(crate) fn slot_key(operation_type: &str, slot: &str) -> String {
    format!("operation/{SLOT}/{operation_type}/{slot}")
}

/// A requirement's key: its step type as that step type's key writes it, its slot (empty for
/// a requirement about the operation) and its field, escaped.
pub(crate) fn requirement_key(step_type: &str, slot: Option<&str>, field: &str) -> String {
    format!(
        "operation/{REQUIREMENT}/{step_type}/{}/{}",
        slot.unwrap_or(""),
        escape(field)
    )
}

/// An operation type's requirement (A3.7): four segments, where a step type's requirement
/// key has five or six.
pub(crate) fn type_requirement_key(operation_type: &str, requirement: &str) -> String {
    format!("operation/{REQUIREMENT}/{operation_type}/{requirement}")
}

/// A status word of an operation type, the word escaped.
pub(crate) fn status_word_key(operation_type: &str, word: &str) -> String {
    format!("operation/{STATUS_WORD}/{operation_type}/{}", escape(word))
}

/// The key a name in a vocabulary is held under (section 7, A2.10). A slot and a shorthand
/// step type are named within their operation type.
pub(crate) fn name_key(
    vocabulary: &str,
    entity_type: &str,
    within: Option<&str>,
    name: &str,
) -> String {
    match within {
        Some(owner) => format!(
            "operation/{vocabulary}/{entity_type}/{owner}/{}",
            escape(name)
        ),
        None => format!("operation/{vocabulary}/{entity_type}/{}", escape(name)),
    }
}

/// Refuse a `produces` edge that says its value is about nothing: `about_operation` false and
/// no slot. A reader takes the operation from `about_operation`, never from an empty `slots`.
pub(crate) fn check_products(graph: &TypeGraph) -> Result<(), Refusal> {
    for (edge, properties) in &graph.edges {
        if properties.get("role") != Some(&json!("produces")) {
            continue;
        }
        let about_operation = properties
            .get("about_operation")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let no_slot = properties
            .get("slots")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        if !about_operation && no_slot {
            let (Target::Field(field) | Target::Node(field)) = &edge.target;
            return Err(Refusal::new(
                "invalid_product",
                format!(
                    "{} produces \"{field}\" about neither the operation nor a slot",
                    edge.source
                ),
            ));
        }
    }
    Ok(())
}

/// Refuse a key longer than ADR-221 allows, naming what it would key.
pub(crate) fn check_key_length(key: &str, what: &str) -> Result<(), Refusal> {
    if key.len() > MAX_KEY_BYTES {
        return Err(Refusal::new(
            "invalid_name",
            format!(
                "{what} would be keyed by {} bytes, more than the {MAX_KEY_BYTES} a key may hold; use a shorter name",
                key.len()
            ),
        ));
    }
    Ok(())
}

/// Vocabularies a name may not be given in: section 2's node types (A2.5). The forms pack
/// refuses the same list for a field's names.
pub(crate) const RESERVED_VOCABULARIES: [&str; 14] = [
    "operation_type",
    "variant",
    "slot",
    "step_type",
    "requirement",
    "rule",
    "named_condition",
    "gap_code",
    "act_type",
    "status_word",
    "purpose",
    "confidence",
    "vocabulary",
    "frontier_kind",
];

/// The property a definition node counts its changing graph writes in (A2.10). Every write
/// that changes anything raises it by one, so two writes that read the same state conflict on
/// the node whichever commits first. It is the one node property a fresh build from the
/// published bytes does not reproduce, and it says nothing about the definition's version.
pub(crate) const GRAPH_REVISION: &str = "graph_revision";

/// One name in a vocabulary (section 7): the key of the node it names, and the key the name
/// is held under.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct NameSpec {
    pub node: String,
    pub vocabulary: String,
    pub name: String,
    pub key: String,
}

fn push_names(
    names: &mut Vec<NameSpec>,
    node: String,
    entity_type: &str,
    within: Option<&str>,
    known_as: Option<&Value>,
) {
    for entry in known_as.and_then(Value::as_array).into_iter().flatten() {
        let (Some(vocabulary), Some(name)) = (
            entry.get("vocabulary").and_then(Value::as_str),
            entry.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        names.push(NameSpec {
            node: node.clone(),
            vocabulary: vocabulary.to_owned(),
            name: name.to_owned(),
            key: name_key(vocabulary, entity_type, within, name),
        });
    }
}

/// The names a definition's source gives its nodes. Published bytes hold canonical names only
/// (section 7), so names are read from the source each version was published from: an
/// operation type names itself, its slots and the steps given inside it; a step type names
/// itself. A step that pins a published step type names nothing.
pub(crate) fn names_in_source(kind: &str, source: &Value) -> Vec<NameSpec> {
    let mut names = Vec::new();
    let Some(id) = source.get("id").and_then(Value::as_str) else {
        return names;
    };
    let list = |key: &str| {
        source
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    match kind {
        STEP_TYPE => push_names(
            &mut names,
            definition_key(STEP_TYPE, id),
            STEP_TYPE,
            None,
            source.get("known_as"),
        ),
        OPERATION_TYPE => {
            push_names(
                &mut names,
                definition_key(OPERATION_TYPE, id),
                OPERATION_TYPE,
                None,
                source.get("known_as"),
            );
            for slot in list("slots") {
                if let Some(name) = slot.get("name").and_then(Value::as_str) {
                    push_names(
                        &mut names,
                        slot_key(id, name),
                        SLOT,
                        Some(id),
                        slot.get("known_as"),
                    );
                }
            }
            for step in list("steps") {
                if step.get("step_type").is_some_and(|pin| !pin.is_null()) {
                    continue;
                }
                if let Some(name) = step.get("name").and_then(Value::as_str) {
                    push_names(
                        &mut names,
                        definition_key(STEP_TYPE, &format!("{id}/{name}")),
                        STEP_TYPE,
                        Some(id),
                        step.get("known_as"),
                    );
                }
            }
        }
        _ => {}
    }
    names.sort();
    names.dedup();
    names
}

/// One node the shown versions hold.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NodeSpec {
    pub entity_type: &'static str,
    pub name: String,
    pub properties: Map<String, Value>,
}

/// What an edge points at: a node of this graph by key, or a forms field by canonical name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Target {
    Node(String),
    Field(String),
}

/// One edge: its source node's key, its relation and its target. The store holds one edge per
/// (source, target, relation), so the reasons for one are a list in its properties.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct EdgeKey {
    pub source: String,
    pub relation: &'static str,
    pub target: Target,
}

pub(crate) fn relation_of(name: &str) -> EdgeRelation {
    match name {
        "links_to" => EdgeRelation::LinksTo,
        _ => EdgeRelation::Contains,
    }
}

/// The nodes and edges one or more definitions hold.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TypeGraph {
    pub nodes: BTreeMap<String, NodeSpec>,
    pub edges: BTreeMap<EdgeKey, Map<String, Value>>,
}

fn props(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

impl TypeGraph {
    fn node(&mut self, key: String, entity_type: &'static str, name: &str, properties: Value) {
        self.nodes.insert(
            key,
            NodeSpec {
                entity_type,
                name: name.to_owned(),
                properties: props(properties),
            },
        );
    }

    fn edge(&mut self, source: &str, relation: &'static str, target: Target, properties: Value) {
        self.edges.insert(
            EdgeKey {
                source: source.to_owned(),
                relation,
                target,
            },
            props(properties),
        );
    }

    /// Add another definition's nodes and edges.
    pub fn extend(&mut self, other: TypeGraph) {
        self.nodes.extend(other.nodes);
        self.edges.extend(other.edges);
    }

    /// Give each node the names `names` hold for it, as `known_as` in its properties, and
    /// return those names; a name for a node this graph does not hold is left out.
    pub fn name_nodes(&mut self, names: &[NameSpec]) -> Vec<NameSpec> {
        let mut kept: Vec<NameSpec> = names
            .iter()
            .filter(|name| self.nodes.contains_key(&name.node))
            .cloned()
            .collect();
        kept.sort();
        kept.dedup_by(|a, b| a.node == b.node && a.key == b.key);
        let mut by_node: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for name in &kept {
            by_node
                .entry(name.node.as_str())
                .or_default()
                .push(json!({"vocabulary": name.vocabulary, "name": name.name}));
        }
        for (node, known_as) in by_node {
            if let Some(spec) = self.nodes.get_mut(node) {
                spec.properties
                    .insert("known_as".to_owned(), Value::Array(known_as));
            }
        }
        kept
    }

    /// A step type node, its requirement nodes, and the fields it requires and produces, from
    /// the bytes of the version it shows. The products of one field are one `produces` edge:
    /// `about_operation` says whether a value about the operation is produced, and `slots`
    /// names every slot a value is produced about.
    pub fn of_step_type(step: &StepType, digest: &str) -> Self {
        let mut graph = Self::default();
        let key = definition_key(STEP_TYPE, &step.id);
        graph.node(
            key.clone(),
            STEP_TYPE,
            &step.id,
            json!({
                "step_type_id": step.id,
                "step": step.name,
                "version": step.version,
                "digest": digest,
                "act": step.act,
                "by": step.by,
                "quantifier": step.quantifier.map(|q| q.as_str()),
            }),
        );
        for requirement in &step.requires {
            let requirement_key =
                requirement_key(&step.id, requirement.slot.as_deref(), &requirement.field);
            graph.node(
                requirement_key.clone(),
                REQUIREMENT,
                &requirement.field,
                json!({
                    "step_type_id": step.id,
                    "field": requirement.field,
                    "slot": requirement.slot,
                    "value_type": requirement.value_type,
                }),
            );
            graph.edge(
                &key,
                "contains",
                Target::Node(requirement_key.clone()),
                json!({}),
            );
            graph.edge(
                &requirement_key,
                "links_to",
                Target::Field(requirement.field.clone()),
                json!({"role": "requires"}),
            );
        }
        let mut produced: BTreeMap<&str, (bool, Vec<String>)> = BTreeMap::new();
        for product in &step.produces {
            let (about_operation, slots) = produced.entry(product.field.as_str()).or_default();
            match &product.slot {
                Some(slot) => {
                    if !slots.contains(slot) {
                        slots.push(slot.clone());
                    }
                }
                None => *about_operation = true,
            }
        }
        for (field, (about_operation, mut slots)) in produced {
            slots.sort();
            graph.edge(
                &key,
                "links_to",
                Target::Field(field.to_owned()),
                json!({"role": "produces", "about_operation": about_operation, "slots": slots}),
            );
        }
        graph
    }

    /// An operation type's requirement and status word nodes (A3.7): each requirement links to
    /// the fields it reads as facts and to the words its observation and check terms read, and
    /// each word links to the step types of the steps it reopens.
    fn add_requirements_and_words(&mut self, type_: &OperationType, key: &str) {
        for requirement in &type_.requirements {
            let requirement_key = type_requirement_key(&type_.id, &requirement.name);
            self.node(
                requirement_key.clone(),
                REQUIREMENT,
                &requirement.name,
                json!({
                    "operation_type_id": type_.id,
                    "requirement": requirement.name,
                    "level": requirement.level.as_str(),
                    "resolved_by": requirement.resolved_by,
                    "per": requirement.per,
                    "max_age": (!requirement.max_age.is_empty()).then(|| json!(requirement.max_age)),
                }),
            );
            self.edge(
                key,
                "contains",
                Target::Node(requirement_key.clone()),
                json!({}),
            );
            let mut fields: BTreeSet<&str> = BTreeSet::new();
            let mut words: BTreeMap<&str, (BTreeSet<&str>, bool)> = BTreeMap::new();
            // A term read through a named condition links as it would written inline: the
            // condition is a name for its terms, not a node of its own in this graph.
            for term in type_.condition_leaves(&requirement.holds) {
                match term {
                    Term::Fact(fact) => {
                        fields.insert(fact.field.as_str());
                    }
                    Term::Observation(observation) => {
                        words.entry(observation.word.as_str()).or_default().1 = true;
                    }
                    Term::Check(check) => {
                        for word in check.accepts() {
                            words.entry(word).or_default().0.insert(check.name.as_str());
                        }
                    }
                    Term::Step(_) | Term::Condition { .. } | Term::Slot(_) => {}
                }
            }
            for field in fields {
                self.edge(
                    &requirement_key,
                    "links_to",
                    Target::Field(field.to_owned()),
                    json!({"role": "requires"}),
                );
            }
            for (word, (checks, observation)) in words {
                self.edge(
                    &requirement_key,
                    "links_to",
                    Target::Node(status_word_key(&type_.id, word)),
                    json!({"role": "reads", "checks": checks, "observation": observation}),
                );
            }
        }
        for word in &type_.status_words {
            let word_key = status_word_key(&type_.id, word);
            let mut checks: Vec<&str> = type_
                .checks
                .iter()
                .filter(|check| check.results.contains(word))
                .map(|check| check.name.as_str())
                .collect();
            checks.sort_unstable();
            self.node(
                word_key.clone(),
                STATUS_WORD,
                word,
                json!({"operation_type_id": type_.id, "word": word, "checks": checks}),
            );
            self.edge(key, "contains", Target::Node(word_key.clone()), json!({}));
            let mut reopened: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for name in type_.reopens.get(word).into_iter().flatten() {
                if let Some(step) = type_.steps.iter().find(|step| step.name == *name) {
                    reopened
                        .entry(step.step_type.id.as_str())
                        .or_default()
                        .push(name.as_str());
                }
            }
            for (step_type, steps) in reopened {
                self.edge(
                    &word_key,
                    "links_to",
                    Target::Node(definition_key(STEP_TYPE, step_type)),
                    json!({"role": "reopens", "steps": steps}),
                );
            }
        }
    }

    /// An operation type node, its slot nodes, and one `pins` edge per step type it pins,
    /// carrying, for each step that pins it, the version and digest that step pins and the
    /// order the published bytes hold. The edge's own version and digest are the highest
    /// version its steps pin (A2.10).
    pub fn of_operation_type(type_: &OperationType, digest: &str) -> Self {
        let mut graph = Self::default();
        let key = definition_key(OPERATION_TYPE, &type_.id);
        graph.node(
            key.clone(),
            OPERATION_TYPE,
            &type_.id,
            json!({
                "operation_type_id": type_.id,
                "version": type_.version,
                "digest": digest,
            }),
        );
        for slot in &type_.slots {
            let slot_key = slot_key(&type_.id, &slot.name);
            graph.node(
                slot_key.clone(),
                SLOT,
                &slot.name,
                json!({
                    "operation_type_id": type_.id,
                    "slot": slot.name,
                    "repeats": slot.repeats,
                    "required": slot.required,
                    "kind": slot.kind,
                    "role": slot.role,
                    "qualifier": slot.qualifier,
                }),
            );
            graph.edge(&key, "contains", Target::Node(slot_key), json!({}));
        }
        graph.add_requirements_and_words(type_, &key);
        let mut pins: BTreeMap<&str, (i64, &str, Vec<Value>)> = BTreeMap::new();
        for step in &type_.steps {
            let pin = &step.step_type;
            let entry = pins.entry(pin.id.as_str()).or_insert((
                pin.version,
                pin.digest.as_str(),
                Vec::new(),
            ));
            if pin.version > entry.0 {
                entry.0 = pin.version;
                entry.1 = pin.digest.as_str();
            }
            entry.2.push(json!({
                "name": step.name,
                "version": pin.version,
                "digest": pin.digest,
                "after": step.after,
                "derived_after": step.derived_after,
                "supplies": step.supplies,
            }));
        }
        for (step_type, (version, digest, steps)) in pins {
            graph.edge(
                &key,
                "contains",
                Target::Node(definition_key(STEP_TYPE, step_type)),
                json!({
                    "role": "pins",
                    "version": version,
                    "digest": digest,
                    "steps": steps,
                }),
            );
        }
        graph
    }
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;
