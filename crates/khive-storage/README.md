# khive-storage

Storage capability traits for khive's substrate: `SqlAccess`, `VectorStore`,
`TextSearch`, `GraphStore`, `NoteStore`, `EntityStore`, `EventStore`,
`SparseStore`, `BlobStore`, and `AttachmentStore`. Zero implementations — only contracts
([ADR-005](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-005-storage-capability-traits.md)).
A concrete backend (`khive-db`'s SQLite implementation, for example) implements
these traits; the runtime and every pack depend only on this crate, never on a
specific backend.

## Capability traits

| Trait                                      | Surface                                                                          |
| ------------------------------------------ | -------------------------------------------------------------------------------- |
| `SqlAccess` / `SqlReader` / `SqlWriter`    | pooled connections, atomic units, query planning                                 |
| `VectorStore`                              | dense embedding insert/search/rebuild, optional filter pushdown and batch search |
| `TextSearch`                               | FTS document upsert/search/stats, optional term-stats (IDF)                      |
| `GraphStore`                               | edge CRUD, neighbor queries, multi-hop traversal, batched neighbor/edge fetch    |
| `NoteStore` / `EntityStore` / `EventStore` | substrate-specific CRUD and filtered listing                                     |
| `AttachmentStore`                          | role-keyed blob references owned by entity or note records                       |
| `BlobStore`                                | content-addressed CRUD and bounded, digest-verified whole-object reads           |
| `SparseStore`                              | sparse (BM25-style) vector storage                                               |

Every method returns `StorageResult<T> = Result<T, StorageError>`.
`StorageError` variants (`NotFound`, `AlreadyExists`, `Conflict`,
`InvalidInput`, `Unsupported`, `Pool`, `Timeout`, `Transaction`, …) are tagged
with the offending `StorageCapability`
(`Sql | Notes | Entities | Graph | Events | Vectors | Sparse | Text | Blob | Attachments`).

## Usage

Implement the trait(s) your backend supports; callers depend only on the trait object.

```rust
use async_trait::async_trait;
use khive_storage::{GraphStore, StorageResult, TraversalRequest, GraphPath};
use uuid::Uuid;

struct MyBackend;

#[async_trait]
impl GraphStore for MyBackend {
    // ... upsert_edge, upsert_edges, get_edge, get_edge_including_deleted,
    //     delete_edge, query_edges, count_edges, neighbors, purge_incident_edges

    async fn traverse(&self, request: TraversalRequest) -> StorageResult<Vec<GraphPath>> {
        // Validate the request, then run bounded BFS while consuming its
        // shared execution budget (ADR-091 Amendment 4).
        Ok(Vec::new())
    }
}
```

## Capability negotiation

Optional-feature methods (`VectorStore::search_with_filter`,
`TextSearch::term_stats`, `GraphStore::get_edges` / `batch_neighbors`) ship as
default trait methods with a conservative fallback, so a minimal backend
compiles without overriding anything: `get_edges` loops `get_edge` per ID and
`batch_neighbors` loops `neighbors` per source. Backends that support batched
`IN (...)` queries or filter pushdown override the corresponding method and
the trait's `capabilities()` accessor to advertise it.

`VectorStore` distinguishes generic metadata filtering (`supports_filter`) from
authoritative live-entity filtering (`supports_entity_filter`). Both default to
false; neither implies the other. Entity filters carry exact canonical
`entity_kinds` and exact non-null `entity_types`, with no name normalization or
property fallback. The entity route additionally needs the backend's trusted
same-pool entity-source binding. These contracts do not advertise support for an
unimplemented backend.

The inherited `search_with_filter` refuses when either the request filter or the
explicit filter is nonempty. Its default batch calls that guard sequentially,
retaining input order and per-query failures; it does not promise a transaction.
An override must combine both sources conjunctively and validate their original
predicates. Required `search` implementations must honor supported request
predicates or return typed `Unsupported`, never silently ignore them.

The new fields have serde defaults for older valid JSON. Adding public fields
still requires exhaustive Rust literals to be updated. See
[ADR-044 Amendment 7](../../docs/adr/ADR-044-vector-store-extensions.md#amendment-7-entity-filter-pushdown-for-exact-vector-search-3687)
for backend, runtime and operator acceptance beyond these storage contracts.

`EntityStore::upsert_entity_with_attachments` also has a conservative
`Unsupported` default, so adding the atomic publication seam does not force an
immediate implementation in third-party entity stores. `AttachmentStore`
itself is a new required trait only for backends that advertise the
`Attachments` capability.

`SqlAccess::copy_database` is a separate optional capability for a file-backed
copy to an absolute destination under a caller-supplied deadline. Its default
returns `Unsupported` without acquiring a reader or writer. Supporting backends
must provide the named WAL-holder lifetime, destination ownership and cleanup
contract in ADR-100's accepted database-copy amendment; successful results carry
the completed destination and size. The parameter-free `TopLevelMaintenance`
variants are unchanged. Backup configuration still refuses governed code maps;
this primitive supplies no scheduler, registry or retention policy.

## Where this sits

Sits directly above `khive-types` and `khive-score` in the storage dependency
chain (`types -> score -> storage -> db -> query -> runtime -> pack-* -> mcp`).
`khive-db` is the sole first-party implementation (SQLite + FTS5 +
sqlite-vec); every pack and the runtime depend on the trait surface defined
here, never on `khive-db` directly.

## License

Apache-2.0.
