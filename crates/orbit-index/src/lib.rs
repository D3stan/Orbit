//! Unprivileged, version-isolated local SQLite indexes.
pub mod catalog;
pub mod storage;
pub mod writer;

fn history_has_sequence(db: &rusqlite::Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('history') WHERE name='sequence')",
        [],
        |r| r.get(0),
    )
}
