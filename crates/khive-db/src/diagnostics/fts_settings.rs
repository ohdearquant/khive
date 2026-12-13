//! Persisted settings only. The effective values of absent keys depend on SQLite.
use rusqlite::{Connection, Error};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FtsSetting {
    Present { value: i64 },
    KeyAbsent,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FtsTableSettings {
    TableAbsent,
    #[default]
    Unavailable,
    Present {
        automerge: FtsSetting,
        crisismerge: FtsSetting,
        usermerge: FtsSetting,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct FtsSettings {
    pub fts_entities: FtsTableSettings,
    pub fts_notes: FtsTableSettings,
    pub fts_knowledge: FtsTableSettings,
    pub fts_sections: FtsTableSettings,
}

pub(super) fn inspect(conn: &Connection) -> FtsSettings {
    FtsSettings {
        fts_entities: table(conn, "fts_entities"),
        fts_notes: table(conn, "fts_notes"),
        fts_knowledge: table(conn, "fts_knowledge"),
        fts_sections: table(conn, "fts_sections"),
    }
}

// Avoid connecting to the virtual table. Even pragma_table_list can make FTS5
// read its entire config on first use. Require the single-column key index
// before looking up any setting. Only the fixed identifiers above reach SQL.
fn table(conn: &Connection, name: &str) -> FtsTableSettings {
    let index = format!("sqlite_autoindex_{name}_config_1");
    let ready = conn.query_row(
        "SELECT type = 'table' AND lower(substr(sql, 1, 128)) GLOB 'create virtual table * using fts5(*' \
         AND (SELECT count(*) = 1 AND min(name) = 'k' FROM pragma_index_info(?2, 'main')) \
         FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE",
        [name, index.as_str()],
        |row| row.get::<_, bool>(0),
    );
    match ready {
        Err(Error::QueryReturnedNoRows) => return FtsTableSettings::TableAbsent,
        Ok(true) => {}
        _ => return FtsTableSettings::Unavailable,
    }
    let Ok(mut statement) = conn.prepare(&format!(
        "SELECT v FROM main.{name}_config INDEXED BY {index} WHERE k = ?1"
    )) else {
        return FtsTableSettings::Unavailable;
    };
    let mut read = |key: &str| match statement.query_row([key], |row| row.get::<_, i64>(0)) {
        Ok(value) => FtsSetting::Present { value },
        Err(Error::QueryReturnedNoRows) => FtsSetting::KeyAbsent,
        Err(_) => FtsSetting::Unavailable,
    };
    FtsTableSettings::Present {
        automerge: read("automerge"),
        crisismerge: read("crisismerge"),
        usermerge: read("usermerge"),
    }
}
