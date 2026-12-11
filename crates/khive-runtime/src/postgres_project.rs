//! A runtime bound to one Postgres project (ADR-228): the core stores of the packs it serves are
//! one schema of one Postgres database. Compiled only with the `postgres` feature.
//!
//! [`KhiveRuntime::bind_postgres_project`] opens the schema and returns a runtime whose typed
//! accessors read it. Only the verbs each bound pack serves on Postgres dispatch: a pack registered
//! over the bound runtime through [`crate::PackRegistry::register_packs`] takes the runtime's
//! binding, so every other verb refuses by name before its handler runs.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use khive_db_postgres::{OpenMode, OpenOptions, PostgresStore, PostgresStores};
use khive_storage::{
    AtomicUnitOp, Direction, EdgeRelation, EntityStore, EventStore, GraphStore, NeighborHit,
    NeighborQuery, NoteStore, PostgresUrl, SqlAccess, SqlDialect, SqlReader, SqlWriter,
    StorageCapability, StorageError, StorageResult,
};
use uuid::Uuid;

use crate::core_stores::{CoreStoreBinding, CoreStores, RecordRow};
use crate::error::{RuntimeError, RuntimeResult};
use crate::runtime::KhiveRuntime;

/// The name refusals give a Postgres project's binding.
const BACKEND: &str = "postgres";

/// The lease of the writer claim a read-write binding holds. The binding renews it every third
/// of the lease. A process that ends without releasing leaves its claim live for at most one
/// lease, which is how long a read-write bind of the same schema waits for it.
const WRITER_CLAIM_LEASE: Duration = Duration::from_secs(60);

/// How long past one lease a read-write bind still waits for a claim another holder keeps,
/// to cover the clock and renewal skew between the two processes.
const WRITER_CLAIM_WAIT_MARGIN: Duration = Duration::from_secs(5);

/// The verbs each pack serves from a Postgres project. A pack not listed is not served there.
const SERVED_VERBS: &[(&str, &[&str])] = &[("kg", &["get", "neighbors", "context"])];

/// One Postgres project: the database `url` names, the `schema` that holds the project,
/// whether this runtime may write it, and the options the connection opens with.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct PostgresProject {
    pub url: PostgresUrl,
    pub schema: String,
    pub access: OpenMode,
    pub options: OpenOptions,
}

impl PostgresProject {
    pub fn new(url: PostgresUrl, schema: impl Into<String>, access: OpenMode) -> Self {
        Self {
            url,
            schema: schema.into(),
            access,
            options: OpenOptions::default(),
        }
    }

    /// This project with `path` as the PEM file of trusted root certificates for
    /// `sslmode=verify-full`, or the bundled public roots when `None`.
    pub fn with_root_cert_path(mut self, path: Option<PathBuf>) -> Self {
        self.options.root_cert_path = path;
        self
    }
}

/// The verbs `packs` serve from a Postgres project, or the refusal naming the first pack that
/// is not served there.
fn served_verbs(packs: &[&str]) -> RuntimeResult<Vec<&'static str>> {
    if packs.is_empty() {
        return Err(RuntimeError::InvalidInput(
            "a Postgres project binding names at least one pack".into(),
        ));
    }
    let mut verbs = Vec::new();
    for pack in packs {
        let Some((_, served)) = SERVED_VERBS.iter().find(|(name, _)| name == pack) else {
            return Err(RuntimeError::InvalidInput(format!(
                "pack `{pack}` is not served from a Postgres project"
            )));
        };
        verbs.extend_from_slice(served);
    }
    Ok(verbs)
}

/// The text a read-write binding's writer claim shows to people, `hostname:pid`. It only names
/// the holder in a refusal: the claim's identity is minted by the store, never taken from it.
fn writer_claim_label() -> String {
    format!("{}:{}", host_name(), std::process::id())
}

/// This machine's host name, or `unknown-host` when the system does not give one.
#[cfg(unix)]
fn host_name() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the pointer and length describe `buffer`, which outlives the call, and
    // gethostname writes at most `buffer.len()` bytes into it.
    let rc = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if rc != 0 {
        return "unknown-host".to_owned();
    }
    let end = buffer
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]);
    if name.is_empty() {
        "unknown-host".to_owned()
    } else {
        name.into_owned()
    }
}

/// This machine's host name, or `unknown-host` when the system does not give one.
#[cfg(not(unix))]
fn host_name() -> String {
    "unknown-host".to_owned()
}

impl KhiveRuntime {
    /// Open `project` and return a runtime whose core stores are that schema, serving the
    /// verbs of `packs` there. A read-write open applies the migrations the schema lacks and
    /// then takes the schema's writer claim, labelled `hostname:pid`. While another holder's
    /// claim on the schema is live it waits up to one lease plus a margin for it, and is refused
    /// naming that holder if the claim is still held. A read-only open runs no DDL and takes no
    /// claim. The returned runtime's binding
    /// ([`Self::core_store_binding`]) is the one a registry built over it gives each of
    /// `packs`. Register only `packs` on the returned runtime: every typed accessor of it
    /// reads the project.
    pub async fn bind_postgres_project(
        &self,
        packs: &[&str],
        project: PostgresProject,
    ) -> RuntimeResult<KhiveRuntime> {
        let verbs = served_verbs(packs)?;
        let store = PostgresStore::open_with_options(
            &project.url,
            &project.schema,
            project.access,
            &project.options,
        )
        .await?;
        let stores = PostgresStores::new(store);
        if matches!(project.access, OpenMode::ReadWrite) {
            // One writer per project schema: the read-write open takes the schema's writer claim
            // before it serves anything, and renews it every third of its lease for as long as
            // this binding is held. A claim another holder keeps live is waited on for at most
            // one lease plus a margin, so a restart inside the lease of the process it replaces
            // binds once that lease runs out; a claim still held then refuses the bind, naming
            // its holder. A read-only open takes no claim.
            let schema = project.schema.as_str();
            stores
                .take_writer_claim_waiting(
                    schema,
                    &writer_claim_label(),
                    WRITER_CLAIM_LEASE,
                    WRITER_CLAIM_LEASE + WRITER_CLAIM_WAIT_MARGIN,
                    |refusal| {
                        tracing::warn!(
                            schema,
                            "waiting up to one lease for the Postgres writer claim: {refusal}"
                        );
                    },
                )
                .await?;
            // The renewal task stops by itself once every clone of `stores` is dropped.
            drop(stores.spawn_writer_claim_renewal());
        }
        let stores = PostgresCoreStores { stores };
        let binding = CoreStoreBinding::new(BACKEND, Arc::new(stores), verbs);
        Ok(self.clone().with_core_stores(binding))
    }
}

/// The core stores of a Postgres project, each scoped to a namespace on request.
struct PostgresCoreStores {
    /// Unscoped: id-only reads answer for every namespace.
    stores: PostgresStores,
}

#[async_trait]
impl CoreStores for PostgresCoreStores {
    fn entities(&self, namespace: &str) -> StorageResult<Arc<dyn EntityStore>> {
        Ok(Arc::new(self.stores.scoped(namespace)))
    }

    fn graph(&self, namespace: &str) -> StorageResult<Arc<dyn GraphStore>> {
        Ok(Arc::new(self.stores.scoped(namespace)))
    }

    fn notes(&self, namespace: &str) -> StorageResult<Arc<dyn NoteStore>> {
        Ok(Arc::new(self.stores.scoped(namespace)))
    }

    fn events(&self, namespace: &str) -> StorageResult<Arc<dyn EventStore>> {
        Ok(Arc::new(self.stores.scoped(namespace)))
    }

    fn sql(&self) -> Arc<dyn SqlAccess> {
        Arc::new(NoSqlAccess)
    }

    fn read_only(&self) -> bool {
        self.stores.mode() == OpenMode::ReadOnly
    }

    async fn records_by_id(&self, ids: &[Uuid]) -> StorageResult<Vec<RecordRow>> {
        Ok(self
            .stores
            .records_by_id(ids)
            .await?
            .into_iter()
            .map(|record| RecordRow {
                id: record.id,
                entity_kind: record.entity_kind,
                namespace: record.namespace,
                deleted: record.deleted,
            })
            .collect())
    }

    async fn ids_in_range(
        &self,
        namespaces: Option<&[String]>,
        lower: &str,
        upper: &str,
        include_deleted: bool,
        _tables_required: bool,
    ) -> StorageResult<Vec<String>> {
        // Every table the read names is part of the migrated core schema, so none is missing.
        self.stores
            .ids_in_range(namespaces, lower, upper, include_deleted)
            .await
    }

    async fn annotating_edges(&self, target_id: Uuid) -> StorageResult<Vec<NeighborHit>> {
        GraphStore::neighbors(
            &self.stores,
            target_id,
            NeighborQuery {
                direction: Direction::In,
                relations: Some(vec![EdgeRelation::Annotates]),
                limit: None,
                min_weight: None,
            },
        )
        .await
    }
}

/// The SQL access of a Postgres project: none. A path that would run SQLite-dialect SQL against
/// it refuses by name instead.
struct NoSqlAccess;

fn no_sql(operation: &'static str) -> StorageError {
    StorageError::Unsupported {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: "a Postgres project serves no SQL access".into(),
    }
}

#[async_trait]
impl SqlAccess for NoSqlAccess {
    fn dialect(&self) -> SqlDialect {
        SqlDialect::Postgres
    }

    async fn reader(&self) -> StorageResult<Box<dyn SqlReader>> {
        Err(no_sql("reader"))
    }

    async fn writer(&self) -> StorageResult<Box<dyn SqlWriter>> {
        Err(no_sql("writer"))
    }

    async fn atomic_unit(&self, _op: AtomicUnitOp) -> StorageResult<Box<dyn std::any::Any + Send>> {
        Err(no_sql("atomic_unit"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kg_serves_its_three_reads() {
        assert_eq!(
            served_verbs(&["kg"]).expect("kg is served"),
            ["get", "neighbors", "context"]
        );
    }

    #[test]
    fn a_pack_not_served_on_postgres_is_refused_by_name() {
        let error = served_verbs(&["kg", "memory"]).expect_err("memory is not served");
        assert!(error.to_string().contains("`memory`"), "{error}");
    }

    #[test]
    fn a_binding_names_at_least_one_pack() {
        assert!(served_verbs(&[]).is_err());
    }

    #[test]
    fn the_writer_claim_label_is_host_then_pid() {
        let label = writer_claim_label();
        let (host, pid) = label.rsplit_once(':').expect("host:pid");
        assert!(!host.is_empty(), "{label}");
        assert_eq!(pid, std::process::id().to_string());
    }
}
