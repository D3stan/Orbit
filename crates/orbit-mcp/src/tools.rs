use crate::{
    access::{self, Shares},
    protocol::encode,
};
use orbit_core::Search;
use orbit_index::catalog;
use serde_json::{Map, Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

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
            Text(_, _) => Value::Null,
            Integer(_, _, default) => default.into(),
            Flag => false.into(),
            Parent => orbit_core::ROOT.to_string().into(),
        });
        match kind {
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
const MIN_BYTES: Param = Param(
    "minBytes",
    "Minimum size in bytes.",
    Integer(0, i64::MAX, 0),
);
const FOLDERS: Param = Param("foldersOnly", "Exclude individual files.", Flag);

pub struct Tool {
    name: &'static str,
    description: &'static str,
    params: &'static [Param],
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "orbit_volumes",
        description: "List shared indexed drives and folder roots. Use these volume identifiers in the other tools.",
        params: &[],
    },
    Tool {
        name: "orbit_browse",
        description: "List direct children of an indexed folder. Omit parent for the root. Increase offset by limit to read the next page.",
        params: &[
            VOLUME,
            Param(
                "parent",
                "Use a returned folder ID as a decimal string. The root ID is 5.",
                Parent,
            ),
            LIMIT,
            Param(
                "offset",
                "Number of children to skip.",
                Integer(0, i32::MAX as i64, 0),
            ),
        ],
    },
    Tool {
        name: "orbit_find",
        description: "Search indexed names across a volume. Optionally restrict size, modification time and entry type.",
        params: &[
            VOLUME,
            Param("query", "Text to find in indexed names.", Text(1, 512)),
            LIMIT,
            MIN_BYTES,
            Param(
                "beforeUtc",
                "Modified before this UTC Unix timestamp in seconds. Zero disables the cutoff.",
                Integer(0, 253402300799, 0),
            ),
            FOLDERS,
        ],
    },
    Tool {
        name: "orbit_largest",
        description: "Return the largest indexed entries by size. Folder totals can overlap with descendants.",
        params: &[
            VOLUME,
            LIMIT,
            MIN_BYTES,
            FOLDERS,
            Param(
                "filesOnly",
                "Exclude folders. Cannot be combined with foldersOnly.",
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
            LIMIT,
            MIN_BYTES,
        ],
    },
    Tool {
        name: "orbit_growth",
        description: "Compare indexed space usage against recorded history for a volume. Results depend on the snapshots available.",
        params: &[
            VOLUME,
            Param(
                "days",
                "How many days back to compare.",
                Integer(1, 3650, 7),
            ),
            LIMIT,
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

impl Tool {
    fn validate(&self, args: &mut Args) -> Result<(), Failure> {
        for param in self.params {
            param.read(args)?;
        }
        if args.len() != self.params.len() {
            return Err(Invalid(
                "Unexpected argument. See tools/list for supported parameters.".into(),
            ));
        }
        if args.get("foldersOnly") == Some(&Value::Bool(true))
            && args.get("filesOnly") == Some(&Value::Bool(true))
        {
            return Err(Invalid("Choose either filesOnly or foldersOnly.".into()));
        }
        Ok(())
    }

    pub fn call(&self, shares: &Shares, args: &mut Args) -> Result<String, Failure> {
        self.validate(args)?;
        if self.name == "orbit_volumes" {
            return encode(&shares.volumes().map_err(|_| Unavailable)?);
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
        let days = args.remove("days").and_then(|v| v.as_i64());
        let mut search: Search =
            serde_json::from_value(Value::Object(std::mem::take(args))).map_err(|_| Unavailable)?;
        if let Some(days) = days {
            if self.name == "orbit_growth" {
                // Historical paths and ancestor rollups predate the current
                // tree. They cannot be redacted using today's folder IDs.
                if shares.filtered(&volume) {
                    return Err(Unavailable);
                }
                let history = shares
                    .read(&volume, |db| catalog::growth(db, days, search.limit))
                    .map_err(|_| Unavailable)?;
                if !history
                    .changes
                    .iter()
                    .all(|c| access::within(&volume, &c.path))
                {
                    return Err(Unavailable);
                }
                return encode(&history);
            }
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Unavailable)?;
            search.before_utc = now.as_secs() as i64 - days * 86400;
            search.folders_only = true;
        }
        let items = shares
            .read(&volume, |db| catalog::search(db, &search))
            .map_err(|_| Unavailable)?;
        if !items.iter().all(|i| access::within(&volume, &i.path)) {
            return Err(Unavailable);
        }
        encode(&items)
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
