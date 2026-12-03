//! pack-gtd — GTD (Getting Things Done) verb pack for khive.
//!
//! Adds the `task` note kind, task management and reads, and explicit
//! timestamp repair over the notes substrate.

mod census;
mod counts;
pub(crate) mod dependency;
pub mod handlers;
pub mod hook;
mod pack;
mod repair;
mod revisit;
pub mod schema;
pub(crate) mod task_create;
pub(crate) mod vocab;

pub use pack::GtdPack;
pub(crate) use vocab::GTD_SCHEMA_PLAN_STMTS;
