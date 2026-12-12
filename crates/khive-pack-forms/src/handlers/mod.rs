//! The forms verbs.

#[cfg(test)]
mod boolean_premise_tests;
#[cfg(test)]
mod channel_tests;
mod check;
mod computed;
mod document_format;
mod fields;
mod lines;
mod params;
mod premises;
mod read;
mod replay_computed;
mod replay_premises;
mod resolve;
mod rule_origin;
mod views;
mod write;

use khive_runtime::{KhiveRuntime, NamespaceToken, VerbRegistry};

pub(crate) use check::check;
pub(crate) use fields::fields;
pub(crate) use read::{export, lint, neighbourhood, subjects, terms};
pub(crate) use resolve::resolve;
pub(crate) use write::{add_item, load, refuse_while_replaying, replay, same, split};

/// What every forms verb runs against.
pub(crate) struct Ctx<'a> {
    pub(crate) runtime: &'a KhiveRuntime,
    pub(crate) registry: &'a VerbRegistry,
    pub(crate) token: &'a NamespaceToken,
}
