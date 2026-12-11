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
mod params;
#[cfg(feature = "postgres")]
mod schema;
#[cfg(feature = "postgres")]
mod sqlite_json;
#[cfg(feature = "postgres")]
mod store;
#[cfg(feature = "postgres")]
mod stores;

#[cfg(feature = "postgres")]
pub use identity::IdRecord;
#[cfg(feature = "postgres")]
pub use schema::{Migration, LEDGER_TABLE, MIGRATIONS, SCHEMA_VERSION};
#[cfg(feature = "postgres")]
pub use store::{Maintenance, OpenMode, PostgresStore};
#[cfg(feature = "postgres")]
pub use stores::PostgresStores;
