use std::sync::{Arc, Weak};

use khive_types::Namespace;

use crate::KhiveRuntime;

/// Opaque identity of an actual opened backend instance. It is deliberately not
/// a configured path, actor, principal, token, or persistable credential.
#[derive(Clone)]
pub struct EntityIndexStoreIdentity(Weak<khive_db::ConnectionPool>);

impl PartialEq for EntityIndexStoreIdentity {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for EntityIndexStoreIdentity {}
impl std::fmt::Debug for EntityIndexStoreIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EntityIndexStoreIdentity(..)")
    }
}

impl KhiveRuntime {
    /// Capture this backend instance for an explicit maintenance binding. A
    /// newly opened runtime requires a new binding, even for the same pathname.
    pub fn entity_index_store_identity(&self) -> EntityIndexStoreIdentity {
        EntityIndexStoreIdentity(Arc::downgrade(&self.backend().pool_arc()))
    }
}

/// Distinct current authority states; errors never imply absence or permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntityIndexAuthorityDecision {
    Allowed,
    Denied,
    GateError,
    MissingBinding,
}

/// One synchronous current-authority check for the actual store and namespace.
/// The host owns the dedicated principal and Gate composition; recovery retains
/// only this checker. No built-in implementation or ambient fallback is supplied.
///
/// The second check follows preparation and a fresh live-row read, immediately
/// before requesting the publication transaction. No checker runs while a SQL
/// writer is held. The writer only revalidates the authorized namespace and the
/// existing source/generation guards. Checks must be bounded and side-effect free.
pub trait EntityIndexMaintenanceAuthority: Send + Sync {
    fn check(
        &self,
        store: &EntityIndexStoreIdentity,
        live_namespace: &Namespace,
    ) -> EntityIndexAuthorityDecision;
}

#[derive(Clone)]
pub(in crate::curation) struct RecoveryAuthority {
    pub checker: Arc<dyn EntityIndexMaintenanceAuthority>,
    pub store: EntityIndexStoreIdentity,
}

impl RecoveryAuthority {
    pub fn check(&self, namespace: &str) -> EntityIndexAuthorityDecision {
        let Ok(namespace) = Namespace::parse(namespace) else {
            return EntityIndexAuthorityDecision::Denied;
        };
        self.checker.check(&self.store, &namespace)
    }
}
