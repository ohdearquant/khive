//! Postgres storage backend for khive (ADR-228). The backend is compiled only with the
//! `postgres` feature, which is off by default, so a default build carries no Postgres crate.
//!
//! This crate holds the client, the migrations of the core and knowledge graph schema, and the
//! read-only open. A store is one schema of one database: every table is qualified with the
//! schema and the search path is never changed. Each statement is prepared unnamed inside the
//! transaction that runs it and no session state is kept, so a store works through a
//! transaction-mode pooler. [`PostgresStores`] serves the storage traits over one store; an
//! operation it does not serve yet refuses by name.

#[cfg(feature = "postgres")]
mod connect;
#[cfg(feature = "postgres")]
mod entity;
#[cfg(feature = "postgres")]
mod event;
#[cfg(feature = "postgres")]
mod graph;
#[cfg(feature = "postgres")]
mod note;
#[cfg(feature = "postgres")]
mod pg_error;
#[cfg(feature = "postgres")]
mod roles;
#[cfg(feature = "postgres")]
mod schema;
#[cfg(feature = "postgres")]
mod store;
#[cfg(feature = "postgres")]
mod stores;
#[cfg(feature = "postgres")]
mod transfer;

#[cfg(feature = "postgres")]
pub use connect::OpenOptions;
#[cfg(feature = "postgres")]
pub use roles::RoleWritePrivileges;
#[cfg(feature = "postgres")]
pub use roles::{
    grant_schema_roles, report_role_grants, report_schema_role_grants, RoleGrantReport,
    SchemaRolesReport,
};
#[cfg(feature = "postgres")]
pub use schema::{Migration, LEDGER_TABLE, MIGRATIONS, NOTE_EXTERNAL_ID_INDEX, SCHEMA_VERSION};
#[cfg(feature = "postgres")]
pub use store::{Maintenance, OpenMode, PostgresStore};
#[cfg(feature = "postgres")]
pub use stores::PostgresStores;
#[cfg(feature = "postgres")]
pub use transfer::{export_ndjson, import_ndjson, TransferSummary};
