use std::collections::BTreeMap;

use khive_runtime::RuntimeError;
use rusqlite::Connection;
use serde::Serialize;

use super::Analysis;
use crate::read_common::db_error;

#[derive(Clone, Serialize)]
pub(super) struct Node {
    pub entity_id: String,
    pub name: String,
}

#[derive(Default)]
pub(super) struct Snapshot {
    pub modules: Vec<Node>,
    pub dependencies: Vec<(String, String)>,
    pub projects: Vec<Node>,
    pub membership: Vec<(String, String)>,
    pub project_dependencies: Vec<(String, String)>,
    pub entities_by_kind: BTreeMap<String, u64>,
    pub edges_by_relation: BTreeMap<String, u64>,
}

fn nodes(connection: &Connection, sql: &str) -> Result<Vec<Node>, RuntimeError> {
    connection
        .prepare(sql)
        .map_err(db_error)?
        .query_map([], |row| {
            Ok(Node {
                entity_id: row.get(0)?,
                name: row.get(1)?,
            })
        })
        .map_err(db_error)?
        .collect::<Result<_, _>>()
        .map_err(db_error)
}

fn pairs(connection: &Connection, sql: &str) -> Result<Vec<(String, String)>, RuntimeError> {
    connection
        .prepare(sql)
        .map_err(db_error)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(db_error)?
        .collect::<Result<_, _>>()
        .map_err(db_error)
}

fn counts(connection: &Connection, sql: &str) -> Result<BTreeMap<String, u64>, RuntimeError> {
    connection
        .prepare(sql)
        .map_err(db_error)?
        .query_map([], |row| {
            let count: i64 = row.get(1)?;
            let count = u64::try_from(count)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(1, count))?;
            Ok((row.get(0)?, count))
        })
        .map_err(db_error)?
        .collect::<Result<_, _>>()
        .map_err(db_error)
}

pub(super) fn read(
    connection: &mut Connection,
    analysis: Analysis,
) -> Result<Snapshot, RuntimeError> {
    let transaction = connection.transaction().map_err(db_error)?;
    let snapshot = load(&transaction, analysis)?;
    transaction.commit().map_err(db_error)?;
    Ok(snapshot)
}

fn load(connection: &Connection, analysis: Analysis) -> Result<Snapshot, RuntimeError> {
    let mut snapshot = Snapshot::default();
    if matches!(analysis, Analysis::Health { .. }) {
        snapshot.entities_by_kind = counts(
            connection,
            include_str!("../sql/analysis-entity-counts.sql"),
        )?;
        snapshot.edges_by_relation =
            counts(connection, include_str!("../sql/analysis-edge-counts.sql"))?;
    }
    snapshot.modules = nodes(connection, include_str!("../sql/analysis-modules.sql"))?;
    snapshot.dependencies = pairs(connection, include_str!("../sql/analysis-dependencies.sql"))?;
    if matches!(analysis, Analysis::Projects { .. }) {
        snapshot.projects = nodes(connection, include_str!("../sql/analysis-projects.sql"))?;
        snapshot.membership = pairs(connection, include_str!("../sql/analysis-membership.sql"))?;
        snapshot.project_dependencies = pairs(
            connection,
            include_str!("../sql/analysis-project-dependencies.sql"),
        )?;
    }
    Ok(snapshot)
}
