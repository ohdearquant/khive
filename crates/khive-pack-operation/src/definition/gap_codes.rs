//! Gap selectors stay beside the input or requirement they describe (ADR-222 A5.3).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{check_name, Refusal, Requirement, Scope, StepSpec};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputGapCode {
    pub code: String,
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    pub party: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequirementGapCode {
    pub code: String,
    pub requirement: String,
    pub state: String,
    pub party: String,
}

fn party_for(
    owner: &str,
    parties: &mut BTreeMap<String, String>,
    code: &str,
    party: &str,
) -> Result<(), Refusal> {
    check_name("gap code", code)?;
    check_name("gap party", party)?;
    if let Some(previous) = parties.insert(code.to_owned(), party.to_owned()) {
        if previous != party {
            return Err(Refusal::new(
                "duplicate_gap_code",
                format!("{owner}: gap code {code} names both {previous} and {party} as its party"),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_inputs(
    owner: &str,
    requires: &[Requirement],
    codes: &[InputGapCode],
) -> Result<(), Refusal> {
    let mut parties = BTreeMap::new();
    let mut selectors = BTreeMap::new();
    for gap in codes {
        party_for(owner, &mut parties, &gap.code, &gap.party)?;
        if !requires
            .iter()
            .any(|need| need.field == gap.field && need.slot == gap.slot)
        {
            return Err(Refusal::new(
                "unknown_input",
                format!(
                    "{owner}: gap code {} names no required input ({}, {:?})",
                    gap.code, gap.field, gap.slot
                ),
            ));
        }
        let selector = (&gap.field, &gap.slot);
        if let Some(previous) = selectors.insert(selector, &gap.code) {
            if previous != &gap.code {
                return Err(Refusal::new(
                    "duplicate_gap_code",
                    format!(
                        "{owner}: input ({}, {:?}) names both {previous} and {} as its gap code",
                        gap.field, gap.slot, gap.code
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn check_type(
    owner: &str,
    codes: &[RequirementGapCode],
    steps: &[StepSpec],
    scope: &Scope<'_>,
    requirements: &BTreeSet<&str>,
) -> Result<(), Refusal> {
    let mut parties = BTreeMap::new();
    let mut selectors = BTreeMap::new();
    for gap in codes {
        if !matches!(gap.state.as_str(), "unknown" | "unmet" | "stale") {
            return Err(Refusal::new(
                "unsupported_gap_state",
                format!(
                    "{owner}: gap code {} has state {:?}; use unknown, unmet or stale",
                    gap.code, gap.state
                ),
            ));
        }
        if !requirements.contains(gap.requirement.as_str()) {
            return Err(Refusal::new(
                "unknown_requirement",
                format!(
                    "{owner}: gap code {} names undeclared requirement {}",
                    gap.code, gap.requirement
                ),
            ));
        }
        let selector = (&gap.requirement, &gap.state);
        if let Some(previous) = selectors.insert(selector, &gap.code) {
            if previous != &gap.code {
                return Err(Refusal::new(
                    "duplicate_gap_code",
                    format!(
                        "{owner}: requirement {} in state {} names both {previous} and {} as its gap code",
                        gap.requirement, gap.state, gap.code
                    ),
                ));
            }
        }
    }
    for (code, party) in codes.iter().map(|gap| (&gap.code, &gap.party)).chain(
        steps
            .iter()
            .flat_map(|step| step.gap_codes.iter().map(|gap| (&gap.code, &gap.party))),
    ) {
        party_for(owner, &mut parties, code, party)?;
        if !scope.slots.contains_key(party.as_str()) {
            return Err(Refusal::new(
                "unknown_slot",
                format!("{owner}: gap code {code} names undeclared party slot {party}"),
            ));
        }
    }
    Ok(())
}
