//! Merge per-resource specs into a single OpenAPI 3.0.3 document.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::common::is_http_method;
use crate::{logging, pyfmt};

const COMPONENT_SECTIONS: [&str; 9] = [
    "schemas",
    "parameters",
    "responses",
    "requestBodies",
    "headers",
    "examples",
    "links",
    "callbacks",
    "securitySchemes",
];

/// `'Loan Accounts (v2)'` to `LoanAccountsV2`.
fn camel_prefix(label: &str) -> String {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z0-9]+").expect("valid regex"));
    TOKEN
        .find_iter(label)
        .map(|t| {
            let (first, rest) = t.as_str().split_at(1);
            format!("{}{rest}", first.to_ascii_uppercase())
        })
        .collect()
}

/// A local component pointer with JSON-pointer escaping.
fn pointer(section: &str, name: &str) -> String {
    let escaped = name.replace('~', "~0").replace('/', "~1");
    format!("#/components/{section}/{escaped}")
}

/// Rename operationIds an earlier spec already used (Mambu repeats `getAll`).
fn dedupe_operation_ids(
    spec: &mut Value,
    prefix: &str,
    seen: &mut HashSet<String>,
) -> HashMap<String, String> {
    let mut renames = HashMap::new();
    let paths = spec.get_mut("paths").and_then(Value::as_object_mut);
    for item in paths.into_iter().flat_map(Map::values_mut) {
        let Some(item) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in item {
            if !(is_http_method(method) || method.to_lowercase() == "trace") {
                continue;
            }
            let Some(Value::String(id)) = operation.get_mut("operationId") else {
                continue;
            };
            if seen.insert(id.clone()) {
                continue;
            }
            let mut new_id = format!("{id}_{prefix}");
            let mut suffix = 2;
            while seen.contains(&new_id) {
                new_id = format!("{id}_{prefix}_{suffix}");
                suffix += 1;
            }
            seen.insert(new_id.clone());
            renames.insert(std::mem::replace(id, new_id.clone()), new_id);
        }
    }
    renames
}

/// Point link objects at renamed operations. Anything with `responses` is an
/// operation itself, not a link.
fn update_links(node: &mut Value, renames: &HashMap<String, String>) {
    match node {
        Value::Object(map) => {
            if !map.contains_key("responses")
                && let Some(Value::String(id)) = map.get_mut("operationId")
                && let Some(new_id) = renames.get(id)
            {
                id.clone_from(new_id);
            }
            map.values_mut().for_each(|v| update_links(v, renames));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| update_links(v, renames)),
        _ => {}
    }
}

/// Replace every `$ref` that exactly matches a renamed pointer.
fn rewrite_refs(node: &mut Value, renames: &HashMap<String, String>) {
    match node {
        Value::Object(map) => {
            for (key, value) in map {
                match value {
                    Value::String(s) if key == "$ref" && renames.contains_key(s) => {
                        s.clone_from(&renames[s]);
                    }
                    _ => rewrite_refs(value, renames),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| rewrite_refs(v, renames)),
        _ => {}
    }
}

/// The `$ref` renames one spec needs, and the `(section, name)` slots it filled.
#[derive(Default)]
struct Merged {
    renames: HashMap<String, String>,
    inserted: Vec<(&'static str, String)>,
}

/// Add one spec's components to the merged set.
/// Identical definitions are shared; conflicting ones get the resource prefix.
fn merge_components(spec: &Value, prefix: &str, merged: &mut Map<String, Value>) -> Merged {
    let mut result = Merged::default();
    for section in COMPONENT_SECTIONS {
        let target = merged
            .entry(section)
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(target) = target.as_object_mut() else {
            continue;
        };
        let incoming = spec
            .get("components")
            .and_then(|c| c.get(section))
            .and_then(Value::as_object);
        for (name, definition) in incoming.into_iter().flatten() {
            let canon = pyfmt::canon(definition);
            let conflicts = |target: &Map<String, Value>, key: &str| {
                target.get(key).is_some_and(|d| pyfmt::canon(d) != canon)
            };
            if !conflicts(target, name) {
                if !target.contains_key(name) {
                    target.insert(name.clone(), definition.clone());
                    result.inserted.push((section, name.clone()));
                }
                continue;
            }
            let mut new_name = format!("{prefix}_{name}");
            let mut suffix = 2;
            while conflicts(target, &new_name) {
                new_name = format!("{prefix}_{name}_{suffix}");
                suffix += 1;
            }
            result
                .renames
                .insert(pointer(section, name), pointer(section, &new_name));
            if !target.contains_key(&new_name) {
                target.insert(new_name.clone(), definition.clone());
                result.inserted.push((section, new_name));
            }
        }
    }
    result
}

/// Merge `(label, spec)` pairs into one document.
pub fn build_merged_spec(specs: &[(String, &Value)], tenant: &str, timestamp: &str) -> Value {
    let mut paths = Map::new();
    let mut components = Map::new();
    let mut warnings = Vec::new();
    let mut seen_ids = HashSet::new();

    for (label, spec) in specs {
        if !spec.is_object() {
            continue;
        }
        let mut spec = (*spec).clone();
        let prefix = camel_prefix(label);

        let id_renames = dedupe_operation_ids(&mut spec, &prefix, &mut seen_ids);
        if !id_renames.is_empty() {
            update_links(&mut spec, &id_renames);
        }
        let added = merge_components(&spec, &prefix, &mut components);
        if !added.renames.is_empty() {
            rewrite_refs(&mut spec, &added.renames);
            // The definitions this spec contributed refer to its own names too.
            for (section, name) in &added.inserted {
                if let Some(definition) = components.get_mut(*section).and_then(|s| s.get_mut(name))
                {
                    rewrite_refs(definition, &added.renames);
                }
            }
        }

        if let Some(Value::Object(items)) = spec.get_mut("paths").map(Value::take) {
            for (path, item) in items {
                if paths.contains_key(&path) {
                    let warning = format!(
                        "Path collision: '{path}' from resource '{label}' skipped (already defined)"
                    );
                    logging::warning(&warning);
                    warnings.push(Value::String(warning));
                } else {
                    paths.insert(path, item);
                }
            }
        }
    }

    components.retain(|_, v| v.as_object().is_some_and(|o| !o.is_empty()));

    let labels: Vec<&str> = specs.iter().map(|(label, _)| label.as_str()).collect();
    let mut merged = json!({
        "openapi": "3.0.3",
        "info": {
            "title": "Mambu API (merged)",
            "version": timestamp,
            "description": format!(
                "Merged Mambu API documentation for tenant {tenant}, combining {} resources.",
                specs.len()
            ),
            "x-merged-from": labels,
        },
        "servers": [{"url": format!("https://{tenant}/api")}],
        "paths": paths,
        "components": components,
    });
    if !warnings.is_empty() {
        merged["info"]["x-merge-warnings"] = Value::Array(warnings);
    }
    merged
}
