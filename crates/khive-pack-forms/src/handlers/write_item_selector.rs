//! Rule item selectors are confined to the items staged for this form revision.

use std::collections::HashMap;

use khive_runtime::RuntimeError;
use serde_json::Value;
use uuid::Uuid;

use super::params;
use crate::store::{invalid, scalar};
use crate::text::normalize;

pub(super) fn key(form: &str, order: &Value, label: &str) -> String {
    format!(
        "{form}/item:{}:{}",
        scalar(order).unwrap_or_default(),
        normalize(label)
    )
}

#[derive(Default)]
pub(super) struct Items {
    by_key: HashMap<String, Uuid>,
    by_label: HashMap<String, Vec<Uuid>>,
}

impl Items {
    pub fn insert(&mut self, key: String, label: &str, id: Uuid) {
        self.by_key.insert(key, id);
        self.by_label.entry(normalize(label)).or_default().push(id);
    }

    pub fn label(&self, form: &str, label: &str) -> Result<Uuid, RuntimeError> {
        match self.by_label.get(&normalize(label)).map(Vec::as_slice) {
            Some([one]) => Ok(*one),
            Some([_, _, ..]) => Err(invalid(format!(
                "more than one item on {form} is labelled \"{label}\""
            ))),
            _ => Err(invalid(format!(
                "no item on {form} is labelled \"{label}\""
            ))),
        }
    }

    pub fn select(&self, form: &str, selector: &Value) -> Result<Uuid, RuntimeError> {
        let Value::Object(args) = selector else {
            let label = scalar(selector)
                .filter(|label| !label.trim().is_empty())
                .ok_or_else(|| invalid("item must be a non-empty label or {label, order}"))?;
            return self.label(form, label.trim());
        };
        if args.len() != 2 || args.keys().any(|key| key != "label" && key != "order") {
            return Err(invalid(
                "an item selector must contain exactly label and order",
            ));
        }
        let label = params::text(args, "label")?;
        let order = params::number(args, "order")?;
        if order.as_f64().is_some_and(|number| number.fract() != 0.0) {
            return Err(invalid(format!(
                "item selector order must have no fractional part; got {order}"
            )));
        }
        self.by_key
            .get(&key(form, &order, &label))
            .copied()
            .ok_or_else(|| {
                invalid(format!(
                    "no item on {form} is labelled \"{label}\" at order {order}"
                ))
            })
    }
}
