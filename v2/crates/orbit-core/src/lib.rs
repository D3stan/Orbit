use serde::{Deserialize, Serialize};

pub mod folder;
mod privilege;
#[cfg(windows)]
pub use privilege::elevated;
pub use privilege::require_unprivileged;

pub const ROOT: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: i64,
    pub parent_id: i64,
    pub name: String,
    pub is_directory: bool,
    pub size: i64,
    pub allocated: i64,
    pub modified_utc: i64,
    pub reparse: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    pub journal_id: u64,
    pub next_usn: i64,
    pub serial: u64,
}

// The public API uses decimal strings for record IDs: Windows file identifiers
// and synthetic IDs can be wider than JavaScript's safe integer range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    pub parent_id: String,
    pub name: String,
    pub path: String,
    pub is_directory: bool,
    pub bytes: i64,
    pub allocated: i64,
    pub modified_utc: i64,
    pub files: i64,
    pub reparse: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub volume: String,
    pub scanned: i64,
    pub skipped: i64,
    /// Non-null journal provenance denotes a Fast index, even without a USN.
    pub journal: bool,
    #[serde(default)]
    pub estimated: bool,
    pub bytes: i64,
    pub allocated: i64,
    pub files: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub path: String,
    pub previous: i64,
    pub current: i64,
    pub delta: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub baseline_day: i64,
    pub current_day: i64,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Search {
    pub query: String,
    pub parent: Option<String>,
    pub min_bytes: i64,
    pub before_utc: i64,
    pub folders_only: bool,
    pub files_only: bool,
    pub limit: usize,
    pub offset: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontend_contract_preserves_ids_and_omitted_filters() {
        let query: Search =
            serde_json::from_str(r#"{"parent":"4611686018427387905","filesOnly":true}"#).unwrap();
        assert_eq!(query.parent.as_deref(), Some("4611686018427387905"));
        assert!(query.files_only && !query.folders_only);
        assert_eq!(query.offset, 0);
        assert!(serde_json::from_str::<Search>(r#"{"parent":4611686018427387905}"#).is_err());
    }
}
