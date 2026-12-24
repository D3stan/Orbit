use crate::{
    access::{self, Shares},
    analysis,
    protocol::encode,
};
use orbit_core::{ROOT, Search, Summary};
use orbit_index::catalog;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Debug)]
pub enum Failure {
    Invalid(String),
    Unavailable,
    TooLarge,
}

use Failure::{Invalid, Unavailable};
type Args = Map<String, Value>;
const SAFE_MAX: i64 = (1 << 53) - 1;

#[derive(Clone, Copy)]
enum Kind {
    Text(usize, usize),
    Path,
    Sort,
    Integer(i64, i64, i64), // minimum, maximum, default
    Flag,
    Parent,
}

use Kind::*;

struct Param(&'static str, &'static str, Kind);

impl Param {
    fn schema(&self) -> Value {
        let mut schema = match self.2 {
            Text(min, max) => json!({"type":"string", "minLength":min, "maxLength":max}),
            Path => json!({"type":"string", "minLength":1, "maxLength":32767}),
            Sort => json!({"type":"string", "enum":["allocated","logical"],"default":"allocated"}),
            Integer(min, max, default) => {
                json!({"type":"integer", "minimum":min, "maximum":max, "default":default})
            }
            Flag => json!({"type":"boolean", "default":false}),
            Parent => {
                json!({"type":"string", "pattern":"^(0|[1-9][0-9]{0,18})$", "default":orbit_core::ROOT.to_string()})
            }
        };
        schema["description"] = self.1.into();
        schema
    }

    fn read(&self, args: &mut Args) -> Result<(), Failure> {
        let Self(name, _, kind) = *self;
        let v = args.entry(name).or_insert_with(|| match kind {
            Text(_, _) | Path => Value::Null,
            Sort => "allocated".into(),
            Integer(_, _, default) => default.into(),
            Flag => false.into(),
            Parent => orbit_core::ROOT.to_string().into(),
        });
        match kind {
            Path if !v.is_null()
                && !v.as_str().is_some_and(|s| {
                    !s.trim().is_empty()
                        && s.encode_utf16().count() <= 32767
                        && !s.chars().any(char::is_control)
                }) =>
            {
                return Err(Invalid(
                    "path must be a folder inside the selected scan.".into(),
                ));
            }
            Sort if !matches!(v.as_str(), Some("allocated" | "logical")) => {
                return Err(Invalid("sortBy must be allocated or logical.".into()));
            }
            Text(min, max) => {
                if !v.as_str().is_some_and(|s| {
                    (min..=max).contains(&s.encode_utf16().count())
                        && !s.trim().is_empty()
                        && !s.chars().any(char::is_control)
                }) {
                    return Err(Invalid(format!(
                        "{name} must be nonblank text of {min} to {max} characters without control characters."
                    )));
                }
            }
            Integer(min, max, _) if !v.as_i64().is_some_and(|n| (min..=max).contains(&n)) => {
                return Err(Invalid(format!(
                    "{name} must be an integer from {min} through {max}."
                )));
            }
            Flag if !v.is_boolean() => return Err(Invalid(format!("{name} must be a boolean."))),
            Parent => {
                let id = match v {
                    Value::String(s) => s
                        .parse::<i64>()
                        .ok()
                        .filter(|n| *n >= 0 && n.to_string() == *s),
                    _ => v.as_i64().filter(|n| (0..=SAFE_MAX).contains(n)),
                };
                let id = id.ok_or_else(|| Invalid("parent must be a canonical decimal folder ID (0 through 9223372036854775807).".into()))?;
                *v = Value::String(id.to_string());
            }
            _ => (),
        }
        Ok(())
    }
}

const VOLUME: Param = Param(
    "volume",
    "Exact shared drive (C:) or absolute local folder from orbit_volumes.",
    Text(2, 32767),
);
const LIMIT: Param = Param("limit", "Maximum entries to return.", Integer(1, 500, 100));
const OFFSET: Param = Param(
    "offset",
    "Number of results to skip.",
    Integer(0, i32::MAX as i64, 0),
);
const PATH: Param = Param(
    "path",
    "Optional indexed folder, absolute or relative to volume. Searches include descendants. No dot segments or network paths.",
    Path,
);
const SORT: Param = Param(
    "sortBy",
    "Rank by allocated bytes on disk (default) or logical file length. Largest first.",
    Sort,
);
const MIN_BYTES: Param = Param(
    "minBytes",
    "Minimum bytes using the selected sortBy metric.",
    Integer(0, i64::MAX, 0),
);
const FOLDERS: Param = Param("foldersOnly", "Exclude individual files.", Flag);
const FILES: Param = Param(
    "filesOnly",
    "Exclude folders. Cannot be combined with foldersOnly.",
    Flag,
);

pub struct Tool {
    name: &'static str,
    description: &'static str,
    params: &'static [Param],
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "orbit_volumes",
        description: "List shared drives and folder scans with scan age, status and visible totals. Use these exact volume identifiers in other tools.",
        params: &[LIMIT, OFFSET],
    },
    Tool {
        name: "orbit_browse",
        description: "List direct children by folder path OR parent ID. Omit both for the root. Check total and hasMore; increase offset by limit for the next page.",
        params: &[
            VOLUME,
            Param(
                "parent",
                "Use a returned folder ID as a decimal string. The root ID is 5.",
                Parent,
            ),
            PATH,
            SORT,
            LIMIT,
            OFFSET,
        ],
    },
    Tool {
        name: "orbit_find",
        description: "Find a literal name fragment recursively in a scan or folder. Filter by size, modification time and entry type.",
        params: &[
            VOLUME,
            Param("query", "Text to find in indexed names.", Text(1, 512)),
            PATH,
            SORT,
            LIMIT,
            OFFSET,
            MIN_BYTES,
            Param(
                "beforeUtc",
                "Modified before this UTC Unix timestamp in seconds. Zero disables the cutoff.",
                Integer(0, 253402300799, 0),
            ),
            FOLDERS,
            FILES,
        ],
    },
    Tool {
        name: "orbit_largest",
        description: "Rank indexed entries by space on disk or logical size, optionally within a folder. Use nonOverlapping for disjoint folder totals. Otherwise parents include descendants.",
        params: &[
            VOLUME,
            PATH,
            SORT,
            LIMIT,
            OFFSET,
            MIN_BYTES,
            FOLDERS,
            FILES,
            Param(
                "nonOverlapping",
                "Only rank immediate folders below path or the scan root, counting each subtree once. Implies foldersOnly.",
                Flag,
            ),
        ],
    },
    Tool {
        name: "orbit_stale_folders",
        description: "List large folders whose indexed modification time predates the cutoff. Age alone does not establish that a folder is unused.",
        params: &[
            VOLUME,
            Param(
                "days",
                "Minimum age in 24-hour days relative to now (UTC).",
                Integer(1, 18250, 180),
            ),
            PATH,
            SORT,
            LIMIT,
            OFFSET,
            MIN_BYTES,
        ],
    },
    Tool {
        name: "orbit_cleanup_candidates",
        description: "Review dependencies, builds, caches, temporary files, installers aged 90+ days and virtual disks. Groups cover all pages without double counting. Confidence describes the match, never permission to delete. Verify backups and current use first. This tool cannot delete files.",
        params: &[VOLUME, PATH, SORT, LIMIT, OFFSET, MIN_BYTES],
    },
    Tool {
        name: "orbit_file_types",
        description: "Summarize file counts and sizes by type, including videos and virtual disks. Counts each indexed file once under the chosen path.",
        params: &[VOLUME, PATH, SORT],
    },
    Tool {
        name: "orbit_request_rescan",
        description: "Prepare a copyable request for the user to review in Orbit. Return the exact request string to the user. It does not launch the desktop, start a scan or grant permissions.",
        params: &[VOLUME],
    },
    Tool {
        name: "orbit_growth",
        description: "Compare logical folder sizes with prior daily snapshots. Unavailable for roots with folder exclusions.",
        params: &[
            VOLUME,
            Param(
                "days",
                "How many days back to compare.",
                Integer(1, 3650, 7),
            ),
            LIMIT,
            OFFSET,
        ],
    },
];

pub fn list() -> Vec<Value> {
    TOOLS.iter().map(|t| {
        let properties: Args = t.params.iter().map(|p| (p.0.to_owned(), p.schema())).collect();
        let required: Vec<_> = t.params.iter().filter(|p| matches!(p.2, Text(..))).map(|p| p.0).collect();
        json!({
            "name":t.name, "description":t.description,
            "inputSchema":{"type":"object", "properties":properties, "required":required, "additionalProperties":false},
            "annotations":{"readOnlyHint":true, "destructiveHint":false, "idempotentHint":true, "openWorldHint":false}
        })
    }).collect()
}

pub fn lookup(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

fn date(seconds: i64) -> Option<String> {
    if seconds == 0 {
        return None;
    }
    OffsetDateTime::from_unix_timestamp(seconds)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

fn day(value: i64) -> Option<String> {
    date(value.checked_mul(86400)?).map(|s| s[..10].to_owned())
}

fn scan_info(value: &mut Value, summary: &Summary, filtered: bool, now: i64) {
    // Skips are counted at scan time with no per-directory attribution.
    // An excluded subtree's contribution cannot be subtracted reliably.
    value["filtered"] = filtered.into();
    value["skipped"] = json!((!filtered).then_some(summary.skipped));
    let scanned = summary.scanned;
    value["scanned"] = scanned.into();
    value["scannedAt"] = json!(date(scanned));
    let age = now.saturating_sub(scanned);
    if scanned <= 0 || age < 0 {
        value["scanAgeSeconds"] = Value::Null;
        value["scanAge"] = if scanned <= 0 {
            "unknown"
        } else {
            "future timestamp"
        }
        .into();
        return;
    }
    value["scanAgeSeconds"] = age.into();
    value["scanAge"] = match age {
        0..60 => format!("{age} s"),
        60..3600 => format!("{} min", age / 60),
        3600..86400 => format!("{} h {} min", age / 3600, age / 60 % 60),
        _ => format!("{} d {} h", age / 86400, age / 3600 % 24),
    }
    .into();
}

fn page(items: Vec<Value>, total: usize, offset: usize) -> Value {
    let mut result = json!({"total":total,"hasMore":offset.saturating_add(items.len()) < total});
    result["items"] = Value::Array(items);
    result
}

fn growth(db: &Connection, volume: &str, days: i64, search: &Search) -> anyhow::Result<Value> {
    let (history, total) = catalog::growth_page(db, days, search.limit, search.offset)?;
    anyhow::ensure!(
        history
            .changes
            .iter()
            .all(|c| access::within(volume, &c.path)),
        "Invalid history path"
    );
    let mut result = json!(history);
    result["baselineDate"] = json!(day(history.baseline_day));
    result["currentDate"] = json!(day(history.current_day));
    result["total"] = total.into();
    result["hasMore"] = (search.offset + history.changes.len() < total).into();
    Ok(result)
}

fn rescan_request(summary: &Summary) -> anyhow::Result<Value> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Request<'a> {
        orbit_request: &'static str,
        volume: &'a str,
        scanned: i64,
        journal: bool,
    }
    anyhow::ensure!(
        (1..=253402300799).contains(&summary.scanned),
        "Invalid scan timestamp"
    );
    let request = serde_json::to_string(&Request {
        orbit_request: "rescan",
        volume: &summary.volume,
        scanned: summary.scanned,
        journal: summary.journal,
    })?;
    Ok(json!({
        "request":request,"status":"awaiting user action",
        "instructions":"Copy the request string into Review rescan request in Orbit. Check the location and scan method before approving. No scan has started."
    }))
}

impl Tool {
    fn validate(&self, args: &mut Args) -> Result<(), Failure> {
        if args.contains_key("path") && (args.contains_key("parent") || args["path"].is_null()) {
            return Err(Invalid(
                "Supply a folder path or a parent ID, never both or null.".into(),
            ));
        }
        if args.get("nonOverlapping") == Some(&Value::Bool(true))
            && args.get("foldersOnly") == Some(&Value::Bool(false))
        {
            return Err(Invalid("nonOverlapping requires folders.".into()));
        }
        for param in self.params {
            param.read(args)?;
        }
        if args.len() != self.params.len() {
            return Err(Invalid(
                "Unexpected argument. See tools/list for supported parameters.".into(),
            ));
        }
        if (args.get("foldersOnly") == Some(&Value::Bool(true))
            || args.get("nonOverlapping") == Some(&Value::Bool(true)))
            && args.get("filesOnly") == Some(&Value::Bool(true))
        {
            return Err(Invalid("Choose either filesOnly or foldersOnly.".into()));
        }
        Ok(())
    }

    pub fn call(&self, shares: &Shares, args: &mut Args) -> Result<String, Failure> {
        self.validate(args)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Unavailable)?
            .as_secs() as i64;
        if self.name == "orbit_volumes" {
            let roots = shares.volumes().map_err(|_| Unavailable)?;
            let total = roots.len();
            let offset = args["offset"].as_u64().unwrap() as usize;
            let items = roots
                .into_iter()
                .skip(offset)
                .take(args["limit"].as_u64().unwrap() as usize)
                .map(|root| {
                    let mut item = json!(root);
                    scan_info(&mut item, &root, shares.filtered(&root.volume), now);
                    item
                })
                .collect();
            return encode(&page(items, total, offset));
        }

        let volume = args
            .remove("volume")
            .and_then(|v| access::root(v.as_str()?))
            .ok_or_else(|| {
                Invalid(
                    "Use an indexed drive (C:) or absolute local folder path from orbit_volumes."
                        .into(),
                )
            })?;
        let days = args
            .remove("days")
            .and_then(|v| v.as_i64())
            .unwrap_or_default();
        let path = args.remove("path");
        let path = path.as_ref().and_then(Value::as_str);
        let sort = args.remove("sortBy");
        let allocated = sort.as_ref().and_then(Value::as_str) != Some("logical");
        let disjoint = args.remove("nonOverlapping") == Some(Value::Bool(true));
        let mut search: Search =
            serde_json::from_value(Value::Object(std::mem::take(args))).map_err(|_| Unavailable)?;
        let filtered = shares.filtered(&volume);
        // Historical paths and rollups cannot be filtered using today's IDs.
        if filtered && self.name == "orbit_growth" {
            return Err(Unavailable);
        }
        let mut result = shares
            .read(&volume, |db, protected| {
                let summary = catalog::summary(db)?;
                let within = match path {
                    Some(folder) => catalog::resolve_folder(db, folder)?,
                    None => ROOT,
                };
                let mut result = match self.name {
                    "orbit_growth" => growth(db, &volume, days, &search)?,
                    "orbit_request_rescan" => rescan_request(&summary)?,
                    "orbit_cleanup_candidates" => {
                        analysis::cleanup(db, within, allocated, &search, now, protected)?
                    }
                    "orbit_file_types" => analysis::file_types(db, within, allocated)?,
                    _ => {
                        if self.name == "orbit_browse" && path.is_some() {
                            search.parent = Some(within.to_string());
                        }
                        if self.name == "orbit_stale_folders" {
                            search.before_utc = now - days * 86400;
                            search.folders_only = true;
                        }
                        search.folders_only |= disjoint;
                        let (items, total) =
                            catalog::ranked(db, &search, within, allocated, disjoint)?;
                        page(
                            items.into_iter().map(|item| json!(item)).collect(),
                            total,
                            search.offset,
                        )
                    }
                };
                scan_info(&mut result, &summary, filtered, now);
                Ok(result)
            })
            .map_err(|_| Unavailable)?;
        if let Some(sort) = sort {
            result["sortBy"] = sort;
        }
        if let Some(items) = result.get_mut("items").and_then(Value::as_array_mut) {
            for item in items {
                if self.name != "orbit_file_types"
                    && !item["path"]
                        .as_str()
                        .is_some_and(|p| access::within(&volume, p) && shares.visible(p))
                {
                    return Err(Unavailable);
                }
                if let Some(timestamp) = item["modifiedUtc"].as_i64() {
                    item["modifiedAt"] = json!(date(timestamp));
                }
            }
        }
        encode(&result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(name: &str, mut args: Value) -> Result<Value, Failure> {
        lookup(name)
            .unwrap()
            .validate(args.as_object_mut().unwrap())?;
        Ok(args)
    }

    #[test]
    fn missing_and_future_scan_times_are_never_reported_as_fresh() {
        let mut summary = Summary {
            volume: "Z:".into(),
            scanned: 0,
            skipped: 3,
            journal: false,
            estimated: false,
            bytes: 0,
            allocated: 0,
            files: 0,
        };
        let mut value = json!({});
        scan_info(&mut value, &summary, false, 1);
        assert_eq!(value["scanAge"], "unknown");
        assert_eq!(value["skipped"], 3);
        assert!(value["scannedAt"].is_null() && value["scanAgeSeconds"].is_null());
        assert!(rescan_request(&summary).is_err());
        summary.scanned = 2;
        scan_info(&mut value, &summary, true, 1);
        assert_eq!(value["scanAge"], "future timestamp");
        assert!(value["skipped"].is_null() && value["scanAgeSeconds"].is_null());
        for (age, text) in [
            (0, "0 s"),
            (61, "1 min"),
            (3660, "1 h 1 min"),
            (90_000, "1 d 1 h"),
        ] {
            scan_info(&mut value, &summary, false, 2 + age);
            assert_eq!(value["scanAge"], text);
            assert_eq!(value["scanAgeSeconds"], age);
        }
        assert_eq!(day(i64::MAX), None);
    }

    #[test]
    fn parent_strings_and_safe_legacy_integers() {
        for (parent, expected) in [
            (json!(0), "0"),
            (json!(SAFE_MAX), "9007199254740991"),
            (json!("9007199254740992"), "9007199254740992"),
            (json!("9223372036854775807"), "9223372036854775807"),
        ] {
            let args = validate("orbit_browse", json!({"volume":"C:", "parent":parent})).unwrap();
            assert_eq!(args["parent"], expected);
        }
        for parent in [
            json!(-1),
            json!(SAFE_MAX + 1),
            json!(5.0),
            json!(null),
            json!("-0"),
            json!("+5"),
            json!("05"),
            json!(" 5"),
            json!("9223372036854775808"),
        ] {
            assert!(matches!(
                validate("orbit_browse", json!({"volume":"C:", "parent":parent})),
                Err(Invalid(_))
            ));
        }
    }

    #[test]
    fn reject_unknown_wrong_type_and_out_of_range_arguments() {
        for (name, args) in [
            ("orbit_volumes", json!({"extra":"secret"})),
            (
                "orbit_browse",
                json!({"volume":"C:","parent":"5","path":"Users"}),
            ),
            ("orbit_find", json!({"volume":"C:","query":"x","path":null})),
            ("orbit_browse", json!({"volume":"C:","path":""})),
            ("orbit_largest", json!({"volume":"C:","sortBy":"size"})),
            (
                "orbit_largest",
                json!({"volume":"C:","nonOverlapping":true,"filesOnly":true}),
            ),
            ("orbit_request_rescan", json!({"volume":"C:","fast":true})),
            ("orbit_browse", json!({"volume":"C:","limit":501})),
            (
                "orbit_browse",
                json!({"volume":"C:","offset":2147483648_i64}),
            ),
            ("orbit_find", json!({"volume":"C:","query":" \t"})),
            ("orbit_find", json!({"volume":"C:","query":"x".repeat(513)})),
            (
                "orbit_find",
                json!({"volume":"C:","query":"x","beforeUtc":253402300800_i64}),
            ),
            (
                "orbit_largest",
                json!({"volume":"C:","filesOnly":true,"foldersOnly":true}),
            ),
            ("orbit_largest", json!({"volume":"C:","foldersOnly":"true"})),
            ("orbit_stale_folders", json!({"volume":"C:","days":18251})),
            ("orbit_growth", json!({"volume":"C:","days":0})),
        ] {
            assert!(matches!(validate(name, args), Err(Invalid(_))), "{name}");
        }
    }
}
