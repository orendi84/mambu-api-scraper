//! Constants and helpers shared by every subcommand.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::pyfmt;

pub const DEFAULT_TENANT: &str = "demotenant.dev.mambucloud.com";
pub const STREAMING_API_URL: &str =
    "https://api.mambu.com/streaming-api/mambu-streaming-api-spec-oas3.json";
pub const MAX_FAILURE_RATIO: f64 = 0.10;
pub const LOG_FILENAME: &str = "mambu_openapi_fetcher.log";

/// HTTP methods that make a path item member an operation.
pub const HTTP_METHODS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];

/// True when `method` names an HTTP operation, ignoring case.
pub fn is_http_method(method: &str) -> bool {
    HTTP_METHODS.contains(&method.to_lowercase().as_str())
}

static EMPTY_MAP: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);
static EMPTY_OBJECT: LazyLock<Value> = LazyLock::new(|| Value::Object(Map::new()));

/// An empty JSON object with a `'static` lifetime.
pub fn empty_object() -> &'static Value {
    &EMPTY_OBJECT
}

/// A snapshot whose structure cannot be analysed. `diff` and `scorecard` gate
/// automation, so they fail on it instead of reporting "nothing found".
#[derive(Debug, PartialEq, Eq)]
pub struct ShapeError(pub String);

impl std::fmt::Display for ShapeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unexpected document shape: {}", self.0)
    }
}

impl std::error::Error for ShapeError {}

fn shape(what: &str, expected: &str) -> ShapeError {
    ShapeError(format!("'{what}' is not {expected}"))
}

/// The value as an object, or an error naming `what`.
pub fn as_object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, ShapeError> {
    value.as_object().ok_or_else(|| shape(what, "an object"))
}

/// `parent[key]` as an object; an absent key is an empty object.
pub fn object_at<'a>(parent: &'a Value, key: &str) -> Result<&'a Map<String, Value>, ShapeError> {
    match as_object(parent, key)?.get(key) {
        None => Ok(&EMPTY_MAP),
        Some(value) => as_object(value, key),
    }
}

/// `parent[key]` as an array; an absent key is an empty array.
pub fn array_at<'a>(parent: &'a Value, key: &str) -> Result<&'a [Value], ShapeError> {
    match as_object(parent, key)?.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(shape(key, "an array")),
    }
}

/// `parent[key]` as a string; an absent key is the empty string.
pub fn string_at<'a>(parent: &'a Value, key: &str) -> Result<&'a str, ShapeError> {
    match as_object(parent, key)?.get(key) {
        None => Ok(""),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(shape(key, "a string")),
    }
}

/// `parent[key]` formatted with `str()`, or `default` when absent.
pub fn text_at(parent: &Value, key: &str, default: &str) -> String {
    parent
        .get(key)
        .map_or_else(|| default.to_string(), pyfmt::str_of)
}

/// Python truthiness.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `parent[key]` when present and truthy.
pub fn truthy_at<'a>(parent: &'a Value, key: &str) -> Option<&'a Value> {
    parent.get(key).filter(|v| truthy(v))
}

/// The `$ref` pointer of a schema-like object, if it has a string one.
pub fn ref_of(value: &Value) -> Option<&str> {
    value.get("$ref").and_then(Value::as_str)
}

/// The last segment of a `$ref` pointer.
pub fn ref_name(pointer: &str) -> &str {
    pointer.rsplit('/').next().unwrap_or(pointer)
}

/// Split `user:password` at the first colon.
pub fn parse_auth(auth: &str) -> Result<(String, String), String> {
    auth.split_once(':')
        .map(|(user, password)| (user.to_string(), password.to_string()))
        .ok_or_else(|| {
            "--auth / MAMBU_AUTH must be in user:password format; got no colon in provided value"
                .to_string()
        })
}

/// Resolve a local `$ref` JSON pointer (RFC 6901). `None` when the pointer is
/// not local, the target is missing, or the target is `null`.
pub fn resolve_ref<'a>(spec: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut node = spec;
    for part in pointer.strip_prefix("#/")?.split('/') {
        let part = part.replace("~1", "/").replace("~0", "~");
        node = match node {
            Value::Array(items) => {
                // Negative indexes count from the end, as they always have here.
                let index: i64 = part.trim().parse().ok()?;
                let index = if index < 0 {
                    index + items.len() as i64
                } else {
                    index
                };
                items.get(usize::try_from(index).ok()?)?
            }
            Value::Object(map) => map.get(&part)?,
            _ => return None,
        };
    }
    (!node.is_null()).then_some(node)
}

/// Follow `value`'s `$ref` if it has one. A reference that does not lead to an
/// object yields an empty object.
pub fn deref_object<'a>(spec: &'a Value, value: &'a Value) -> &'a Value {
    match value.get("$ref") {
        None => value,
        Some(pointer) => pointer
            .as_str()
            .and_then(|p| resolve_ref(spec, p))
            .filter(|v| v.is_object())
            .unwrap_or_else(|| empty_object()),
    }
}

/// Resolve a parameter that may be a `$ref`. `None` for anything unresolvable.
pub fn resolve_param<'a>(spec: &'a Value, parameter: &'a Value) -> Option<&'a Value> {
    if !parameter.is_object() {
        return None;
    }
    match parameter.get("$ref") {
        None => Some(parameter),
        Some(pointer) => resolve_ref(spec, pointer.as_str()?).filter(|v| v.is_object()),
    }
}

fn deduplicate(base: String, seen: &mut HashMap<String, usize>) -> String {
    let count = seen.entry(base.clone()).or_insert(0);
    *count += 1;
    match *count {
        1 => base,
        n => format!("{base}-{}", n - 1),
    }
}

/// GitHub-style heading anchor, with `-1`, `-2` suffixes for repeats.
pub fn github_anchor(label: &str, seen: &mut HashMap<String, usize>) -> String {
    static STRIP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_\s-]").expect("valid regex"));
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));
    let lower = label.to_lowercase();
    let stripped = STRIP.replace_all(&lower, "");
    let slug = SPACES.replace_all(&stripped, "-");
    deduplicate(slug.trim_matches('-').to_string(), seen)
}

/// Filesystem-safe slug for split Markdown file names.
pub fn slugify_filename(label: &str, seen: &mut HashMap<String, usize>) -> String {
    static OTHER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^a-z0-9]+").expect("valid regex"));
    let lower = label.to_lowercase();
    let slug = OTHER.replace_all(&lower, "-");
    let slug = match slug.trim_matches('-') {
        "" => "resource",
        s => s,
    };
    deduplicate(slug.to_string(), seen)
}

/// Make a string safe for a Markdown table cell.
pub fn md_cell(text: &str) -> String {
    text.replace('\n', " ").replace('|', "\\|")
}
