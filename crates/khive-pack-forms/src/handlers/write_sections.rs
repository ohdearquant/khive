//! Staging the nested sections of a form load.

use std::collections::HashMap;

use khive_runtime::RuntimeError;
use khive_types::EdgeRelation;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{map, params, Counts};
use crate::store::{invalid, Writes};
use crate::text::normalize;
use crate::vocab::FORM_SECTION;

pub(super) fn stage_sections(
    writes: &mut Writes,
    form_key: &str,
    parent: Uuid,
    list: &[Value],
    sections: &mut HashMap<String, Uuid>,
    counts: &mut Counts,
) -> Result<(), RuntimeError> {
    for section in list {
        let section = params::entry(section, "section")?;
        let label = params::text(section, "label")?;
        let folded = normalize(&label);
        if sections.contains_key(&folded) {
            return Err(invalid(format!(
                "the document lists section \"{label}\" twice"
            )));
        }
        let id = writes.create_entity(
            FORM_SECTION,
            &label,
            None,
            map([
                ("label", json!(label)),
                ("order", params::number(section, "order")?),
                ("form_key", json!(form_key)),
            ]),
        )?;
        writes.link(parent, EdgeRelation::Contains, id);
        counts.sections += 1;
        sections.insert(folded, id);
        stage_sections(
            writes,
            form_key,
            id,
            params::list(section, "sections")?,
            sections,
            counts,
        )?;
    }
    Ok(())
}
