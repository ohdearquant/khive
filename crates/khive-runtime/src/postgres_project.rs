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
use khive_db_postgres::{OpenMode, OpenOptions, PostgresPools, PostgresStores};
use khive_storage::types::{
    BatchWriteSummary, IndexRebuildScope, TextDocument, TextFilter, TextIndexStats, TextSearchHit,
    TextSearchOptions, TextSearchReport, TextSearchRequest, TextTermStats, TextTermStatsRequest,
};
use khive_storage::{
    Direction, EdgeRelation, EdgeUpsertRequest, EdgeUpsertResult, EntityStore, Event, EventStore,
    GraphStore, GuardedEdgeUpsertOutcome, NeighborHit, NeighborQuery, NoteStore, PostgresUrl,
    SqlAccess, StorageResult, SubstrateKind, TextSearch, VectorStore,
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
const SERVED_VERBS: &[(&str, &[&str])] =
    &[("kg", &["get", "neighbors", "context", "search", "link"])];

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
    /// Take `main`'s Postgres pool registry, so this runtime's project bindings share the pools
    /// of the whole process rather than a registry of their own.
    pub fn with_postgres_pools_from(mut self, main: &KhiveRuntime) -> Self {
        self.postgres_pools = main.postgres_pools.clone();
        self
    }

    /// The Postgres pool registry this runtime's project bindings open through.
    pub fn postgres_pools(&self) -> &PostgresPools {
        &self.postgres_pools
    }

    /// Open `project` and return a runtime whose core stores are that schema, serving the
    /// verbs of `packs` there. A read-write open applies the migrations the schema lacks and
    /// then takes the schema's writer claim, labelled `hostname:pid`. While another holder's
    /// claim on the schema is live it waits up to one lease plus a margin for it, and is refused
    /// naming that holder if the claim is still held. A read-only open runs no DDL and takes no
    /// claim. The open goes through this runtime's [`PostgresPools`], so bindings with the same
    /// connection settings share one pool of [`PostgresPools::DEFAULT_CAP`] connections, and a
    /// binding opened while that pool holds an idle connection connects nothing new. The
    /// returned runtime's binding ([`Self::core_store_binding`]) is the one a registry built
    /// over it gives each of `packs`. Register only `packs` on the returned runtime: every typed
    /// accessor of it reads the project.
    pub async fn bind_postgres_project(
        &self,
        packs: &[&str],
        project: PostgresProject,
    ) -> RuntimeResult<KhiveRuntime> {
        let verbs = served_verbs(packs)?;
        let stores: PostgresStores = self
            .postgres_pools
            .open(
                &project.url,
                &project.schema,
                project.access,
                &project.options,
                PostgresPools::DEFAULT_CAP,
            )
            .await?;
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
        self.stores.sql_access()
    }

    fn read_only(&self) -> bool {
        self.stores.mode() == OpenMode::ReadOnly
    }

    fn text(&self, corpus: &str) -> StorageResult<Option<Arc<dyn TextSearch>>> {
        let kind = match corpus {
            "entities" => SubstrateKind::Entity,
            "notes" => SubstrateKind::Note,
            _ => return Ok(None),
        };
        Ok(Some(Arc::new(CorpusText {
            stores: self.stores.clone(),
            kind,
        })))
    }

    fn vectors(
        &self,
        model_key: &str,
        model_name: &str,
        dimensions: usize,
        namespace: &str,
    ) -> StorageResult<Option<Arc<dyn VectorStore>>> {
        Ok(Some(Arc::new(self.stores.vector_store(
            model_key, model_name, dimensions, namespace,
        )?)))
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

    /// The edge and its event share one write unit: both commit or neither does. A refusal ends
    /// the unit without committing, which rolls back the locks its checks took.
    async fn upsert_edge_with_event(
        &self,
        namespace: &str,
        request: &EdgeUpsertRequest,
        event_for: &(dyn for<'r> Fn(&'r EdgeUpsertResult) -> Event + Send + Sync),
    ) -> StorageResult<Option<GuardedEdgeUpsertOutcome>> {
        let stores = self.stores.scoped(namespace);
        let unit = stores.write_unit().await?;
        let outcome = GraphStore::upsert_edge_guarded_observed(&unit, request.clone()).await?;
        if let GuardedEdgeUpsertOutcome::Written(result) = &outcome {
            EventStore::append_event(&unit, event_for(result)).await?;
            unit.commit().await?;
        }
        Ok(Some(outcome))
    }
}

/// One corpus of a Postgres project's text index: the documents of one substrate. The project
/// keeps every corpus in one table, so each read here is narrowed to the corpus's substrate, as
/// the local store's separate table per corpus is. An upsert passes through, since the document
/// names its own substrate; a delete removes a document only when it is of this corpus's substrate.
struct CorpusText {
    stores: PostgresStores,
    kind: SubstrateKind,
}

impl CorpusText {
    fn scope(&self, filter: Option<TextFilter>) -> Option<TextFilter> {
        corpus_filter(self.kind, filter)
    }
}

/// `filter` narrowed to the corpus of substrate `kind`, or `None` when it names only other
/// substrates, so nothing in that corpus can match it.
fn corpus_filter(kind: SubstrateKind, filter: Option<TextFilter>) -> Option<TextFilter> {
    let mut filter = filter.unwrap_or_default();
    if !filter.kinds.is_empty() && !filter.kinds.contains(&kind) {
        return None;
    }
    filter.kinds = vec![kind];
    Some(filter)
}

#[async_trait]
impl TextSearch for CorpusText {
    async fn upsert_document(&self, document: TextDocument) -> StorageResult<()> {
        self.stores.upsert_document(document).await
    }

    async fn upsert_documents(
        &self,
        documents: Vec<TextDocument>,
    ) -> StorageResult<BatchWriteSummary> {
        self.stores.upsert_documents(documents).await
    }

    async fn delete_document(&self, namespace: &str, subject_id: Uuid) -> StorageResult<bool> {
        // The table holds one document per (namespace, subject_id), so the document read here is
        // the one the delete would remove; a document of another substrate is left in place.
        if self.get_document(namespace, subject_id).await?.is_none() {
            return Ok(false);
        }
        self.stores.delete_document(namespace, subject_id).await
    }

    async fn get_document(
        &self,
        namespace: &str,
        subject_id: Uuid,
    ) -> StorageResult<Option<TextDocument>> {
        Ok(self
            .stores
            .get_document(namespace, subject_id)
            .await?
            .filter(|document| document.kind == self.kind))
    }

    async fn search(&self, mut request: TextSearchRequest) -> StorageResult<Vec<TextSearchHit>> {
        let Some(filter) = self.scope(request.filter.take()) else {
            return Ok(Vec::new());
        };
        request.filter = Some(filter);
        self.stores.search(request).await
    }

    async fn count(&self, filter: TextFilter) -> StorageResult<u64> {
        match self.scope(Some(filter)) {
            Some(filter) => self.stores.count(filter).await,
            None => Ok(0),
        }
    }

    async fn stats(&self) -> StorageResult<TextIndexStats> {
        Ok(TextIndexStats {
            document_count: self.count(TextFilter::default()).await?,
            needs_rebuild: false,
            last_rebuild_at: None,
        })
    }

    async fn rebuild(&self, scope: IndexRebuildScope) -> StorageResult<TextIndexStats> {
        let rebuilt = self.stores.rebuild(scope).await?;
        Ok(TextIndexStats {
            document_count: self.count(TextFilter::default()).await?,
            ..rebuilt
        })
    }

    async fn search_with_options(
        &self,
        mut request: TextSearchRequest,
        options: TextSearchOptions,
    ) -> StorageResult<Vec<TextSearchHit>> {
        let Some(filter) = self.scope(request.filter.take()) else {
            return Ok(Vec::new());
        };
        request.filter = Some(filter);
        self.stores.search_with_options(request, options).await
    }

    async fn search_report(
        &self,
        mut request: TextSearchRequest,
        options: TextSearchOptions,
        short_term_scan_rows: u32,
    ) -> StorageResult<TextSearchReport> {
        let Some(filter) = self.scope(request.filter.take()) else {
            return Ok(TextSearchReport {
                hits: Vec::new(),
                short_term_scan: None,
            });
        };
        request.filter = Some(filter);
        self.stores
            .search_report(request, options, short_term_scan_rows)
            .await
    }

    async fn term_stats(
        &self,
        mut request: TextTermStatsRequest,
    ) -> StorageResult<Vec<TextTermStats>> {
        let excluded = self.scope(request.filter.clone()).is_none();
        request.filter = Some(TextFilter {
            kinds: vec![self.kind],
            ..request.filter.unwrap_or_default()
        });
        let mut stats = self.stores.term_stats(request).await?;
        if excluded {
            // A filter naming only other substrates matches no document of this corpus: every
            // term has no document and the corpus counts none, so each idf is the BM25 idf of
            // (0, 0), ln 2, and 0 for a term that sanitizes to nothing.
            for term in &mut stats {
                term.document_frequency = 0;
                term.document_count = 0;
                term.inverse_document_frequency = if term.sanitized_term.is_empty() {
                    0.0
                } else {
                    std::f64::consts::LN_2
                };
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kg_serves_its_reads_search_and_link() {
        assert_eq!(
            served_verbs(&["kg"]).expect("kg is served"),
            ["get", "neighbors", "context", "search", "link"]
        );
    }

    #[test]
    fn a_corpus_reads_only_its_own_substrate() {
        let unfiltered = corpus_filter(SubstrateKind::Entity, None).expect("unfiltered");
        assert_eq!(unfiltered.kinds, [SubstrateKind::Entity]);

        let both = TextFilter {
            kinds: vec![SubstrateKind::Note, SubstrateKind::Entity],
            namespaces: vec!["team".into()],
            ..TextFilter::default()
        };
        let narrowed = corpus_filter(SubstrateKind::Note, Some(both)).expect("names notes");
        assert_eq!(narrowed.kinds, [SubstrateKind::Note]);
        assert_eq!(narrowed.namespaces, ["team"]);

        let notes_only = TextFilter {
            kinds: vec![SubstrateKind::Note],
            ..TextFilter::default()
        };
        assert!(corpus_filter(SubstrateKind::Entity, Some(notes_only)).is_none());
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
