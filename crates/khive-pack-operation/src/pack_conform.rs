//! `operation.conform` (ADR-222 section 12, A15.8, A38.5): how operations' histories depart from a
//! version of a type. With one operation alone, the version it pins; with `type` and `version`, a
//! published version; with `proposal`, a version 1 proposal's candidate, or the version published
//! from it. Over a list of operations it gives counts only. It writes nothing.

use std::collections::BTreeSet;

use serde_json::json;

use super::conformance::{measure_applied, measure_pinned_applied, CONFORM_RECORD_LIMIT};
use super::proposing::in_change_order;
use super::typing::conform_names;
use super::{
    Applied, BTreeMap, HashMap, NamespaceToken, OperationPack, OperationType, Params, Refusal,
    RuntimeError, StepType, Target, Value, VerbRegistry,
};
use crate::trace::TraceRecord;

/// The most operations one call reads (A38.5).
pub(super) const POPULATION_LIMIT: usize = 10_000;

/// The most records one `conform` or `replay` call over a list of operations reads before it is
/// cut (A41.1): each record the call reads of an operation counts once, whatever the operation
/// comes to, and for `replay` each record of each moment's prefix once more. Set from `tests/call_budget_measure.rs`: conform reads about 2.4 us per
/// record and a moment's frontier about 13 us plus 0.24 us per prefix record, so a call reads for
/// about two and a half seconds at most on the machine measured. At least [`RECORD_LIMIT_READ`], so a call
/// naming one operation is never cut by it.
pub(super) const CALL_RECORD_BUDGET: usize = 1_048_576;

/// The records the read of an operation past [`CONFORM_RECORD_LIMIT`] takes to find it past,
/// each drawn from the budget (A41.1).
pub(super) const RECORD_LIMIT_READ: usize = CONFORM_RECORD_LIMIT + 1;

const _: () = assert!(CALL_RECORD_BUDGET >= RECORD_LIMIT_READ);

/// The version a conform call reads, as the reply names it.
pub(super) struct Version {
    pub(super) read: Value,
    pub(super) definition: OperationType,
    pub(super) step_types: HashMap<String, StepType>,
}

/// One operation read against a version: its departures, or why it was not measured.
pub(super) enum Reading {
    Departures(Vec<Value>),
    NotMeasured {
        reason: &'static str,
        message: String,
    },
}

impl OperationPack {
    pub(super) async fn conform(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        if params.opt_value("operations").is_some() {
            if params.opt_value("operation").is_some() {
                return Err(params.invalid("operation and operations are not given together"));
            }
            return self.conform_population(params, registry, token).await;
        }
        let operation = params.str("operation")?;
        // The operation first: one the call does not read is not found before a type is read.
        let target = self.load_target(&operation, token).await?;
        let own = match &target {
            Target::Typed(loaded) => Some(loaded.type_view()),
            Target::Untyped { .. } => None,
        };
        let version = match self.named_version(&params, registry, token).await? {
            Some(version) => version,
            None => {
                let Target::Typed(loaded) = &target else {
                    return Err(params.invalid(format!(
                        "operation {operation} was opened with no type; name type and version, or proposal"
                    )));
                };
                Version {
                    read: loaded.type_view(),
                    definition: loaded.definition.clone(),
                    step_types: loaded.step_types.clone(),
                }
            }
        };
        let pinned = pins(own.as_ref(), &version.read);
        let operation_id = target.operation_id().to_owned();
        let departures = match self
            .conform_reading(&params, &target, &version, pinned)
            .await?
        {
            Reading::Departures(departures) => departures,
            Reading::NotMeasured { message, .. } => return Err(params.invalid(message)),
        };
        Ok(json!({
            "operation": operation_id,
            "type": version.read,
            "pinned": pinned,
            "counts": counts(&departures),
            "departures": departures,
        }))
    }

    /// `conform` over a list of operations (A38.5): every id is read before any is measured, so an
    /// id the call cannot read refuses the call; the reply holds counts and no operation id,
    /// identity or value.
    async fn conform_population(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.conform_within(params, registry, token, CALL_RECORD_BUDGET)
            .await
    }

    /// `conform` over a list of operations reading at most `limit` records and the one read
    /// that crosses it (A41.1): every read is charged, whatever the operation comes to. The
    /// operations are read in the order of their ids, and the first whose read takes the call
    /// past `limit` is counted under `call_limit`, as is every one after it, and no later
    /// operation's records are read (A41.2).
    pub(super) async fn conform_within(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        limit: usize,
    ) -> Result<Value, RuntimeError> {
        let ids = population(&params)?;
        let Some(version) = self.named_version(&params, registry, token).await? else {
            return Err(params.invalid("operations is given with type and version, or proposal"));
        };
        let mut targets = Vec::with_capacity(ids.len());
        for id in &ids {
            targets.push(self.load_target(id, token).await?);
        }
        targets.sort_by(|left, right| left.operation_id().cmp(right.operation_id()));
        let mut tally = Tally::default();
        let mut budget = Budget::new(limit);
        for target in &targets {
            if budget.is_cut() {
                tally.skip(call_limit(limit));
                continue;
            }
            let own = match target {
                Target::Typed(loaded) => Some(loaded.type_view()),
                Target::Untyped { .. } => None,
            };
            let pinned = pins(own.as_ref(), &version.read);
            let applied = self.version_records(target, &version, pinned).await?;
            if !budget.spend(applied.as_ref().map_or(RECORD_LIMIT_READ, Vec::len)) {
                tally.skip(call_limit(limit));
                continue;
            }
            let Some(applied) = applied else {
                tally.skip(record_limit());
                continue;
            };
            match departures(&params, &version, &applied, pinned)? {
                Reading::Departures(found) => tally.add(&found),
                skipped @ Reading::NotMeasured { .. } => tally.skip(skipped),
            }
        }
        Ok(tally.reply(version.read, targets.len()))
    }

    /// The version named by `type` and `version`, or by `proposal`; none when neither is given.
    pub(super) async fn named_version(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Option<Version>, RuntimeError> {
        let type_id = params.opt_str("type")?;
        let version = params.opt_i64("version")?;
        let type_namespace = params.opt_str("type_namespace")?;
        if let Some(id) = params.opt_str("proposal")? {
            if type_id.is_some() || version.is_some() {
                return Err(params.invalid("proposal is not given with type or version"));
            }
            if type_namespace.is_some() {
                return Err(params.invalid("type_namespace is not given with proposal"));
            }
            let (read, definition, step_types) =
                self.proposal_version(params, registry, token, &id).await?;
            return Ok(Some(Version {
                read,
                definition,
                step_types,
            }));
        }
        let Some(type_id) = type_id else {
            if version.is_some() || type_namespace.is_some() {
                return Err(params.invalid("version and type_namespace are given only with type"));
            }
            return Ok(None);
        };
        let version = version.ok_or_else(|| params.invalid("version is required with type"))?;
        let published = self
            .published_type(params, &type_id, version, type_namespace.as_deref(), token)
            .await?;
        let read = json!({
            "namespace": published.namespace,
            "id": type_id,
            "version": version,
            "digest": published.digest,
        });
        Ok(Some(Version {
            read,
            definition: published.definition,
            step_types: published.step_types.into_iter().collect(),
        }))
    }

    /// One operation's departures from `version`, or the bound that kept it from being measured.
    async fn conform_reading(
        &self,
        params: &Params,
        target: &Target,
        version: &Version,
        pinned: bool,
    ) -> Result<Reading, RuntimeError> {
        match self.version_records(target, version, pinned).await? {
            Some(applied) => departures(params, version, &applied, pinned),
            None => Ok(record_limit()),
        }
    }

    /// One operation's records as a read of `version` takes them, in the order conform reads
    /// them; none past [`CONFORM_RECORD_LIMIT`].
    pub(super) async fn version_records(
        &self,
        target: &Target,
        version: &Version,
        pinned: bool,
    ) -> Result<Option<Vec<Applied>>, RuntimeError> {
        Ok(self.version_read(target, version, pinned).await?.0)
    }

    /// `version_records` beside the operation's highest record sequence, taken in the same read
    /// as its records (A41.3).
    pub(super) async fn version_read(
        &self,
        target: &Target,
        version: &Version,
        pinned: bool,
    ) -> Result<(Option<Vec<Applied>>, i64), RuntimeError> {
        let operation_id = target.operation_id();
        let (applied, highest) = self.records_and_highest(operation_id).await?;
        let Some(applied) = applied else {
            return Ok((None, highest));
        };
        let records = self.trace_records(operation_id).await?;
        let applied = in_read(target, version, pinned, applied, records, highest)?;
        Ok((Some(applied), highest))
    }
}

/// The records one read took, in the order conform reads them. The change groups come from the
/// records at or below `highest` alone, so a record appended after that read, which it did not
/// take, moves none of them.
pub(super) fn in_read(
    target: &Target,
    version: &Version,
    pinned: bool,
    applied: Vec<Applied>,
    mut records: Vec<TraceRecord>,
    highest: i64,
) -> Result<Vec<Applied>, RuntimeError> {
    records.retain(|record| record.sequence <= highest);
    in_version(target, version, pinned, applied, &records)
}

/// The records one read took, in the order conform reads them against `version`, from `records`
/// already cut at the read's highest sequence. Two versions read over one read take the same
/// records in the same groups.
pub(super) fn in_version(
    target: &Target,
    version: &Version,
    pinned: bool,
    applied: Vec<Applied>,
    records: &[TraceRecord],
) -> Result<Vec<Applied>, RuntimeError> {
    let applied = in_change_order(records, applied);
    // An operation typed by a typing record reads its earlier records in the names of the
    // version (A15.9, A27.2).
    conform_names(target, &version.definition, applied, pinned).map_err(|message| {
        RuntimeError::Internal(format!("operation {}: {message}", target.operation_id()))
    })
}

/// The records a call over a list of operations has read of its budget (A41.1). Every read is
/// charged, whatever the operation it reads comes to; once a read would take the call past the
/// budget, that operation and every later one are left out, and no later operation's records are
/// read (A41.2).
pub(super) struct Budget {
    limit: usize,
    spent: usize,
    cut: bool,
}

impl Budget {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            spent: 0,
            cut: false,
        }
    }

    /// Whether an earlier operation took the call past its budget.
    pub(super) fn is_cut(&self) -> bool {
        self.cut
    }

    /// Draws `cost` records read from what is left, or, when they do not fit, cuts the call; a
    /// call already cut draws nothing.
    pub(super) fn spend(&mut self, cost: usize) -> bool {
        if !self.cut {
            match self.spent.checked_add(cost) {
                Some(spent) if spent <= self.limit => self.spent = spent,
                _ => self.cut = true,
            }
        }
        !self.cut
    }
}

/// An operation past the call's record budget (A41.2), which a population read counts as not
/// measured.
pub(super) fn call_limit(limit: usize) -> Reading {
    Reading::NotMeasured {
        reason: "call_limit",
        message: format!("call record budget reached: at most {limit} records in one call"),
    }
}

/// An operation past the record limit, which a population read counts as not measured.
pub(super) fn record_limit() -> Reading {
    Reading::NotMeasured {
        reason: "record_limit",
        message: format!(
            "conformance record limit exceeded: at most {CONFORM_RECORD_LIMIT} applying records"
        ),
    }
}

/// The departures of records `version_records` read, or the work limit that kept them from being
/// measured.
pub(super) fn departures(
    params: &Params,
    version: &Version,
    applied: &[Applied],
    pinned: bool,
) -> Result<Reading, RuntimeError> {
    // The version the operation pins reads its acts on the steps they were recorded on. Any
    // other version places them by act type and slot (A3.6, A23.6).
    if let Err(message) = crate::frontier::check_work(&version.definition, applied, pinned) {
        return Ok(Reading::NotMeasured {
            reason: "work_limit",
            message,
        });
    }
    let mut measure = if pinned {
        measure_pinned_applied(params, &version.definition, &version.step_types, applied)?
    } else {
        measure_applied(params, &version.definition, &version.step_types, applied)?
    };
    Ok(Reading::Departures(match measure["departures"].take() {
        Value::Array(departures) => departures,
        _ => Vec::new(),
    }))
}

/// Whether the version read is the one the operation pins, however it was named.
pub(super) fn pins(own: Option<&Value>, read: &Value) -> bool {
    own.is_some_and(|own| {
        ["namespace", "id", "version", "digest"]
            .iter()
            .all(|member| own[*member] == read[*member])
    })
}

/// The `operations` list: 1 to [`POPULATION_LIMIT`] ids, none repeated.
pub(super) fn population(params: &Params) -> Result<Vec<String>, RuntimeError> {
    population_in(params, "operations")
}

/// A list of 1 to [`POPULATION_LIMIT`] operation ids, none repeated, given as `key`.
pub(super) fn population_in(params: &Params, key: &str) -> Result<Vec<String>, RuntimeError> {
    let Some(Value::Array(items)) = params.opt_value(key) else {
        return Err(params.invalid(format!("{key} must be an array of operation ids")));
    };
    if items.is_empty() {
        return Err(params.invalid(format!("{key} must name at least one operation")));
    }
    if items.len() > POPULATION_LIMIT {
        return Err(params.refused(Refusal::new(
            "replay_too_large",
            format!(
                "{key} names {} operations; at most {POPULATION_LIMIT} are read in one call",
                items.len()
            ),
        )));
    }
    let mut seen = BTreeSet::new();
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.as_str().filter(|id| !id.is_empty()) else {
            return Err(params.invalid(format!("{key} must be an array of operation ids")));
        };
        if !seen.insert(id) {
            return Err(params.invalid(format!("{key} names {id} more than once")));
        }
        ids.push(id.to_owned());
    }
    Ok(ids)
}

/// Departure counts over a population (A38.5): a kind counts the operations with at least one
/// departure of that kind, and a kind at a step the operations with that kind at that step.
#[derive(Default)]
pub(super) struct Tally {
    kinds: BTreeMap<String, usize>,
    steps: BTreeMap<String, BTreeMap<String, usize>>,
    not_measured: BTreeMap<&'static str, usize>,
}

impl Tally {
    pub(super) fn add(&mut self, departures: &[Value]) {
        let mut kinds = BTreeSet::new();
        let mut steps = BTreeSet::new();
        for departure in departures {
            let Some(kind) = departure["kind"].as_str() else {
                continue;
            };
            kinds.insert(kind);
            if let Some(step) = departure["step"].as_str() {
                steps.insert((kind, step));
            }
        }
        for kind in kinds {
            *self.kinds.entry(kind.to_owned()).or_default() += 1;
        }
        for (kind, step) in steps {
            *self
                .steps
                .entry(kind.to_owned())
                .or_default()
                .entry(step.to_owned())
                .or_default() += 1;
        }
    }

    /// One operation not measured, counted under its reason.
    pub(super) fn skip(&mut self, reading: Reading) {
        if let Reading::NotMeasured { reason, .. } = reading {
            *self.not_measured.entry(reason).or_default() += 1;
        }
    }

    pub(super) fn reply(self, read: Value, operations: usize) -> Value {
        let not_measured: usize = self.not_measured.values().sum();
        let mut kinds: Vec<(String, usize)> = self.kinds.into_iter().collect();
        kinds.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        let counts: Vec<Value> = kinds
            .into_iter()
            .map(|(kind, count)| {
                let mut steps: Vec<(String, usize)> = self
                    .steps
                    .get(&kind)
                    .map(|steps| steps.iter().map(|(step, n)| (step.clone(), *n)).collect())
                    .unwrap_or_default();
                steps
                    .sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
                let steps: Vec<Value> = steps
                    .into_iter()
                    .map(|(step, count)| json!({ "step": step, "count": count }))
                    .collect();
                json!({ "kind": kind, "count": count, "steps": steps })
            })
            .collect();
        let reasons: Vec<Value> = self
            .not_measured
            .into_iter()
            .map(|(reason, count)| json!({ "reason": reason, "count": count }))
            .collect();
        json!({
            "type": read,
            "operations": operations,
            "measured": operations - not_measured,
            "counts": counts,
            "not_measured": reasons,
            "record_limit": CONFORM_RECORD_LIMIT,
        })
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
