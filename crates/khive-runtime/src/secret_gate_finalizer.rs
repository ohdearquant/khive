//! Secret-gate content-manifest exemption finalizer (ADR-115 Amendment 1).
//!
//! Entity constructors and direct ingest share exact-candidate preparation
//! and one caller-owned record/stamp/audit transaction. Production manifests
//! remain empty; nonempty fixtures exist only under cfg(test). Declared note
//! constructors share the same transaction owner; legacy curation and proposal
//! paths remain reservation-only.
#![allow(dead_code)]

#[cfg(test)]
mod acceptance;
pub(crate) mod declaration;
pub(crate) mod entity_admission;
mod entity_direct;
#[cfg(test)]
mod entity_route_tests;
pub(crate) mod entity_transaction;
pub use entity_admission::{
    EntityCandidateContext, EntityCandidateOrigin, EntityCandidatePrepared,
};
pub use entity_direct::EntityCandidateAdmission;
pub use entity_transaction::{EntityCandidateMutation, EntityFinalizationPlan};
pub(crate) mod faults;
pub(crate) mod log_sink;
pub(crate) mod manifest;
pub(crate) mod matrix;
pub(crate) mod note_admission;
mod note_direct;
#[cfg(test)]
mod note_route_tests;
pub(crate) mod note_transaction;
pub(crate) mod outcome;
pub use note_direct::{
    NoteCandidateAdmission, NoteCandidateContext, NoteCandidateMutation, NoteCandidateOrigin,
    NoteCandidatePrepared,
};
#[cfg(test)]
mod route_census;
pub(crate) mod transaction;
