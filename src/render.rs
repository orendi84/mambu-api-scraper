//! Markdown documentation rendering.
//!
//! Lenient by design: a malformed fragment renders as nothing rather than
//! aborting the whole document.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::common::{
    deref_object, github_anchor, is_http_method, md_cell, ref_name, ref_of, resolve_param,
    resolve_ref, slugify_filename, text_at, truthy, truthy_at,
};
use crate::pyfmt::{self, JsonStyle};

/// Header fields of a rendered document.
pub struct Meta {
    pub timestamp: String,
    pub tenant: String,
    pub resources_total: usize,
    pub endpoints_total: usize,
}

impl Meta {
    fn header_lines(&self) -> [String; 3] {
        [
            format!("*Generated: {}*", self.timestamp),
            format!("*Tenant: {}*", self.tenant),
            format!(
                "*Resources: {} | Endpoints: {}*",
                self.resources_total, self.endpoints_total
            ),
        ]
    }
}

fn entries(value: Option<&Value>) -> impl Iterator<Item = (&String, &Value)> {
    value.and_then(Value::as_object).into_iter().flatten()
}

fn sorted_entries(value: Option<&Value>) -> BTreeMap<&String, &Value> {
    entries(value).collect()
}

fn strings(value: Option<&Value>) -> impl Iterator<Item = String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(pyfmt::str_of)
}

/// Flatten an `allOf` composition into its properties and required names.
/// Sibling properties of the schema itself are applied last and win.
pub fn merge_allof(
    schema: &Value,
    spec: &Value,
    seen: &HashSet<String>,
) -> (Map<String, Value>, HashSet<String>) {
    let mut seen = seen.clone();
    let mut properties = Map::new();
    let mut required = HashSet::new();
    let members = schema.get("allOf").and_then(Value::as_array);
    for mut member in members.into_iter().flatten() {
        if !member.is_object() {
            continue;
        }
        if let Some(pointer) = ref_of(member) {
            if !seen.insert(ref_name(pointer).to_string()) {
                continue;
            }
            match resolve_ref(spec, pointer) {
                Some(resolved) if resolved.is_object() => member = resolved,
                _ => continue,
            }
        }
        if member.get("allOf").is_some() {
            let (inner_properties, inner_required) = merge_allof(member, spec, &seen);
            properties.extend(inner_properties);
            required.extend(inner_required);
        }
        for (name, property) in entries(member.get("properties")) {
            properties.insert(name.clone(), property.clone());
        }
        required.extend(strings(member.get("required")));
    }
    for (name, property) in entries(schema.get("properties")) {
        properties.insert(name.clone(), property.clone());
    }
    required.extend(strings(schema.get("required")));
    (properties, required)
}

/// The type column: a referenced name, `array[..]`, or the plain type.
fn property_type(property: &Value) -> String {
    if let Some(pointer) = ref_of(property) {
        return ref_name(pointer).to_string();
    }
    let kind = text_at(property, "type", "");
    if kind == "array"
        && let Some(items) = property.get("items")
    {
        return match ref_of(items) {
            Some(pointer) => format!("array[{}]", ref_name(pointer)),
            None => format!("array[{}]", text_at(items, "type", "object")),
        };
    }
    kind
}

/// Description cell text, extended with the enum values and example.
fn description(holder: &Value, schema: &Value) -> String {
    let mut text = text_at(holder, "description", "");
    if let Some(values) = truthy_at(schema, "enum").and_then(Value::as_array) {
        let values: Vec<String> = values.iter().map(|v| md_cell(&pyfmt::str_of(v))).collect();
        text.push_str(&format!(" Enum: {}", values.join(", ")));
    }
    if let Some(example) = schema.get("example").filter(|v| !v.is_null()) {
        text.push_str(&format!(" Example: `{}`", pyfmt::str_of(example)));
    }
    text
}

fn required_cell(required: bool) -> &'static str {
    if required { "Yes" } else { "No" }
}

fn property_table(
    properties: &Map<String, Value>,
    required: &HashSet<String>,
    prefix: &str,
    lines: &mut Vec<String>,
) {
    if properties.is_empty() {
        return;
    }
    lines.push(format!(
        "{prefix}| Property | Type | Required | Description |"
    ));
    lines.push(format!(
        "{prefix}|----------|------|----------|-------------|"
    ));
    let sorted: BTreeMap<_, _> = properties.iter().collect();
    for (name, property) in sorted {
        lines.push(format!(
            "{prefix}| {} | {} | {} | {} |",
            md_cell(name),
            md_cell(&property_type(property)),
            required_cell(required.contains(name)),
            md_cell(&description(property, property))
        ));
    }
    lines.push(String::new());
}

/// Render a schema as a Markdown property table. `seen` holds the reference
/// names already being expanded.
pub fn schema_to_markdown(
    schema: &Value,
    spec: &Value,
    indent: usize,
    seen: &HashSet<String>,
) -> Vec<String> {
    let prefix = "  ".repeat(indent);
    let mut seen = seen.clone();
    let mut schema = schema;

    if let Some(pointer) = ref_of(schema) {
        let name = ref_name(pointer);
        if !seen.insert(name.to_string()) {
            return vec![format!("{prefix}*{name} (circular reference)*")];
        }
        match resolve_ref(spec, pointer).filter(|v| truthy(v)) {
            Some(resolved) => schema = resolved,
            None => return vec![format!("{prefix}*{name}*")],
        }
    }

    let mut lines = Vec::new();
    if schema.get("allOf").is_some() {
        let (properties, required) = merge_allof(schema, spec, &seen);
        property_table(&properties, &required, &prefix, &mut lines);
        return lines;
    }

    if schema.get("type").and_then(Value::as_str) == Some("array")
        && let Some(items) = schema.get("items")
    {
        lines.push(format!("{prefix}*Array of:*"));
        lines.extend(schema_to_markdown(items, spec, indent, &seen));
        return lines;
    }

    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        let required = strings(schema.get("required")).collect();
        property_table(properties, &required, &prefix, &mut lines);
    }
    lines
}

fn render_schema(schema: &Value, spec: &Value) -> Vec<String> {
    schema_to_markdown(schema, spec, 0, &HashSet::new())
}

fn render_resolved(pointer: &str, spec: &Value, lines: &mut Vec<String>) {
    if let Some(resolved) = resolve_ref(spec, pointer).filter(|v| truthy(v)) {
        lines.extend(render_schema(resolved, spec));
    }
}

fn render_example(title: &str, media: &Value, schema: &Value, lines: &mut Vec<String>) {
    let Some(example) = truthy_at(media, "example").or_else(|| truthy_at(schema, "example")) else {
        return;
    };
    let style = JsonStyle {
        indent: Some(2),
        ensure_ascii: true,
        ..JsonStyle::default()
    };
    lines.extend([
        format!("**{title}:**"),
        String::new(),
        "```json".to_string(),
        pyfmt::dumps(example, style),
        "```".to_string(),
        String::new(),
    ]);
}

fn render_parameters(spec: &Value, details: &Value, lines: &mut Vec<String>) {
    let Some(parameters) = truthy_at(details, "parameters").and_then(Value::as_array) else {
        return;
    };
    lines.extend([
        "**Parameters:**".to_string(),
        String::new(),
        "| Name | In | Type | Required | Description |".to_string(),
        "|------|-----|------|----------|-------------|".to_string(),
    ]);
    for raw in parameters {
        // An empty resolved object counts as unresolvable.
        let resolved = resolve_param(spec, raw).filter(|p| raw.get("$ref").is_none() || truthy(p));
        let Some(parameter) = resolved else {
            let name = ref_name(ref_of(raw).unwrap_or("?"));
            lines.push(format!(
                "| {} | - | - | - | (unresolvable ref) |",
                md_cell(name)
            ));
            continue;
        };
        let schema = parameter
            .get("schema")
            .unwrap_or_else(|| crate::common::empty_object());
        let kind = schema
            .get("type")
            .or_else(|| parameter.get("type"))
            .map_or_else(String::new, pyfmt::str_of);
        lines.push(format!(
            "| {} | {} | {} | {} | {} |",
            md_cell(&text_at(parameter, "name", "")),
            md_cell(&text_at(parameter, "in", "")),
            md_cell(&kind),
            required_cell(truthy_at(parameter, "required").is_some()),
            md_cell(&description(parameter, schema))
        ));
    }
    lines.push(String::new());
}

fn render_request_body(spec: &Value, details: &Value, lines: &mut Vec<String>) {
    let Some(body) = truthy_at(details, "requestBody") else {
        return;
    };
    for (content_type, media) in entries(deref_object(spec, body).get("content")) {
        let schema = media
            .get("schema")
            .unwrap_or_else(|| crate::common::empty_object());
        match ref_of(schema).filter(|p| !p.is_empty()) {
            Some(pointer) => {
                let name = ref_name(pointer);
                lines.push(format!("**Request Body:** `{content_type}` - {name}"));
                lines.push(String::new());
                render_resolved(pointer, spec, lines);
            }
            None if truthy(schema) => {
                lines.push(format!("**Request Body:** `{content_type}`"));
                lines.push(String::new());
                lines.extend(render_schema(schema, spec));
            }
            None => {}
        }
        render_example("Request Example", media, schema, lines);
    }
}

fn render_success_schema(spec: &Value, schema: &Value, lines: &mut Vec<String>) {
    if let Some(pointer) = ref_of(schema) {
        render_resolved(pointer, spec, lines);
    } else if schema.get("type").and_then(Value::as_str) == Some("array")
        && let Some(items) = schema.get("items")
    {
        match ref_of(items) {
            Some(pointer) => {
                lines.push(format!("*Array of {}:*", ref_name(pointer)));
                lines.push(String::new());
                render_resolved(pointer, spec, lines);
            }
            None => lines.extend(render_schema(schema, spec)),
        }
    }
}

fn render_responses(spec: &Value, details: &Value, lines: &mut Vec<String>) {
    let responses = sorted_entries(details.get("responses"));
    if responses.is_empty() {
        return;
    }
    lines.push("**Responses:**".to_string());
    lines.push(String::new());
    for (code, response) in responses {
        let response = deref_object(spec, response);
        let text = text_at(response, "description", "").replace('\n', " ");
        lines.push(format!("**{code}** - {text}"));
        lines.push(String::new());
        for (_, media) in entries(response.get("content")) {
            let schema = media
                .get("schema")
                .unwrap_or_else(|| crate::common::empty_object());
            if truthy(schema) && (code.starts_with('2') || code == "102") {
                render_success_schema(spec, schema, lines);
            }
            render_example("Response Example", media, schema, lines);
        }
    }
}

/// Convert one OpenAPI spec to Markdown.
pub fn spec_to_markdown(label: &str, spec: &Value) -> String {
    let mut lines = vec![format!("## {label}"), String::new()];

    if let Some(info) = spec.get("info")
        && let Some(text) = truthy_at(info, "description")
    {
        lines.push(pyfmt::str_of(text).trim().to_string());
        lines.push(String::new());
    }

    let paths = sorted_entries(spec.get("paths"));
    if paths.is_empty() {
        lines.push("*No endpoints defined.*".to_string());
        lines.push(String::new());
        return lines.join("\n");
    }

    for (path, item) in paths {
        for (method, details) in sorted_entries(Some(item)) {
            if !is_http_method(method) || !details.is_object() {
                continue;
            }
            lines.push(format!("### `{}` {path}", method.to_uppercase()));
            lines.push(String::new());
            let summary = truthy_at(details, "summary");
            if let Some(summary) = summary {
                lines.push(pyfmt::str_of(summary));
                lines.push(String::new());
            }
            if let Some(text) = truthy_at(details, "description")
                && details.get("summary").and_then(Value::as_str) != text.as_str()
            {
                lines.push(pyfmt::str_of(text).trim().to_string());
                lines.push(String::new());
            }
            render_parameters(spec, details, &mut lines);
            render_request_body(spec, details, &mut lines);
            render_responses(spec, details, &mut lines);
        }
    }

    let schemas = sorted_entries(spec.get("components").and_then(|c| c.get("schemas")));
    if !schemas.is_empty() {
        lines.extend(["---", "", "### Schemas", ""].map(String::from));
        for (name, schema) in schemas {
            lines.push(format!("#### {name}"));
            lines.push(String::new());
            if let Some(text) = truthy_at(schema, "description") {
                lines.push(pyfmt::str_of(text).trim().to_string());
                lines.push(String::new());
            }
            lines.extend(render_schema(schema, spec));
        }
    }

    lines.join("\n")
}

/// Build the combined documentation.
pub fn build_markdown(meta: &Meta, specs: &[(String, &Value)]) -> String {
    let mut lines = vec!["# Mambu API Documentation".to_string(), String::new()];
    lines.extend(meta.header_lines());
    lines.push(String::new());

    lines.push("## Table of Contents".to_string());
    lines.push(String::new());
    let mut seen = HashMap::new();
    for (label, _) in specs {
        let anchor = github_anchor(label, &mut seen);
        lines.push(format!("- [{label}](#{anchor})"));
    }
    lines.push(String::new());

    for (label, spec) in specs {
        lines.push(spec_to_markdown(label, spec));
        lines.push(String::new());
    }
    lines.join("\n")
}

/// Write one file per resource plus `index.md`, returning the directory.
pub fn write_split_markdown(
    meta: &Meta,
    specs: &[(String, &Value)],
    output_dir: &Path,
    timestamp: &str,
) -> std::io::Result<PathBuf> {
    let split_dir = output_dir.join(format!("mambu_api_docs_{timestamp}_split"));
    std::fs::create_dir_all(&split_dir)?;

    let mut index = vec![
        "# Mambu API Documentation - Index".to_string(),
        String::new(),
    ];
    index.extend(meta.header_lines());
    index.extend(["", "## Resources", ""].map(String::from));

    let mut seen = HashMap::new();
    for (label, spec) in specs {
        let slug = slugify_filename(label, &mut seen);
        let mut content = spec_to_markdown(label, spec);
        content.push('\n');
        std::fs::write(split_dir.join(format!("{slug}.md")), content)?;
        index.push(format!("- [{label}]({slug}.md)"));
    }
    index.push(String::new());
    std::fs::write(split_dir.join("index.md"), index.join("\n"))?;
    Ok(split_dir)
}
