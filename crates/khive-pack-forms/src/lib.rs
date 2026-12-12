//! A typed graph of printed forms: issuers, forms, sections, items, the fields
//! items mean, choice values and printed rules, with verbs to load forms,
//! decide what a new item means, resolve wordings and check a set of answers.

mod handlers;
mod pack;
mod store;
mod text;
pub(crate) mod vocab;

pub use pack::FormsPack;

/// Maximum compact JSON byte length of the fields array in one complete reply.
pub const FIELDS_BUDGET_BYTES: usize = 1_048_576;

/// The number of forms graphs this process has loaded, for tests that count the loads a call
/// makes. Not part of the pack's interface.
#[doc(hidden)]
pub use store::graph_loads;
