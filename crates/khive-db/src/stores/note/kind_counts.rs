//! Grouped note counts by note kind (`NoteStore::count_notes_by_kind`).

pub(super) const NOTES_COUNT_BY_KIND_SQL: &str =
    include_str!("../../../sql/notes-count-by-kind.sql");
pub(super) const NOTES_COUNT_BY_KIND_ANNOTATING_SQL: &str =
    include_str!("../../../sql/notes-count-by-kind-annotating.sql");

/// Read live, non-message notes in `namespaces` (a JSON array) grouped by
/// kind, optionally only those with a live `annotates` edge to `anchor`.
/// `Ok(None)` means the report is unavailable on this connection.
pub(super) fn grouped_note_kind_counts(
    conn: &rusqlite::Connection,
    namespaces: &str,
    anchor: Option<&str>,
) -> Result<Option<Vec<(String, u64)>>, rusqlite::Error> {
    // The anchor filter reads graph_edges in this database. Without that
    // table the filter cannot be applied in the same snapshot, so the report
    // is unavailable rather than empty.
    if anchor.is_some() {
        let has_edges: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'graph_edges')",
            [],
            |row| row.get(0),
        )?;
        if !has_edges {
            return Ok(None);
        }
    }
    let sql = if anchor.is_some() {
        NOTES_COUNT_BY_KIND_ANNOTATING_SQL
    } else {
        NOTES_COUNT_BY_KIND_SQL
    };
    let mut statement = conn.prepare(sql)?;
    let read_row = |row: &rusqlite::Row<'_>| {
        let count: i64 = row.get(1)?;
        let count = u64::try_from(count).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                1,
                rusqlite::types::Type::Integer,
                Box::new(error),
            )
        })?;
        Ok((row.get::<_, String>(0)?, count))
    };
    let rows = match anchor {
        Some(anchor) => statement
            .query_map(rusqlite::params![namespaces, anchor], read_row)?
            .collect::<Result<Vec<_>, _>>(),
        None => statement
            .query_map(rusqlite::params![namespaces], read_row)?
            .collect::<Result<Vec<_>, _>>(),
    };
    rows.map(Some)
}
