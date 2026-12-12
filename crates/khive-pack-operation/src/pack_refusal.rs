//! Refusals as the caller receives them, a refusal raised inside a unit included.

use std::any::Any;

use khive_storage::{AtomicUnitOp, StorageCapability, StorageError};
use khive_types::{Details, KhiveError};

use super::{OperationPack, Refusal, RuntimeError};

/// A refusal as the caller receives it: an invalid input whose message names the verb and the
/// refusal, with the refusal's code in `details.refusal`, which the wire error gives as `code`.
pub(super) fn refusal_error(verb: &str, refusal: Refusal) -> RuntimeError {
    RuntimeError::Khive(
        KhiveError::invalid_input(format!("{verb}: {refusal}"))
            .with_details(Details::new([("refusal", refusal.code)])),
    )
}

/// A refusal raised inside a unit, carried out of it as the unit's error.
#[derive(Debug)]
struct UnitRefusal {
    verb: String,
    refusal: Refusal,
}

impl std::fmt::Display for UnitRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.verb, self.refusal)
    }
}

impl std::error::Error for UnitRefusal {}

/// A refusal raised inside a unit rolls the unit back; `run_unit` gives it to the caller as the
/// refusal it is, never as a storage failure.
pub(super) fn refuse(verb: &str, refusal: Refusal) -> StorageError {
    StorageError::driver(
        StorageCapability::Sql,
        verb.to_owned(),
        UnitRefusal {
            verb: verb.to_owned(),
            refusal,
        },
    )
}

/// The refusal a unit raised, when `error` is one: the unit's own error, or the writer's report
/// of the request it rolled back because the unit returned it.
fn unit_refusal(error: &StorageError) -> Option<&UnitRefusal> {
    let error = match error.without_sqlite_write_stage() {
        StorageError::WriterTaskRequestFailed { source, .. } => source.without_sqlite_write_stage(),
        other => other,
    };
    match error {
        StorageError::Driver { source, .. } => (**source).downcast_ref::<UnitRefusal>(),
        _ => None,
    }
}

impl OperationPack {
    /// Run one unit in a transaction; a refusal the unit raised comes back as that refusal.
    pub(super) async fn run_unit(
        &self,
        op: AtomicUnitOp,
    ) -> Result<Box<dyn Any + Send>, RuntimeError> {
        self.runtime
            .sql()
            .atomic_unit(op)
            .await
            .map_err(|error| match unit_refusal(&error) {
                Some(unit) => refusal_error(&unit.verb, unit.refusal.clone()),
                None => RuntimeError::from(error),
            })
    }
}

#[cfg(test)]
#[path = "pack_refusal_tests.rs"]
mod tests;
