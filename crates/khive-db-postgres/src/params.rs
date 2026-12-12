//! Statement parameters with their Postgres types, for `query_typed`, and the read that runs
//! statements with them.
//!
//! A statement here is prepared unnamed with every parameter's type stated, so the server
//! never infers one and a transaction-mode pooler sees no prepared statement outlive its
//! transaction.

use khive_storage::{StorageCapability, StorageError, StorageResult};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::Row;

use crate::stores::PostgresStores;

/// One parameter value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Param {
    Text(String),
    TextArray(Vec<String>),
    Int(i64),
    Float(f64),
}

/// The parameters of one statement, numbered in the order they are pushed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Params(Vec<Param>);

impl Params {
    /// Add `value` and return its placeholder, `$n`.
    pub(crate) fn push(&mut self, value: Param) -> String {
        self.0.push(value);
        format!("${}", self.0.len())
    }

    pub(crate) fn text(&mut self, value: impl Into<String>) -> String {
        self.push(Param::Text(value.into()))
    }

    pub(crate) fn texts(&mut self, values: Vec<String>) -> String {
        self.push(Param::TextArray(values))
    }

    pub(crate) fn int(&mut self, value: i64) -> String {
        self.push(Param::Int(value))
    }

    pub(crate) fn float(&mut self, value: f64) -> String {
        self.push(Param::Float(value))
    }

    /// The values in placeholder order.
    #[cfg(test)]
    pub(crate) fn values(&self) -> &[Param] {
        &self.0
    }

    /// The values with their types, as `query_typed` takes them.
    pub(crate) fn typed(&self) -> Vec<(&(dyn ToSql + Sync), Type)> {
        self.0
            .iter()
            .map(|value| -> (&(dyn ToSql + Sync), Type) {
                match value {
                    Param::Text(text) => (text, Type::TEXT),
                    Param::TextArray(texts) => (texts, Type::TEXT_ARRAY),
                    Param::Int(number) => (number, Type::INT8),
                    Param::Float(number) => (number, Type::FLOAT8),
                }
            })
            .collect()
    }
}

impl PostgresStores {
    /// The rows of each statement, run in order in one read transaction, so a page and its
    /// total come from the same snapshot.
    pub(crate) async fn read_statements(
        &self,
        capability: StorageCapability,
        operation: &'static str,
        statements: &[(&str, &Params)],
    ) -> StorageResult<Vec<Vec<Row>>> {
        let failed = |error| StorageError::driver(capability, operation, error);
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let mut results = Vec::with_capacity(statements.len());
        for (sql, params) in statements {
            results.push(
                transaction
                    .query_typed(sql, &params.typed())
                    .await
                    .map_err(failed)?,
            );
        }
        transaction.commit().await.map_err(failed)?;
        Ok(results)
    }
}
