use super::*;

/// A choice at this read, or the first undecided selector / all failed selectors.
#[derive(Clone)]
pub(super) struct Selection {
    pub name: Option<String>,
    by: Option<&'static str>,
    since: Option<i64>,
    records: Vec<i64>,
    excluded: BTreeSet<String>,
    gap: Option<Value>,
}

impl Selection {
    pub(super) fn pending(definition: &OperationType) -> Self {
        Self {
            name: None,
            by: None,
            since: None,
            records: Vec::new(),
            excluded: definition
                .variants
                .iter()
                .flat_map(|v| v.steps.iter().cloned())
                .collect(),
            gap: None,
        }
    }

    pub fn asks(&self, step: &str) -> bool {
        !self.excluded.contains(step)
    }

    /// Read a recorded act on its original variant even if the current selection changed.
    pub(super) fn for_recorded_steps(
        &self,
        definition: &OperationType,
        steps: &[&str],
    ) -> Result<Self, String> {
        let Some(variant) = definition.variants.iter().find(|variant| {
            variant
                .steps
                .iter()
                .any(|step| steps.contains(&step.as_str()) && !self.asks(step))
        }) else {
            return Ok(self.clone());
        };
        let mut selection = Self::pending(definition);
        selection.choose(definition, &variant.name)?;
        Ok(selection)
    }

    fn choose(&mut self, definition: &OperationType, name: &str) -> Result<(), String> {
        let variant = definition
            .variants
            .iter()
            .find(|variant| variant.name == name)
            .ok_or_else(|| {
                format!(
                    "operation type {} declares no variant {name}",
                    definition.id
                )
            })?;
        self.name = Some(name.to_owned());
        for step in &variant.steps {
            self.excluded.remove(step);
        }
        Ok(())
    }

    pub fn view(&self) -> Value {
        json!({"name":self.name, "by":self.by,
            "since":self.since.map(crate::pack::format_time), "records":self.records})
    }

    pub fn item(&self, places: &Places, opener: &Value) -> Option<Value> {
        let mut item = self.gap.clone()?;
        item["supplier"] = opener.clone();
        for missing in item
            .get_mut("missing")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(field) = missing["field"].as_str() {
                let slot = missing["slot"].as_str().map(str::to_owned);
                let found = places
                    .get(&(field.to_owned(), slot))
                    .cloned()
                    .unwrap_or_default();
                missing["places"] = json!(found.places);
                missing["stated_in_part"] = json!(found.stated_in_part);
            }
        }
        Some(item)
    }

    pub fn wait(&self, opener: &Value) -> Option<Value> {
        let gap = self.gap.as_ref()?;
        let mut wait = json!({"kind":gap["kind"], "suppliers":[opener]});
        if let Some(variant) = gap.get("variant") {
            wait["variant"] = variant.clone();
        }
        Some(wait)
    }
}

/// Read a selector's term with A3.2's missing/failing distinction. An unbound fact subject is
/// always missing, including a test for absence, because its identity has not been chosen.
fn judge(context: &Context<'_>, term: &Term) -> (Option<Value>, bool, Vec<i64>) {
    let (field, check, subject, absent) = match term {
        Term::Fact(fact) => {
            let subject = context.subject(&fact.slot, None, None);
            let missing = matches!(subject, Subject::Unbound { .. })
                || (fact.present.is_none() && context.fact(&fact.field, &subject).is_none());
            (Some(fact.field.as_str()), None, Some(subject), missing)
        }
        Term::Check(check) => {
            let subject = context.subject(&check.slot, None, None);
            let missing = context.state.latest_result(&check.name, &subject).is_none();
            (None, Some(check.name.as_str()), Some(subject), missing)
        }
        _ => (None, None, None, false),
    };
    if absent {
        let mut missing = json!({});
        if let Some(field) = field {
            missing["field"] = json!(field);
        }
        if let Some(check) = check {
            missing["check"] = json!(check);
        }
        if let Some(subject) = subject {
            match subject {
                Subject::Identity { slot, identity } => {
                    missing["slot"] = json!(slot);
                    missing["identity"] = json!(identity);
                }
                Subject::Unbound { slot } => missing["slot"] = json!(slot),
                Subject::Operation => {}
            }
        }
        return (Some(missing), false, Vec::new());
    }
    let mut records = Vec::new();
    let holds = context.holds_with_records(term, None, None, Some(&mut records));
    (None, !holds, records)
}

pub(super) fn select(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    state: &State,
    records: &[Applied],
    rules: &HashMap<&str, Vec<(usize, &Rule)>>,
    order: &[String],
) -> Result<Selection, String> {
    select_with_exclusions(definition, step_types, state, records, rules, order, None)
}

pub(super) fn select_with_exclusions(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    state: &State,
    records: &[Applied],
    rules: &HashMap<&str, Vec<(usize, &Rule)>>,
    order: &[String],
    excluded: Option<&inference::Excluded>,
) -> Result<Selection, String> {
    let mut selection = Selection::pending(definition);
    if definition.variants.is_empty() {
        return Ok(selection);
    }
    // A pin wins without reading any selector. Records arrive in section 9's order for the
    // read's basis, so the last applicable pin wins, as the last fact or check result does.
    if let Some((record, variant)) = records
        .iter()
        .rev()
        .find_map(|record| match &record.payload {
            Payload::Variant { variant } => Some((record, variant)),
            _ => None,
        })
    {
        selection.choose(definition, variant)?;
        selection.by = Some("record");
        selection.since = Some(record.observed_us);
        selection.records.push(record.sequence);
        return Ok(selection);
    }
    let mut common = HashMap::new();
    let mut inference = inference::Index::new(definition, step_types, state, records, &selection)?;
    if let Some(excluded) = excluded {
        inference.exclude(excluded);
    }
    let mut failed = Vec::new();
    for variant in &definition.variants {
        let mut missing = Vec::new();
        let mut first_failure = None;
        let mut cites = Vec::new();
        for term in definition.condition_leaves(&variant.when) {
            // Common completion uses the ordinary step evaluator. Variant-specific steps are
            // absent during selection, so their recorded acts cannot select themselves.
            if let Term::Step(step) = term {
                if selection.asks(&step.name) && !common.contains_key(&step.name) {
                    for name in order {
                        if selection.asks(name) && !common.contains_key(name) {
                            steps::evaluate_step(
                                definition,
                                step_types,
                                state,
                                rules,
                                &mut common,
                                name,
                                &selection,
                                &inference,
                            )?;
                        }
                        if *name == step.name {
                            break;
                        }
                    }
                }
            }
            let context = Context {
                state,
                evals: &common,
                definition,
                step_types,
            };
            let (absent, failing, read) = judge(&context, term);
            missing.extend(absent);
            if failing && first_failure.is_none() {
                first_failure = Some(json!(term));
            }
            cites.extend(read);
        }
        if let Some(term) = first_failure {
            failed.push(json!({"name":variant.name, "term":term}));
        } else if !missing.is_empty() {
            selection.gap = Some(
                json!({"kind":"variant_undecided", "variant":variant.name, "missing":missing}),
            );
            return Ok(selection);
        } else {
            selection.choose(definition, &variant.name)?;
            selection.by = Some("selector");
            cites.sort_unstable();
            cites.dedup();
            selection.since = records
                .iter()
                .filter(|record| cites.contains(&record.sequence))
                .map(|record| record.observed_us)
                .max();
            selection.records = cites;
            return Ok(selection);
        }
    }
    selection.gap = Some(json!({"kind":"variant_none", "variants":failed}));
    Ok(selection)
}

#[cfg(test)]
#[path = "variant_tests.rs"]
mod tests;
