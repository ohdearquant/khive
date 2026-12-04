use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{check_name, condition_leaves, FactField, Governing, Refusal, Scope, Term};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Variant {
    pub name: String,
    pub when: Vec<Term>,
    pub steps: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VariantInput {
    name: String,
    when: Value,
    steps: Vec<String>,
}

pub(super) fn compile_variants(
    scope: &Scope<'_>,
    inputs: &[VariantInput],
    facts: Option<&[FactField]>,
) -> Result<Vec<Variant>, Refusal> {
    let mut seen = BTreeSet::new();
    inputs
        .iter()
        .map(|input| {
            check_name("variant", &input.name)?;
            if !seen.insert(input.name.as_str()) {
                return Err(Refusal::new(
                    "duplicate_variant",
                    format!("{}: variant {} is declared twice", scope.type_id, input.name),
                ));
            }
            let when: Vec<Term> = serde_json::from_value(input.when.clone()).map_err(|error| {
                Refusal::new(
                    "invalid_term",
                    format!("{}: variant {} takes one conjunction: {error}", scope.type_id, input.name),
                )
            })?;
            for term in &when {
                scope.check_term(Governing::Variant { name: &input.name }, term)?;
            }
            for step in &input.steps {
                if !scope.steps.contains_key(step.as_str()) {
                    return Err(Refusal::new(
                        "unknown_step",
                        format!("{}: variant {} names undeclared step {step}", scope.type_id, input.name),
                    ));
                }
            }
            if let Some(facts) = facts {
                for term in condition_leaves(&when, |name| scope.conditions.get(name).copied()) {
                    if let Term::Fact(fact) = term {
                        if !facts.iter().any(|declared| declared.field == fact.field && declared.slot == fact.slot) {
                            return Err(Refusal::new(
                                "unknown_fact_field",
                                format!("{}: variant {} reads {} about {}, which facts does not declare", scope.type_id, input.name, fact.field, super::about_slot(fact.slot.as_deref())),
                            ));
                        }
                    }
                }
            }
            Ok(Variant { name: input.name.clone(), when, steps: input.steps.clone() })
        })
        .collect()
}

#[cfg(test)]
#[path = "variant_tests.rs"]
mod tests;
