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

/// Private Fast scan data. Sequences distinguish occupants of the same MFT
/// slot; they are never part of the public ID. Zero means unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtfsEntry {
    pub entry: Entry,
    pub sequence: u16,
    pub parent_sequence: u16,
}

/// Evidence for one subject in a complete, half-open USN interval. Neither
/// endpoint is necessarily the incarnation seen by a concurrent MFT read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JournalSlot {
    pub id: i64,
    pub first: u16,
    pub last: u16,
    /// At least one named record was a directory.
    pub directory: bool,
    /// Type from the final generation's last named record, if any.
    pub last_directory: Option<bool>,
    /// At least one change of sequence, including a later return to `first`.
    pub reused: bool,
    /// FILE_DELETE was seen for the final generation.
    pub deleted: bool,
    /// Zero, regressing/wrapped, or contradictory identity evidence.
    pub ambiguous: bool,
    /// At least one create, delete, rename or hard-link change.
    pub structural: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    pub journal_id: u64,
    pub next_usn: i64,
    pub serial: u64,
}

/// Fixed diagnostics for an unusable journal response. No record data, names
/// or arbitrary messages cross the reader pipe. None of these permits replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InvalidJournal {
    Stalled = 1,
    Gap = 2,
    Version = 3,
    Length = 4,
    Order = 5,
    FileId = 6,
    Extents = 7,
    Name = 8,
    Regressed = 9,
    Replaced = 10,
}

impl std::fmt::Display for InvalidJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let issue = match self {
            Self::Stalled => "the read did not advance",
            Self::Gap => "a page skipped an unexplained range",
            Self::Version => "unsupported record version",
            Self::Length => "invalid record length or truncated page",
            Self::Order => "a record was out of order or outside its page",
            Self::FileId => "a file identifier cannot be mapped to an NTFS record",
            Self::Extents => "invalid extent array",
            Self::Name => "invalid file name bounds",
            Self::Regressed => "the journal moved backwards",
            Self::Replaced => "the volume or journal was replaced",
        };
        write!(f, "Cannot replay the NTFS USN journal: {issue}.")
    }
}

impl std::error::Error for InvalidJournal {}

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
