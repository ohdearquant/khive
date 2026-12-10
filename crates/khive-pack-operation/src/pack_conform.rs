//! `operation.conform` (ADR-222 section 12, A15.8): how one operation's history departs from a
//! version of a type. With the operation alone, the version it pins; with `type` and `version`, a
//! published version; with `proposal`, a version 1 proposal's candidate, or the version published
//! from it. It writes nothing.

use serde_json::json;

use super::conformance::{measure_applied, measure_pinned_applied};
use super::proposing::in_change_order;
use super::typing::conform_names;
use super::{
    BTreeMap, HashMap, NamespaceToken, OperationPack, Params, RuntimeError, Target, Value,
    VerbRegistry,
};

impl OperationPack {
    pub(super) async fn conform(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let operation = params.str("operation")?;
        // The operation first: one the call does not read is not found before a type is read.
        let target = self.load_target(&operation, token).await?;
        let type_id = params.opt_str("type")?;
        let version = params.opt_i64("version")?;
        let type_namespace = params.opt_str("type_namespace")?;
        let own = match &target {
            Target::Typed(loaded) => Some(loaded.type_view()),
            Target::Untyped { .. } => None,
        };
        let (read, definition, step_types) = if let Some(id) = params.opt_str("proposal")? {
            if type_id.is_some() || version.is_some() {
                return Err(params.invalid("proposal is not given with type or version"));
            }
            if type_namespace.is_some() {
                return Err(params.invalid("type_namespace is not given with proposal"));
            }
            self.proposal_version(&params, registry, token, &id).await?
        } else if let Some(type_id) = type_id {
            let version = version.ok_or_else(|| params.invalid("version is required with type"))?;
            let published = self
                .published_type(&params, &type_id, version, type_namespace.as_deref(), token)
                .await?;
            let read = json!({
                "namespace": published.namespace,
                "id": type_id,
                "version": version,
                "digest": published.digest,
            });
            let step_types: HashMap<_, _> = published.step_types.into_iter().collect();
            (read, published.definition, step_types)
        } else {
            if version.is_some() || type_namespace.is_some() {
                return Err(params.invalid("version and type_namespace are given only with type"));
            }
            let Target::Typed(loaded) = &target else {
                return Err(params.invalid(format!(
                    "operation {operation} was opened with no type; name type and version, or proposal"
                )));
            };
            (
                loaded.type_view(),
                loaded.definition.clone(),
                loaded.step_types.clone(),
            )
        };

        // The version the operation pins, however it was named, reads its acts on the steps they
        // were recorded on. Any other version places them by act type and slot (A3.6, A23.6).
        let pinned = own.as_ref().is_some_and(|own| {
            ["namespace", "id", "version", "digest"]
                .iter()
                .all(|member| own[*member] == read[*member])
        });
        let operation_id = target.operation_id().to_owned();
        let applied = self
            .measure_records(&operation_id, i64::MAX, &params)
            .await?;
        let records = self.trace_records(&operation_id).await?;
        let applied = in_change_order(&records, applied);
        // An operation typed by a typing record reads its earlier records in the names of the
        // version (A15.9, A27.2).
        let applied = conform_names(&target, &definition, applied, pinned).map_err(|message| {
            RuntimeError::Internal(format!("operation {operation_id}: {message}"))
        })?;
        let mut measure = if pinned {
            measure_pinned_applied(&params, &definition, &step_types, &applied)?
        } else {
            measure_applied(&params, &definition, &step_types, &applied)?
        };
        let departures = match measure["departures"].take() {
            Value::Array(departures) => departures,
            _ => Vec::new(),
        };
        Ok(json!({
            "operation": operation_id,
            "type": read,
            "pinned": pinned,
            "counts": counts(&departures),
            "departures": departures,
        }))
    }
}

/// The departures counted by kind, the largest count first and then by kind.
fn counts(departures: &[Value]) -> Vec<Value> {
    let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
    for departure in departures {
        if let Some(kind) = departure["kind"].as_str() {
            *by_kind.entry(kind).or_default() += 1;
        }
    }
    let mut counted: Vec<(&str, usize)> = by_kind.into_iter().collect();
    counted.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
    counted
        .into_iter()
        .map(|(kind, count)| json!({ "kind": kind, "count": count }))
        .collect()
}
