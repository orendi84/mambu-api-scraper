//! Discovery, retrieval and normalization of Mambu's OpenAPI specs.

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use regex::Regex;
use serde_json::{Map, Value};

use crate::common::{STREAMING_API_URL, is_http_method, text_at, truthy_at};
use crate::http::{HttpClient, Response};
use crate::{logging, pyfmt};

/// Deeper documents are rejected rather than risking a stack overflow.
const MAX_DEPTH: usize = 1000;

fn nesting_depth(text: &str) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0, false, false);
    for byte in text.bytes() {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                max = max.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

/// Parse a JSON document, keeping key order and number precision.
pub fn parse_json(text: &str) -> Result<Value, String> {
    if nesting_depth(text) > MAX_DEPTH {
        return Err(format!("JSON is nested more than {MAX_DEPTH} levels deep"));
    }
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let value = serde::Deserialize::deserialize(&mut deserializer).map_err(|e| e.to_string())?;
    deserializer.end().map_err(|e| e.to_string())?;
    Ok(value)
}

fn response_json(response: &Response) -> Result<Value, String> {
    parse_json(response.body.trim_start_matches('\u{feff}'))
}

/// GET a URL and parse its JSON body, treating 4xx and 5xx as errors.
fn get_json(client: &dyn HttpClient, url: &str) -> Result<Value, String> {
    let response = client.get(url)?;
    if response.status >= 400 {
        return Err(format!("{} error for url: {url}", response.status));
    }
    response_json(&response)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.as_str().contains(['.', 'e', 'E']) => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// List all API resources. Each entry's `resourcePaths[0].jsonPath` is copied
/// to a top-level `jsonPath` unless a non-empty one is already there.
pub fn fetch_resource_index(client: &dyn HttpClient, base_url: &str) -> Result<Vec<Value>, String> {
    let url = format!("{base_url}/api/openapi/resources");
    logging::info(&format!("Fetching resource index from {url}"));
    let data = get_json(client, &url)?;
    // {"items": [...]} on some tenants, a plain list on others.
    let data = match data {
        Value::Object(mut map) => match map.shift_remove("items") {
            Some(items) => items,
            None => {
                let keys: Vec<String> = map.keys().cloned().collect();
                return Err(format!(
                    "Unexpected resource index shape: dict with no 'items' key. Keys: {}",
                    pyfmt::repr_str_list(&keys)
                ));
            }
        },
        other => other,
    };
    let Value::Array(mut resources) = data else {
        return Err(format!(
            "Unexpected resource index shape: expected list, got {}",
            type_name(&data)
        ));
    };
    for resource in &mut resources {
        if truthy_at(resource, "jsonPath").is_some() {
            continue;
        }
        let path = resource
            .get("resourcePaths")
            .and_then(|paths| paths.get(0))
            .and_then(|first| truthy_at(first, "jsonPath"))
            .cloned();
        if let (Some(path), Some(map)) = (path, resource.as_object_mut()) {
            map.insert("jsonPath".to_string(), path);
        }
    }
    logging::info(&format!(
        "Found {} API resources from /api/openapi/resources",
        resources.len()
    ));
    Ok(resources)
}

/// `json/clients_v2_swagger.json` to `openapi/resources/clients/v2`. A path
/// already in the new form is returned unchanged.
pub fn derive_openapi_path(json_path: &str) -> Option<String> {
    static OLD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^json/([^/]+)_v(\d+)_swagger\.json$").expect("valid regex"));
    static NEW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^openapi/resources/[^/]+/v\d+$").expect("valid regex"));
    if NEW.is_match(json_path) {
        return Some(json_path.to_string());
    }
    OLD.captures(json_path)
        .map(|c| format!("openapi/resources/{}/v{}", &c[1], &c[2]))
}

/// Serializer internals swagger-core leaks into schema objects.
const ARTIFACT_KEYS: [&str; 3] = ["exampleSetFlag", "specVersion", "jsonSchema"];

fn dedupe_enum(map: &mut Map<String, Value>) {
    if let Some(Value::Array(values)) = map.get_mut("enum") {
        let mut seen = HashSet::new();
        values.retain(|v| seen.insert(pyfmt::canon(v)));
    }
}

/// Remove swagger-core artifacts in place. Property names, examples, defaults
/// and `x-` extension payloads are never touched.
pub fn strip_swagger_artifacts(node: &mut Value) {
    match node {
        Value::Array(items) => items.iter_mut().for_each(strip_swagger_artifacts),
        Value::Object(map) => strip_object(map),
        _ => {}
    }
}

fn strip_object(map: &mut Map<String, Value>) {
    // `shift_remove` keeps the remaining keys in document order.
    for key in ARTIFACT_KEYS {
        map.shift_remove(key);
    }
    if let Some(Value::Array(types)) = map.get("types") {
        if map.contains_key("type") {
            map.shift_remove("types");
        } else if let [Value::String(only)] = types.as_slice() {
            let only = only.clone();
            map.insert("type".to_string(), Value::String(only));
            map.shift_remove("types");
        }
    }
    dedupe_enum(map);
    // Vendor extensions arrive wrapped in an `extensions` object; hoist them.
    if map
        .get("extensions")
        .and_then(Value::as_object)
        .is_some_and(|ext| ext.keys().all(|k| k.starts_with("x-")))
        && let Some(Value::Object(extensions)) = map.shift_remove("extensions")
    {
        for (key, value) in extensions {
            map.entry(key).or_insert(value);
        }
    }
    for (key, value) in map.iter_mut() {
        if matches!(key.as_str(), "example" | "examples" | "default") || key.starts_with("x-") {
            continue;
        }
        match value {
            // `default` inside `responses` is a response object, not a value.
            Value::Object(responses) if key == "responses" => {
                responses.values_mut().for_each(strip_swagger_artifacts);
            }
            Value::Object(named) if key == "properties" || key == "schemas" => {
                for (name, child) in named.iter_mut() {
                    if let Some(object) = child.as_object_mut()
                        && object.get("name").and_then(Value::as_str) == Some(name)
                    {
                        object.shift_remove("name");
                    }
                    strip_swagger_artifacts(child);
                }
            }
            other => strip_swagger_artifacts(other),
        }
    }
}

fn try_spec(client: &dyn HttpClient, url: &str) -> Option<Value> {
    let response = client.get(url).ok().filter(|r| r.status == 200)?;
    let mut spec = response_json(&response).ok()?;
    if spec.get("openapi").is_none() && spec.get("swagger").is_none() {
        return None;
    }
    strip_swagger_artifacts(&mut spec);
    Some(spec)
}

/// Fetch one spec from the unauthenticated openapi path, falling back to the
/// (possibly authenticated) `jsonPath`.
pub fn fetch_spec(
    client: &dyn HttpClient,
    base_url: &str,
    json_path: &str,
    label: &str,
) -> Option<Value> {
    let spec = derive_openapi_path(json_path)
        .and_then(|path| try_spec(client, &format!("{base_url}/api/{path}")))
        .or_else(|| try_spec(client, &format!("{base_url}/api/{json_path}")));
    if spec.is_none() {
        logging::warning(&format!("Failed to fetch spec for {label} from both paths"));
    }
    spec
}

/// Fetch the Streaming API spec from its static URL.
pub fn fetch_streaming_api(client: &dyn HttpClient) -> Option<Value> {
    logging::info(&format!(
        "Fetching Streaming API spec from {STREAMING_API_URL}"
    ));
    match get_json(client, STREAMING_API_URL) {
        Ok(mut spec) if spec.is_object() => {
            let paths = spec.get("paths").and_then(Value::as_object);
            logging::info(&format!(
                "Streaming API: {} endpoints",
                paths.map_or(0, Map::len)
            ));
            strip_swagger_artifacts(&mut spec);
            Some(spec)
        }
        Ok(_) => {
            logging::warning("Failed to fetch Streaming API: response is not an object");
            None
        }
        Err(e) => {
            logging::warning(&format!("Failed to fetch Streaming API: {e}"));
            None
        }
    }
}

/// Count path and method combinations.
pub fn count_endpoints(spec: &Value) -> usize {
    spec.get("paths")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
        .filter_map(Value::as_object)
        .flatten()
        .filter(|(method, details)| is_http_method(method) && details.is_object())
        .count()
}

/// Keep resources whose label contains any of the comma-separated terms,
/// ignoring case. Also returns every available label.
pub fn filter_resources(resources: &[Value], filter: &str) -> (Vec<Value>, Vec<String>) {
    let labels: Vec<String> = resources.iter().map(|r| text_at(r, "label", "")).collect();
    let terms: Vec<String> = filter
        .split(',')
        .map(|term| term.trim().to_lowercase())
        .filter(|term| !term.is_empty())
        .collect();
    let matched = resources
        .iter()
        .zip(&labels)
        .filter(|(_, label)| {
            let label = label.to_lowercase();
            terms.iter().any(|term| label.contains(term.as_str()))
        })
        .map(|(resource, _)| resource.clone())
        .collect();
    (matched, labels)
}

/// Why a saved snapshot could not be loaded.
#[derive(Debug)]
pub enum LoadError {
    Io(std::io::Error),
    Invalid(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for LoadError {}

/// Load a saved snapshot, normalizing artifacts that older ones may carry.
pub fn load_saved_output(path: &Path) -> Result<Value, LoadError> {
    let bytes = std::fs::read(path).map_err(LoadError::Io)?;
    let text = String::from_utf8(bytes).map_err(|e| LoadError::Invalid(e.to_string()))?;
    let mut data = parse_json(&text).map_err(LoadError::Invalid)?;
    let invalid = |message: &str| Err(LoadError::Invalid(message.to_string()));
    if !data.is_object() {
        return invalid(&format!(
            "Expected a JSON object at top level, got {}",
            type_name(&data)
        ));
    }
    match data.get_mut("resources") {
        None => return invalid("Saved JSON missing 'resources' field"),
        Some(resources) if !resources.is_array() => {
            return invalid("'resources' field must be a list");
        }
        Some(resources) => strip_swagger_artifacts(resources),
    }
    Ok(data)
}

/// The result of fetching every resource, in the index's order.
pub struct FetchedSpecs {
    pub specs: Vec<Value>,
    pub failures: usize,
    pub total_endpoints: usize,
}

struct Job {
    label: String,
    json_path: Option<String>,
}

/// Fetch all specs on `workers` threads.
pub fn fetch_all_specs(
    client: &dyn HttpClient,
    resources: &[Value],
    base_url: &str,
    workers: usize,
) -> std::io::Result<FetchedSpecs> {
    let jobs: Vec<Job> = resources
        .iter()
        .enumerate()
        .map(|(i, resource)| Job {
            label: text_at(resource, "label", &format!("Resource {}", i + 1)),
            json_path: truthy_at(resource, "jsonPath").map(pyfmt::str_of),
        })
        .collect();

    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(job) = jobs.get(index) else {
                return done;
            };
            if let Some(path) = &job.json_path
                && let Some(spec) = fetch_spec(client, base_url, path, &job.label)
            {
                done.push((index, spec));
            }
        }
    };

    let mut fetched: Vec<Option<Value>> = jobs.iter().map(|_| None).collect();
    std::thread::scope(|scope| -> std::io::Result<()> {
        let handles = (0..workers.clamp(1, jobs.len().max(1)))
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(16 * 1024 * 1024)
                    .spawn_scoped(scope, worker)
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        for handle in handles {
            // A crashed worker's resources simply count as failures.
            for (index, spec) in handle.join().unwrap_or_default() {
                fetched[index] = Some(spec);
            }
        }
        Ok(())
    })?;

    let mut result = FetchedSpecs {
        specs: Vec::new(),
        failures: 0,
        total_endpoints: 0,
    };
    let attempted = jobs.len();
    for (number, (job, spec)) in (1..).zip(jobs.into_iter().zip(fetched)) {
        let progress = format!("[{number}/{attempted}]");
        let label = job.label;
        match (job.json_path, spec) {
            (None, _) => {
                logging::warning(&format!("{progress} Skipping {label}: no jsonPath found"));
                result.failures += 1;
            }
            (Some(json_path), Some(spec)) => {
                let endpoints = count_endpoints(&spec);
                result.total_endpoints += endpoints;
                logging::info(&format!("{progress} {label} -> {endpoints} endpoints"));
                let mut entry = Map::new();
                entry.insert("label".to_string(), label.into());
                entry.insert("json_path".to_string(), json_path.into());
                entry.insert("endpoints".to_string(), endpoints.into());
                entry.insert("spec".to_string(), spec);
                result.specs.push(Value::Object(entry));
            }
            (Some(_), None) => {
                logging::warning(&format!("{progress} {label} -> FAILED"));
                result.failures += 1;
            }
        }
    }
    Ok(result)
}
