//! Postgres storage backend for khive (ADR-228). The backend is compiled only with the
//! `postgres` feature, which is off by default, so a default build carries no Postgres crate.
//!
//! This crate holds the client, the migrations of the core and knowledge graph schema, and the
//! read-only open. A store is one schema of one database: every table is qualified with the
//! schema and the search path is never changed. Each statement is prepared unnamed inside the
//! transaction that runs it and no session state is kept, so a store works through a
//! transaction-mode pooler. `PostgresStores` serves the storage traits over one store; an
//! operation it does not serve yet refuses by name. `PostgresPools` keeps one connection pool per
//! set of connection settings, shared by every binding opened through it.

#[cfg(feature = "postgres")]
mod attachment;
#[cfg(all(test, feature = "postgres"))]
mod cancel_tests;
#[cfg(feature = "postgres")]
mod connect;
#[cfg(feature = "postgres")]
mod entity;
#[cfg(feature = "postgres")]
mod entity_query;
#[cfg(feature = "postgres")]
mod event;
#[cfg(feature = "postgres")]
mod graph;
#[cfg(feature = "postgres")]
mod identity;
#[cfg(feature = "postgres")]
mod note;
#[cfg(feature = "postgres")]
mod note_query;
#[cfg(feature = "postgres")]
mod owner_statements;
#[cfg(feature = "postgres")]
mod pack_schema;
#[cfg(feature = "postgres")]
mod params;
#[cfg(feature = "postgres")]
mod pg_error;
#[cfg(feature = "postgres")]
mod pool;
#[cfg(feature = "postgres")]
mod pools;
#[cfg(feature = "postgres")]
mod roles;
#[cfg(feature = "postgres")]
mod schema;
#[cfg(feature = "postgres")]
mod sql_access;
#[cfg(feature = "postgres")]
mod sqlite_json;
#[cfg(feature = "postgres")]
mod store;
#[cfg(feature = "postgres")]
mod stores;
#[cfg(feature = "postgres")]
mod text;
#[cfg(feature = "postgres")]
mod transfer;
#[cfg(feature = "postgres")]
mod vector;
#[cfg(feature = "postgres")]
mod write_unit;
#[cfg(feature = "postgres")]
mod writer_claim;

#[cfg(feature = "postgres")]
pub use connect::OpenOptions;
#[cfg(feature = "postgres")]
pub use identity::IdRecord;
#[cfg(feature = "postgres")]
pub use owner_statements::{OwnerStatement, OwnerStatements};
#[cfg(feature = "postgres")]
pub use pack_schema::{
    AppliedPackMigration, PACK_LEDGER_TABLE, PACK_MIGRATE, PACK_SCHEMA_VERSION_CHECK,
};
#[cfg(feature = "postgres")]
pub use pool::PoolStatus;
#[cfg(feature = "postgres")]
pub use pools::PostgresPools;
#[cfg(feature = "postgres")]
pub use roles::RoleWritePrivileges;
#[cfg(feature = "postgres")]
pub use roles::{
    grant_schema_roles, report_role_grants, report_schema_role_grants, RoleGrantReport,
    SchemaRolesReport,
};
#[cfg(feature = "postgres")]
pub use schema::WRITER_CLAIM_TABLE;
#[cfg(feature = "postgres")]
pub use schema::{Migration, LEDGER_TABLE, MIGRATIONS, NOTE_EXTERNAL_ID_INDEX, SCHEMA_VERSION};
#[cfg(feature = "postgres")]
pub use store::{Maintenance, OpenMode, PostgresStore};
#[cfg(feature = "postgres")]
pub use stores::PostgresStores;
#[cfg(feature = "postgres")]
pub use transfer::parity_report;
#[cfg(feature = "postgres")]
pub use transfer::{export_ndjson, import_ndjson, TransferSummary};
#[cfg(feature = "postgres")]
pub use vector::PostgresVectorStore;
#[cfg(feature = "postgres")]
pub use write_unit::PgWriteUnit;
#[cfg(feature = "postgres")]
pub use writer_claim::WriterClaimStatus;
