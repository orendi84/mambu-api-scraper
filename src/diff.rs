//! Structural diff between two saved snapshots.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::common::{
    ShapeError, array_at, as_object, deref_object, is_http_method, object_at, ref_name,
    resolve_param, string_at, text_at, truthy_at,
};
use crate::pyfmt;

type Result<T> = std::result::Result<T, ShapeError>;

/// Operations keyed by `(METHOD, path)`.
type Operations<'a> = BTreeMap<(String, &'a str), Operation<'a>>;

struct Operation<'a> {
    details: &'a Value,
    /// Path-item parameters first, so operation-level ones override them.
    parameters: Vec<&'a Value>,
}

/// An old and a new value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta<T> {
    pub old: T,
    pub new: T,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamId {
    pub name: String,
    pub location: String,
}

#[derive(Debug, Clone)]
pub struct ParamChange {
    pub id: ParamId,
    /// `(field, delta)` pairs, already formatted for display.
    pub changes: Vec<(&'static str, Delta<String>)>,
}

#[derive(Debug, Clone, Default)]
pub struct ParameterChanges {
    pub added: Vec<ParamId>,
    pub removed: Vec<ParamId>,
    pub changed: Vec<ParamChange>,
}

#[derive(Debug, Clone)]
pub struct TypeChange {
    pub name: String,
    pub old: String,
    pub new: String,
}

/// Property-level changes of a request body or a component schema.
#[derive(Debug, Clone, Default)]
pub struct PropertyChanges {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub type_changed: Vec<TypeChange>,
    pub required: Option<Delta<String>>,
    pub enumeration: Option<Delta<String>>,
}

impl PropertyChanges {
    fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.type_changed.is_empty()
            && self.required.is_none()
            && self.enumeration.is_none()
    }
}

#[derive(Debug, Clone, Default)]
pub struct CodeChanges {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// `"{code} {content-type}"` to schema signature.
pub type Signatures = BTreeMap<String, String>;

#[derive(Debug, Clone, Default)]
pub struct EndpointChanges {
    pub parameters: Option<ParameterChanges>,
    pub request_body: Option<PropertyChanges>,
    pub responses: Option<CodeChanges>,
    pub response_schema: Option<Delta<Signatures>>,
    pub deprecated: Option<Delta<bool>>,
}

impl EndpointChanges {
    fn is_empty(&self) -> bool {
        self.parameters.is_none()
            && self.request_body.is_none()
            && self.responses.is_none()
            && self.response_schema.is_none()
            && self.deprecated.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct Endpoint {
    pub method: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct ChangedEndpoint {
    pub endpoint: Endpoint,
    pub changes: EndpointChanges,
}

#[derive(Debug, Clone, Default)]
pub struct EndpointDiff {
    pub added: Vec<Endpoint>,
    pub removed: Vec<Endpoint>,
    pub changed: Vec<ChangedEndpoint>,
}

#[derive(Debug, Clone)]
pub struct ChangedSchema {
    pub name: String,
    pub changes: PropertyChanges,
}

#[derive(Debug, Clone, Default)]
pub struct SchemaDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<ChangedSchema>,
}

#[derive(Debug, Clone, Default)]
pub struct ResourceDiff {
    pub label: String,
    pub endpoints: EndpointDiff,
    pub schemas: SchemaDiff,
    pub deprecations_added: usize,
    pub deprecations_removed: usize,
}

impl ResourceDiff {
    fn has_changes(&self) -> bool {
        !(self.endpoints.added.is_empty()
            && self.endpoints.removed.is_empty()
            && self.endpoints.changed.is_empty()
            && self.schemas.added.is_empty()
            && self.schemas.removed.is_empty()
            && self.schemas.changed.is_empty())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub resources_added: usize,
    pub resources_removed: usize,
    pub resources_changed: usize,
    pub endpoints_added: usize,
    pub endpoints_removed: usize,
    pub endpoints_changed: usize,
    pub schemas_added: usize,
    pub schemas_removed: usize,
    pub schemas_changed: usize,
    pub deprecations_added: usize,
    pub deprecations_removed: usize,
}

#[derive(Debug, Clone)]
pub struct SnapshotId {
    pub timestamp: String,
    pub tenant: String,
}

/// The diff model. Every number in the rendered output comes from here.
#[derive(Debug, Clone)]
pub struct Diff {
    pub old: SnapshotId,
    pub new: SnapshotId,
    pub resources_added: Vec<String>,
    pub resources_removed: Vec<String>,
    pub resources_changed: Vec<ResourceDiff>,
    pub summary: Summary,
}

impl Diff {
    /// True if there is any structural change.
    pub fn has_changes(&self) -> bool {
        let s = &self.summary;
        [
            s.resources_added,
            s.resources_removed,
            s.resources_changed,
            s.endpoints_added,
            s.endpoints_removed,
            s.endpoints_changed,
            s.schemas_added,
            s.schemas_removed,
            s.schemas_changed,
        ]
        .iter()
        .any(|&n| n > 0)
    }
}

/// Split two key sets into (added, removed, common), each sorted.
fn partition<K: Ord + Clone, A, B>(
    old: &BTreeMap<K, A>,
    new: &BTreeMap<K, B>,
) -> (Vec<K>, Vec<K>, Vec<K>) {
    let added = new
        .keys()
        .filter(|k| !old.contains_key(k))
        .cloned()
        .collect();
    let removed = old
        .keys()
        .filter(|k| !new.contains_key(k))
        .cloned()
        .collect();
    let common = old
        .keys()
        .filter(|k| new.contains_key(k))
        .cloned()
        .collect();
    (added, removed, common)
}

fn parameters<'a>(spec: &'a Value, raw: &[&'a Value]) -> BTreeMap<(String, String), &'a Value> {
    raw.iter()
        .filter_map(|p| resolve_param(spec, p))
        .map(|p| ((text_at(p, "name", ""), text_at(p, "in", "")), p))
        .collect()
}

fn param_schema(parameter: &Value) -> Result<Option<&Map<String, Value>>> {
    parameter
        .get("schema")
        .map(|s| as_object(s, "schema"))
        .transpose()
}

fn enum_set(value: Option<&Value>) -> Result<Option<BTreeSet<String>>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => Ok(Some(items.iter().map(pyfmt::canon).collect())),
        Some(_) => Err(ShapeError("'enum' is not an array".to_string())),
    }
}

fn param_enum(parameter: &Value) -> Result<Option<BTreeSet<String>>> {
    let inline = param_schema(parameter)?
        .and_then(|s| s.get("enum"))
        .filter(|v| !v.is_null());
    enum_set(inline.or_else(|| parameter.get("enum")))
}

fn param_type(parameter: &Value) -> Result<Value> {
    Ok(param_schema(parameter)?
        .and_then(|s| s.get("type"))
        .or_else(|| parameter.get("type"))
        .cloned()
        .unwrap_or(Value::Null))
}

fn py_bool(value: bool) -> String {
    pyfmt::repr(&Value::Bool(value))
}

fn enum_text(set: &Option<BTreeSet<String>>) -> String {
    match set {
        None => "None".to_string(),
        Some(values) => pyfmt::repr_str_list(&values.iter().cloned().collect::<Vec<_>>()),
    }
}

fn param_changes(old: &Value, new: &Value) -> Result<Vec<(&'static str, Delta<String>)>> {
    let mut changes = Vec::new();
    let (old_type, new_type) = (param_type(old)?, param_type(new)?);
    if old_type != new_type {
        let delta = Delta {
            old: pyfmt::str_of(&old_type),
            new: pyfmt::str_of(&new_type),
        };
        changes.push(("type", delta));
    }
    let old_required = truthy_at(old, "required").is_some();
    let new_required = truthy_at(new, "required").is_some();
    if old_required != new_required {
        let delta = Delta {
            old: py_bool(old_required),
            new: py_bool(new_required),
        };
        changes.push(("required", delta));
    }
    let (old_enum, new_enum) = (param_enum(old)?, param_enum(new)?);
    if old_enum != new_enum {
        let delta = Delta {
            old: enum_text(&old_enum),
            new: enum_text(&new_enum),
        };
        changes.push(("enum", delta));
    }
    Ok(changes)
}

fn diff_parameters(
    old: &BTreeMap<(String, String), &Value>,
    new: &BTreeMap<(String, String), &Value>,
) -> Result<Option<ParameterChanges>> {
    let id = |(name, location): (String, String)| ParamId { name, location };
    let (added, removed, common) = partition(old, new);
    let mut changed = Vec::new();
    for key in common {
        let changes = param_changes(old[&key], new[&key])?;
        if !changes.is_empty() {
            changed.push(ParamChange {
                id: id(key),
                changes,
            });
        }
    }
    let empty = added.is_empty() && removed.is_empty() && changed.is_empty();
    Ok((!empty).then(|| ParameterChanges {
        added: added.into_iter().map(id).collect(),
        removed: removed.into_iter().map(id).collect(),
        changed,
    }))
}

fn type_of_ref(value: &Value) -> Result<&str> {
    string_at(value, "$ref").map(ref_name)
}

/// A stable type string for a property schema, one level deep.
fn property_type(schema: &Value) -> Result<String> {
    let Some(object) = schema.as_object() else {
        return Ok(String::new());
    };
    if object.contains_key("$ref") {
        return Ok(type_of_ref(schema)?.to_string());
    }
    let kind = text_at(schema, "type", "");
    if kind == "array"
        && let Some(items) = object.get("items")
        && let Some(items_object) = items.as_object()
    {
        return Ok(if items_object.contains_key("$ref") {
            format!("array[{}]", type_of_ref(items)?)
        } else {
            format!("array[{}]", text_at(items, "type", "object"))
        });
    }
    Ok(kind)
}

/// One-level-deep fingerprint of an object schema.
#[derive(Default, PartialEq)]
struct Shape {
    properties: BTreeMap<String, String>,
    required: BTreeSet<String>,
    enumeration: Option<BTreeSet<String>>,
}

fn shape_of(schema: &Value) -> Result<Shape> {
    let mut properties = BTreeMap::new();
    for (name, property) in object_at(schema, "properties")? {
        properties.insert(name.clone(), property_type(property)?);
    }
    Ok(Shape {
        properties,
        required: array_at(schema, "required")?
            .iter()
            .map(pyfmt::str_of)
            .collect(),
        enumeration: enum_set(schema.get("enum"))?,
    })
}

/// Shape of the first request body schema, by content type order.
fn request_body_shape(spec: &Value, details: &Value) -> Result<Option<Shape>> {
    let Some(body) = details.get("requestBody") else {
        return Ok(None);
    };
    let body = deref_object(spec, body);
    if !body.is_object() {
        return Ok(None);
    }
    let content: BTreeMap<_, _> = object_at(body, "content")?.iter().collect();
    for info in content.values() {
        let schema = as_object(info, "content")?.get("schema");
        let Some(schema) = schema else {
            return Ok(Some(Shape::default()));
        };
        if !schema.is_object() {
            continue;
        }
        let mut shape = shape_of(deref_object(spec, schema))?;
        shape.enumeration = None;
        return Ok(Some(shape));
    }
    Ok(None)
}

fn property_changes(old: &Shape, new: &Shape) -> PropertyChanges {
    let (added, removed, common) = partition(&old.properties, &new.properties);
    let type_changed = common
        .into_iter()
        .filter(|name| old.properties[name] != new.properties[name])
        .map(|name| TypeChange {
            old: old.properties[&name].clone(),
            new: new.properties[&name].clone(),
            name,
        })
        .collect();
    let list =
        |set: &BTreeSet<String>| pyfmt::repr_str_list(&set.iter().cloned().collect::<Vec<_>>());
    PropertyChanges {
        added,
        removed,
        type_changed,
        required: (old.required != new.required).then(|| Delta {
            old: list(&old.required),
            new: list(&new.required),
        }),
        enumeration: (old.enumeration != new.enumeration).then(|| Delta {
            old: enum_text(&old.enumeration),
            new: enum_text(&new.enumeration),
        }),
    }
}

/// Short deterministic fingerprint for an inline (non-`$ref`) schema.
fn inline_signature(schema: &Value) -> String {
    let digest = Sha256::digest(pyfmt::canon(schema).as_bytes());
    let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("inline:{hex}")
}

fn schema_signature(schema: &Value) -> Result<Option<String>> {
    let Some(object) = schema.as_object().filter(|o| !o.is_empty()) else {
        return Ok(None);
    };
    if object.contains_key("$ref") {
        return Ok(Some(type_of_ref(schema)?.to_string()));
    }
    if object.get("type").and_then(Value::as_str) == Some("array") {
        let items = object.get("items");
        if let Some(items) = items
            && let Some(items_object) = items.as_object()
        {
            if items_object.contains_key("$ref") {
                return Ok(Some(type_of_ref(items)?.to_string()));
            }
            if !items_object.is_empty() {
                return Ok(Some(format!("array[{}]", inline_signature(items))));
            }
        }
    }
    Ok(Some(inline_signature(schema)))
}

/// Signatures for every 2xx/102 response and media type, so that a change
/// behind an unchanged 200 still registers.
fn success_signatures(spec: &Value, details: &Value) -> Result<Signatures> {
    let mut signatures = Signatures::new();
    for (code, response) in object_at(details, "responses")? {
        if !(code.starts_with('2') || code == "102") {
            continue;
        }
        let response = deref_object(spec, response);
        if !response.is_object() {
            continue;
        }
        for (content_type, info) in object_at(response, "content")? {
            let schema = as_object(info, "content")?.get("schema");
            if let Some(signature) = schema.map(schema_signature).transpose()?.flatten() {
                signatures.insert(format!("{code} {content_type}"), signature);
            }
        }
    }
    Ok(signatures)
}

fn operations(spec: &Value) -> Result<Operations<'_>> {
    let mut operations = Operations::new();
    for (path, item) in object_at(spec, "paths")? {
        let Some(methods) = item.as_object() else {
            continue;
        };
        let inherited = methods
            .get("parameters")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for (method, details) in methods {
            if !is_http_method(method) || !details.is_object() {
                continue;
            }
            let own = array_at(details, "parameters")?;
            operations.insert(
                (method.to_uppercase(), path.as_str()),
                Operation {
                    details,
                    parameters: inherited.iter().chain(own).collect(),
                },
            );
        }
    }
    Ok(operations)
}

fn diff_endpoint(
    old_spec: &Value,
    new_spec: &Value,
    old: &Operation,
    new: &Operation,
) -> Result<EndpointChanges> {
    let mut changes = EndpointChanges {
        parameters: diff_parameters(
            &parameters(old_spec, &old.parameters),
            &parameters(new_spec, &new.parameters),
        )?,
        ..EndpointChanges::default()
    };

    let old_body = request_body_shape(old_spec, old.details)?;
    let new_body = request_body_shape(new_spec, new.details)?;
    if old_body != new_body {
        let body = property_changes(&old_body.unwrap_or_default(), &new_body.unwrap_or_default());
        changes.request_body = (!body.is_empty()).then_some(body);
    }

    let codes = |details| -> Result<BTreeMap<String, ()>> {
        Ok(object_at(details, "responses")?
            .keys()
            .map(|code| (code.clone(), ()))
            .collect())
    };
    let (added, removed, _) = partition(&codes(old.details)?, &codes(new.details)?);
    if !added.is_empty() || !removed.is_empty() {
        changes.responses = Some(CodeChanges { added, removed });
    }

    let old_signatures = success_signatures(old_spec, old.details)?;
    let new_signatures = success_signatures(new_spec, new.details)?;
    if old_signatures != new_signatures {
        changes.response_schema = Some(Delta {
            old: old_signatures,
            new: new_signatures,
        });
    }

    let old_deprecated = truthy_at(old.details, "deprecated").is_some();
    let new_deprecated = truthy_at(new.details, "deprecated").is_some();
    if old_deprecated != new_deprecated {
        changes.deprecated = Some(Delta {
            old: old_deprecated,
            new: new_deprecated,
        });
    }
    Ok(changes)
}

fn component_schemas(spec: &Value) -> Result<BTreeMap<&str, &Value>> {
    let components = as_object(spec, "spec")?.get("components");
    let Some(components) = components else {
        return Ok(BTreeMap::new());
    };
    Ok(object_at(components, "schemas")?
        .iter()
        .map(|(name, schema)| (name.as_str(), schema))
        .collect())
}

fn component_shape(spec: &Value, schema: &Value) -> Result<Shape> {
    let schema = deref_object(spec, schema);
    if schema.is_object() {
        shape_of(schema)
    } else {
        Ok(Shape::default())
    }
}

fn diff_resource(label: &str, old_entry: &Value, new_entry: &Value) -> Result<ResourceDiff> {
    let spec_of = |entry| -> Result<&Value> {
        Ok(as_object(entry, "resources")?
            .get("spec")
            .unwrap_or_else(|| crate::common::empty_object()))
    };
    let old_spec = spec_of(old_entry)?;
    let new_spec = spec_of(new_entry)?;
    let mut diff = ResourceDiff {
        label: label.to_string(),
        ..ResourceDiff::default()
    };

    let old_operations = operations(old_spec)?;
    let new_operations = operations(new_spec)?;
    let endpoint = |(method, path): (String, &str)| Endpoint {
        method,
        path: path.to_string(),
    };
    let (added, removed, common) = partition(&old_operations, &new_operations);
    diff.endpoints.added = added.into_iter().map(endpoint).collect();
    diff.endpoints.removed = removed.into_iter().map(endpoint).collect();
    for key in common {
        let changes = diff_endpoint(
            old_spec,
            new_spec,
            &old_operations[&key],
            &new_operations[&key],
        )?;
        if changes.is_empty() {
            continue;
        }
        match changes.deprecated {
            Some(Delta { new: true, .. }) => diff.deprecations_added += 1,
            Some(Delta { new: false, .. }) => diff.deprecations_removed += 1,
            None => {}
        }
        diff.endpoints.changed.push(ChangedEndpoint {
            endpoint: endpoint(key),
            changes,
        });
    }

    let old_schemas = component_schemas(old_spec)?;
    let new_schemas = component_schemas(new_spec)?;
    let (added, removed, common) = partition(&old_schemas, &new_schemas);
    diff.schemas.added = added.into_iter().map(str::to_string).collect();
    diff.schemas.removed = removed.into_iter().map(str::to_string).collect();
    for name in common {
        let changes = property_changes(
            &component_shape(old_spec, old_schemas[name])?,
            &component_shape(new_spec, new_schemas[name])?,
        );
        if !changes.is_empty() {
            diff.schemas.changed.push(ChangedSchema {
                name: name.to_string(),
                changes,
            });
        }
    }
    Ok(diff)
}

fn resources(envelope: &Value) -> Result<BTreeMap<String, &Value>> {
    array_at(envelope, "resources")?
        .iter()
        .map(|entry| {
            as_object(entry, "resources")?;
            Ok((text_at(entry, "label", ""), entry))
        })
        .collect()
}

fn snapshot_id(envelope: &Value) -> SnapshotId {
    SnapshotId {
        timestamp: text_at(envelope, "timestamp", ""),
        tenant: text_at(envelope, "tenant", ""),
    }
}

/// Compare two snapshot envelopes.
pub fn compute_diff(old: &Value, new: &Value) -> Result<Diff> {
    let old_resources = resources(old)?;
    let new_resources = resources(new)?;
    let (added, removed, common) = partition(&old_resources, &new_resources);

    let mut changed = Vec::new();
    for label in common {
        let diff = diff_resource(&label, old_resources[&label], new_resources[&label])?;
        if diff.has_changes() {
            changed.push(diff);
        }
    }

    let total = |count: fn(&ResourceDiff) -> usize| changed.iter().map(count).sum();
    let summary = Summary {
        resources_added: added.len(),
        resources_removed: removed.len(),
        resources_changed: changed.len(),
        endpoints_added: total(|d| d.endpoints.added.len()),
        endpoints_removed: total(|d| d.endpoints.removed.len()),
        endpoints_changed: total(|d| d.endpoints.changed.len()),
        schemas_added: total(|d| d.schemas.added.len()),
        schemas_removed: total(|d| d.schemas.removed.len()),
        schemas_changed: total(|d| d.schemas.changed.len()),
        deprecations_added: total(|d| d.deprecations_added),
        deprecations_removed: total(|d| d.deprecations_removed),
    };

    Ok(Diff {
        old: snapshot_id(old),
        new: snapshot_id(new),
        resources_added: added,
        resources_removed: removed,
        resources_changed: changed,
        summary,
    })
}

/// Render the diff as Markdown.
pub fn render_diff(model: &Diff) -> String {
    let s = &model.summary;
    let mut lines = vec![
        "# Mambu API Structural Diff".to_string(),
        String::new(),
        format!("Old: {} (tenant {})", model.old.timestamp, model.old.tenant),
        format!("New: {} (tenant {})", model.new.timestamp, model.new.tenant),
        String::new(),
        "## Summary".to_string(),
        String::new(),
        "| Category | Added | Removed | Changed |".to_string(),
        "|----------|-------|---------|---------|".to_string(),
        format!(
            "| Resources | {} | {} | {} |",
            s.resources_added, s.resources_removed, s.resources_changed
        ),
        format!(
            "| Endpoints | {} | {} | {} |",
            s.endpoints_added, s.endpoints_removed, s.endpoints_changed
        ),
        format!(
            "| Schemas | {} | {} | {} |",
            s.schemas_added, s.schemas_removed, s.schemas_changed
        ),
        String::new(),
        format!(
            "Deprecations added: {} | Deprecations removed: {}",
            s.deprecations_added, s.deprecations_removed
        ),
        String::new(),
    ];

    if !model.has_changes() {
        lines.push("No structural changes detected.".to_string());
        lines.push(String::new());
        return lines.join("\n");
    }

    for (title, labels) in [
        ("## Resources added", &model.resources_added),
        ("## Resources removed", &model.resources_removed),
    ] {
        if !labels.is_empty() {
            lines.push(title.to_string());
            lines.push(String::new());
            lines.extend(labels.iter().map(|label| format!("- {label}")));
            lines.push(String::new());
        }
    }

    let endpoint = |e: &Endpoint| format!("`{} {}`", e.method, e.path);
    for resource in &model.resources_changed {
        lines.push(format!("## {}", resource.label));
        lines.push(String::new());
        let endpoints = &resource.endpoints;
        for e in &endpoints.added {
            lines.push(format!("- Added: {}", endpoint(e)));
        }
        for e in &endpoints.removed {
            lines.push(format!("- Removed: {}", endpoint(e)));
        }
        for changed in &endpoints.changed {
            lines.push(format!("- Changed: {}", endpoint(&changed.endpoint)));
            render_endpoint_changes(&changed.changes, &mut lines);
        }
        for name in &resource.schemas.added {
            lines.push(format!("- Schema added: `{name}`"));
        }
        for name in &resource.schemas.removed {
            lines.push(format!("- Schema removed: `{name}`"));
        }
        for schema in &resource.schemas.changed {
            lines.push(format!("- Schema changed: `{}`", schema.name));
            render_schema_changes(&schema.changes, &mut lines);
        }
        lines.push(String::new());
    }

    lines.join("\n")
}

fn render_endpoint_changes(changes: &EndpointChanges, out: &mut Vec<String>) {
    if let Some(params) = &changes.parameters {
        for p in &params.added {
            out.push(format!(
                "  - Parameter added: `{}` (in {})",
                p.name, p.location
            ));
        }
        for p in &params.removed {
            out.push(format!(
                "  - Parameter removed: `{}` (in {})",
                p.name, p.location
            ));
        }
        for p in &params.changed {
            for (field, delta) in &p.changes {
                out.push(format!(
                    "  - Parameter `{}` (in {}) {field}: {} -> {}",
                    p.id.name, p.id.location, delta.old, delta.new
                ));
            }
        }
    }
    if let Some(body) = &changes.request_body {
        for name in &body.added {
            out.push(format!("  - Request body property added: `{name}`"));
        }
        for name in &body.removed {
            out.push(format!("  - Request body property removed: `{name}`"));
        }
        for tc in &body.type_changed {
            out.push(format!(
                "  - Request body property `{}` type: {} -> {}",
                tc.name, tc.old, tc.new
            ));
        }
        if let Some(required) = &body.required {
            out.push(format!(
                "  - Request body required: {} -> {}",
                required.old, required.new
            ));
        }
    }
    if let Some(responses) = &changes.responses {
        for code in &responses.added {
            out.push(format!("  - Response code added: `{code}`"));
        }
        for code in &responses.removed {
            out.push(format!("  - Response code removed: `{code}`"));
        }
    }
    if let Some(schema) = &changes.response_schema {
        let keys: BTreeSet<&String> = schema.old.keys().chain(schema.new.keys()).collect();
        for key in keys {
            let (old, new) = (schema.old.get(key), schema.new.get(key));
            if old != new {
                let text = |s: Option<&String>| match s {
                    Some(s) if !s.is_empty() => s.clone(),
                    _ => "(none)".to_string(),
                };
                out.push(format!(
                    "  - Response schema ({key}): {} -> {}",
                    text(old),
                    text(new)
                ));
            }
        }
    }
    if let Some(deprecated) = &changes.deprecated {
        out.push(format!(
            "  - Deprecated: {} -> {}",
            py_bool(deprecated.old),
            py_bool(deprecated.new)
        ));
    }
}

fn render_schema_changes(changes: &PropertyChanges, out: &mut Vec<String>) {
    for name in &changes.added {
        out.push(format!("  - Property added: `{name}`"));
    }
    for name in &changes.removed {
        out.push(format!("  - Property removed: `{name}`"));
    }
    for tc in &changes.type_changed {
        out.push(format!(
            "  - Property `{}` type: {} -> {}",
            tc.name, tc.old, tc.new
        ));
    }
    if let Some(required) = &changes.required {
        out.push(format!(
            "  - Required: {} -> {}",
            required.old, required.new
        ));
    }
    if let Some(enumeration) = &changes.enumeration {
        out.push(format!(
            "  - Enum: {} -> {}",
            enumeration.old, enumeration.new
        ));
    }
}
