//! Tests for fetching, loading, normalization and Markdown rendering.
//! No network calls.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use mambu_api_tools::common::{github_anchor, md_cell, parse_auth, resolve_ref, slugify_filename};
use mambu_api_tools::fetch::{
    LoadError, count_endpoints, derive_openapi_path, fetch_all_specs, fetch_resource_index,
    filter_resources, load_saved_output, strip_swagger_artifacts,
};
use mambu_api_tools::http::{HttpClient, Response};
use mambu_api_tools::pyfmt;
use mambu_api_tools::render::{Meta, build_markdown, schema_to_markdown, spec_to_markdown};
use serde_json::{Value, json};
use tempfile::TempDir;

// derive_openapi_path

fn derived(path: &str) -> Option<String> {
    derive_openapi_path(path)
}

#[test]
fn test_derive_openapi_path_v2() {
    assert_eq!(
        derived("json/clients_v2_swagger.json").as_deref(),
        Some("openapi/resources/clients/v2")
    );
}

#[test]
fn test_derive_openapi_path_v1() {
    assert_eq!(
        derived("json/loans_v1_swagger.json").as_deref(),
        Some("openapi/resources/loans/v1")
    );
}

#[test]
fn test_derive_openapi_path_nonmatching_returns_none() {
    assert_eq!(derived("swagger/something_else.json"), None);
}

#[test]
fn test_derive_openapi_path_empty_returns_none() {
    assert_eq!(derived(""), None);
}

#[test]
fn test_derive_openapi_path_no_version_returns_none() {
    assert_eq!(derived("json/clients_swagger.json"), None);
}

#[test]
fn test_derive_openapi_path_new_style_unchanged() {
    let path = "openapi/resources/clients/v2";
    assert_eq!(derived(path).as_deref(), Some(path));
}

#[test]
fn test_derive_openapi_path_new_style_garbage_returns_none() {
    assert_eq!(derived("openapi/resources/clients/v2/extra"), None);
    assert_eq!(derived("openapi/resources/clients/vX"), None);
    assert_eq!(derived("garbage"), None);
}

// fetch_resource_index

struct FakeClient {
    body: String,
    urls: Mutex<Vec<String>>,
}

impl FakeClient {
    fn new(data: &Value) -> Self {
        Self {
            body: data.to_string(),
            urls: Mutex::default(),
        }
    }
}

impl HttpClient for FakeClient {
    fn get(&self, url: &str) -> Result<Response, String> {
        self.urls.lock().unwrap().push(url.to_string());
        Ok(Response {
            status: 200,
            body: self.body.clone(),
        })
    }
}

fn index(data: Value) -> Vec<Value> {
    fetch_resource_index(&FakeClient::new(&data), "https://t.mambu.com").unwrap()
}

fn new_entry() -> Value {
    json!({
        "label": "Clients",
        "hashValue": "Clients",
        "index": 0,
        "resourcePaths": [{"version": "v2", "jsonPath": "openapi/resources/clients/v2"}],
    })
}

#[test]
fn test_fetch_resource_index_requests_openapi_url() {
    let client = FakeClient::new(&json!([new_entry()]));
    fetch_resource_index(&client, "https://t.mambu.com").unwrap();
    assert_eq!(
        *client.urls.lock().unwrap(),
        ["https://t.mambu.com/api/openapi/resources"]
    );
}

#[test]
fn test_fetch_resource_index_promotes_resource_paths_json_path() {
    let out = index(json!([new_entry()]));
    assert_eq!(out[0]["jsonPath"], "openapi/resources/clients/v2");
    assert_eq!(out[0]["label"], "Clients");
}

#[test]
fn test_fetch_resource_index_top_level_json_path_wins() {
    let mut entry = new_entry();
    entry["jsonPath"] = json!("json/clients_v2_swagger.json");
    let out = index(json!([entry]));
    assert_eq!(out[0]["jsonPath"], "json/clients_v2_swagger.json");
}

#[test]
fn test_fetch_resource_index_entry_with_neither_unchanged() {
    let entry = json!({"label": "Odd", "hashValue": "Odd"});
    assert_eq!(index(json!([entry])), [entry]);
}

#[test]
fn test_fetch_resource_index_dict_with_items_shape() {
    let out = index(json!({"items": [new_entry()]}));
    assert_eq!(out[0]["jsonPath"], "openapi/resources/clients/v2");
}

#[test]
fn test_fetch_resource_index_does_not_mutate_input() {
    let data = json!([new_entry()]);
    index(data.clone());
    assert!(data[0].get("jsonPath").is_none());
}

#[test]
fn test_fetch_resource_index_rejects_unknown_shapes() {
    let fail = |data: Value| {
        fetch_resource_index(&FakeClient::new(&data), "https://t.mambu.com").unwrap_err()
    };
    assert!(fail(json!({"other": 1})).contains("Keys: ['other']"));
    assert!(fail(json!("text")).contains("expected list, got str"));
}

#[test]
fn test_fetch_all_specs_keeps_order_and_counts_failures() {
    let client = FakeClient::new(&json!({"openapi": "3.0.3", "paths": {"/a": {"get": {}}}}));
    let resources: Vec<Value> = (0..20)
        .map(
            |i| json!({"label": format!("R{i}"), "jsonPath": format!("json/r{i}_v2_swagger.json")}),
        )
        .chain([json!({"label": "No path"})])
        .collect();
    let fetched = fetch_all_specs(&client, &resources, "https://t", 4).unwrap();
    assert_eq!(fetched.failures, 1);
    assert_eq!(fetched.total_endpoints, 20);
    let labels: Vec<&str> = fetched
        .specs
        .iter()
        .map(|s| s["label"].as_str().unwrap())
        .collect();
    let expected: Vec<String> = (0..20).map(|i| format!("R{i}")).collect();
    assert_eq!(labels, expected);
    assert_eq!(client.urls.lock().unwrap().len(), 20);
}

// resolve_ref

fn simple_spec() -> Value {
    json!({"components": {"schemas": {
        "Client": {"type": "object", "properties": {"id": {"type": "string"}}},
    }}})
}

#[test]
fn test_resolve_ref_simple() {
    assert_eq!(
        resolve_ref(&simple_spec(), "#/components/schemas/Client"),
        Some(&json!({"type": "object", "properties": {"id": {"type": "string"}}}))
    );
}

#[test]
fn test_resolve_ref_missing_target_returns_none() {
    let spec = simple_spec();
    assert_eq!(
        resolve_ref(&spec, "#/components/schemas/NoSuchSchema"),
        None
    );
}

#[test]
fn test_resolve_ref_non_dict_traversal_returns_none() {
    let spec = json!({"info": "just a string"});
    assert_eq!(resolve_ref(&spec, "#/info/title"), None);
}

#[test]
fn test_resolve_ref_no_hash_prefix_returns_none() {
    assert_eq!(resolve_ref(&json!({}), "components/schemas/Foo"), None);
}

#[test]
fn test_resolve_ref_empty_returns_none() {
    assert_eq!(resolve_ref(&json!({}), ""), None);
}

#[test]
fn test_resolve_ref_escaped_tilde1() {
    let spec = json!({"paths": {"/foo/bar": {"type": "path-object"}}});
    assert_eq!(
        resolve_ref(&spec, "#/paths/~1foo~1bar"),
        Some(&json!({"type": "path-object"}))
    );
}

#[test]
fn test_resolve_ref_escaped_tilde0() {
    let spec = json!({"keys": {"a~b": "value"}});
    assert_eq!(resolve_ref(&spec, "#/keys/a~0b"), Some(&json!("value")));
}

fn list_spec() -> Value {
    json!({"items": [{"name": "first"}, {"name": "second"}]})
}

#[test]
fn test_resolve_ref_through_list_index() {
    assert_eq!(
        resolve_ref(&list_spec(), "#/items/1"),
        Some(&json!({"name": "second"}))
    );
}

#[test]
fn test_resolve_ref_list_index_out_of_range_returns_none() {
    assert_eq!(resolve_ref(&list_spec(), "#/items/99"), None);
}

#[test]
fn test_resolve_ref_list_non_integer_index_returns_none() {
    assert_eq!(resolve_ref(&list_spec(), "#/items/notanint"), None);
}

// count_endpoints

#[test]
fn test_count_endpoints_normal() {
    let spec = json!({"paths": {
        "/clients": {"get": {}, "post": {}},
        "/clients/{id}": {"get": {}, "delete": {}},
    }});
    assert_eq!(count_endpoints(&spec), 4);
}

#[test]
fn test_count_endpoints_path_level_parameters_key_ignored() {
    let spec = json!({"paths": {"/clients": {"parameters": [{"name": "X-Tenant"}], "get": {}}}});
    assert_eq!(count_endpoints(&spec), 1);
}

#[test]
fn test_count_endpoints_malformed_non_dict_methods_skipped() {
    let spec = json!({"paths": {"/clients": "not-a-dict", "/loans": {"get": {}}}});
    assert_eq!(count_endpoints(&spec), 1);
}

#[test]
fn test_count_endpoints_non_dict_method_value_skipped() {
    let spec = json!({"paths": {"/clients": {"get": "not-a-dict", "post": {}}}});
    assert_eq!(count_endpoints(&spec), 1);
}

#[test]
fn test_count_endpoints_no_paths() {
    assert_eq!(count_endpoints(&json!({})), 0);
}

// schema_to_markdown

fn lines_of(schema: &Value, spec: &Value, seen: &[&str]) -> Vec<String> {
    let seen: HashSet<String> = seen.iter().map(|s| s.to_string()).collect();
    schema_to_markdown(schema, spec, 0, &seen)
}

fn render(schema: &Value, spec: &Value) -> String {
    lines_of(schema, spec, &[]).join("\n")
}

fn row<'a>(lines: &'a [String], name: &str) -> &'a str {
    let start = format!("| {name} |");
    lines
        .iter()
        .find(|l| l.starts_with(&start))
        .unwrap_or_else(|| panic!("no row for {name}"))
}

fn address_spec() -> Value {
    json!({"components": {"schemas": {"Address": {
        "type": "object",
        "properties": {
            "city": {"type": "string", "description": "City name"},
            "zip": {"type": "string"},
        },
        "required": ["city"],
    }}}})
}

#[test]
fn test_schema_to_markdown_property_table() {
    let spec = address_spec();
    let md = render(&spec["components"]["schemas"]["Address"], &spec);
    assert!(md.contains("| Property |"));
    assert!(md.contains("city"));
    assert!(md.contains("zip"));
}

#[test]
fn test_schema_to_markdown_required_flag() {
    let spec = address_spec();
    let lines = lines_of(&spec["components"]["schemas"]["Address"], &spec, &[]);
    assert!(row(&lines, "city").contains("Yes"));
    assert!(row(&lines, "zip").contains("No"));
}

#[test]
fn test_schema_to_markdown_enum_in_description() {
    let schema = json!({"type": "object", "properties": {
        "status": {"type": "string", "enum": ["ACTIVE", "INACTIVE"]},
    }});
    assert!(render(&schema, &json!({})).contains("Enum: ACTIVE, INACTIVE"));
}

#[test]
fn test_schema_to_markdown_example_in_description() {
    let schema = json!({"type": "object", "properties": {
        "code": {"type": "string", "example": "ABC123"},
    }});
    assert!(render(&schema, &json!({})).contains("Example: `ABC123`"));
}

#[test]
fn test_schema_to_markdown_circular_ref() {
    let spec = json!({"components": {"schemas": {
        "Node": {"type": "object", "properties": {"name": {"type": "string"}}},
    }}});
    let schema = json!({"$ref": "#/components/schemas/Node"});
    let md = lines_of(&schema, &spec, &["Node"]).join("\n");
    assert!(md.contains("circular reference"));
}

#[test]
fn test_schema_to_markdown_array_of_ref() {
    let spec = json!({"components": {"schemas": {
        "Item": {"type": "object", "properties": {"name": {"type": "string"}}},
    }}});
    let schema = json!({"type": "array", "items": {"$ref": "#/components/schemas/Item"}});
    let md = render(&schema, &spec);
    assert!(md.contains("Array of:"));
    assert!(md.contains("name"));
}

// parse_auth

#[test]
fn test_parse_auth_valid() {
    let expected = ("user".to_string(), "password".to_string());
    assert_eq!(parse_auth("user:password"), Ok(expected));
}

#[test]
fn test_parse_auth_password_contains_colon() {
    let expected = ("user".to_string(), "pass:word".to_string());
    assert_eq!(parse_auth("user:pass:word"), Ok(expected));
}

#[test]
fn test_parse_auth_missing_colon_raises() {
    let error = parse_auth("useronly").unwrap_err();
    assert!(error.contains("user:password"));
}

// github_anchor

fn anchors(labels: &[&str]) -> Vec<String> {
    let mut seen = HashMap::new();
    labels.iter().map(|l| github_anchor(l, &mut seen)).collect()
}

#[test]
fn test_github_anchor_basic() {
    assert_eq!(anchors(&["Clients"]), ["clients"]);
}

#[test]
fn test_github_anchor_spaces_to_hyphens() {
    assert_eq!(anchors(&["Loan Accounts"]), ["loan-accounts"]);
}

#[test]
fn test_github_anchor_special_chars_stripped() {
    let slug = &anchors(&["GET /clients/{id} (v2)"])[0];
    assert!(!slug.contains(['(', ')', '/']));
}

#[test]
fn test_github_anchor_dedupe_first_repeat() {
    assert_eq!(anchors(&["Clients", "Clients"])[1], "clients-1");
}

#[test]
fn test_github_anchor_dedupe_second_repeat() {
    assert_eq!(anchors(&["Clients", "Clients", "Clients"])[2], "clients-2");
}

#[test]
fn test_github_anchor_independent_labels() {
    assert_eq!(anchors(&["Clients", "Loans"]), ["clients", "loans"]);
}

#[test]
fn test_build_markdown_toc_anchors_match_headings() {
    let spec = json!({"paths": {}});
    let specs: Vec<(String, &Value)> = ["Clients", "Loan/Accounts", "Clients", "Events (v2)"]
        .into_iter()
        .map(|label| (label.to_string(), &spec))
        .collect();
    let meta = Meta {
        timestamp: "2024-01-01T00:00:00Z".to_string(),
        tenant: "test.mambu.com".to_string(),
        resources_total: specs.len(),
        endpoints_total: 0,
    };
    let md = build_markdown(&meta, &specs);

    let toc: HashSet<String> = md
        .lines()
        .filter(|l| l.starts_with("- ["))
        .filter_map(|l| l.split("](#").nth(1))
        .map(|a| a.trim_end_matches(')').to_string())
        .collect();
    let mut seen = HashMap::new();
    let headings: HashSet<String> = md
        .lines()
        .filter_map(|l| l.strip_prefix("## "))
        .filter(|l| *l != "Table of Contents")
        .map(|l| github_anchor(l, &mut seen))
        .collect();
    assert_eq!(toc.len(), 4);
    assert!(toc.is_subset(&headings), "{toc:?} vs {headings:?}");
}

// md_cell

#[test]
fn test_md_cell_plain_string() {
    assert_eq!(md_cell("hello"), "hello");
}

#[test]
fn test_md_cell_pipe_escaped() {
    assert_eq!(md_cell("a|b"), "a\\|b");
}

#[test]
fn test_md_cell_newline_replaced() {
    assert_eq!(md_cell("line1\nline2"), "line1 line2");
}

#[test]
fn test_md_cell_multiple_pipes() {
    assert_eq!(md_cell("a|b|c"), "a\\|b\\|c");
}

#[test]
fn test_md_cell_non_string_coerced() {
    let cell = |v: Value| md_cell(&pyfmt::str_of(&v));
    assert_eq!(cell(json!(42)), "42");
    assert_eq!(cell(json!(null)), "None");
    assert_eq!(cell(json!(2.25)), "2.25");
}

#[test]
fn test_md_cell_pipe_and_newline_combined() {
    assert_eq!(md_cell("a|b\nc|d"), "a\\|b c\\|d");
}

// slugify_filename

fn slugs(labels: &[&str]) -> Vec<String> {
    let mut seen = HashMap::new();
    labels
        .iter()
        .map(|l| slugify_filename(l, &mut seen))
        .collect()
}

#[test]
fn test_slugify_filename_basic() {
    assert_eq!(slugs(&["Clients"]), ["clients"]);
}

#[test]
fn test_slugify_filename_spaces_to_hyphens() {
    assert_eq!(slugs(&["Loan Accounts"]), ["loan-accounts"]);
}

#[test]
fn test_slugify_filename_special_chars_to_hyphens() {
    assert!(!slugs(&["GET /clients/{id}"])[0].contains(['/', '{', '}']));
}

#[test]
fn test_slugify_filename_punctuation_only_becomes_resource() {
    assert_eq!(slugs(&["!@#$%"]), ["resource"]);
}

#[test]
fn test_slugify_filename_dedup_collision() {
    assert_eq!(slugs(&["Foo Bar", "Foo-Bar"]), ["foo-bar", "foo-bar-1"]);
}

#[test]
fn test_slugify_filename_dedup_three() {
    assert_eq!(
        slugs(&["Clients", "Clients", "Clients"]),
        ["clients", "clients-1", "clients-2"]
    );
}

#[test]
fn test_slugify_filename_numeric_label() {
    assert_eq!(slugs(&["API v2"]), ["api-v2"]);
}

// allOf

fn allof_spec() -> Value {
    json!({"components": {"schemas": {
        "Base": {
            "type": "object",
            "properties": {
                "id": {"type": "string", "description": "Unique id"},
                "created": {"type": "string"},
            },
            "required": ["id"],
        },
        "Extended": {
            "allOf": [
                {"$ref": "#/components/schemas/Base"},
                {
                    "type": "object",
                    "properties": {"extra": {"type": "integer", "description": "Extra field"}},
                    "required": ["extra"],
                },
            ],
            "properties": {"local": {"type": "boolean", "description": "Local sibling field"}},
            "required": ["local"],
        },
    }}})
}

fn extended_lines() -> Vec<String> {
    let spec = allof_spec();
    lines_of(&spec["components"]["schemas"]["Extended"], &spec, &[])
}

#[test]
fn test_allof_merge_includes_base_properties() {
    let lines = extended_lines();
    row(&lines, "id");
    row(&lines, "created");
}

#[test]
fn test_allof_merge_includes_allof_sub_properties() {
    row(&extended_lines(), "extra");
}

#[test]
fn test_allof_merge_includes_sibling_properties() {
    row(&extended_lines(), "local");
}

#[test]
fn test_allof_merge_required_union() {
    let lines = extended_lines();
    for name in ["id", "extra", "local"] {
        assert!(row(&lines, name).contains("Yes"), "{name}");
    }
}

#[test]
fn test_allof_no_ref_sub_schemas() {
    let schema = json!({"allOf": [
        {"properties": {"a": {"type": "string"}}, "required": ["a"]},
        {"properties": {"b": {"type": "integer"}}},
    ]});
    let lines = lines_of(&schema, &json!({}), &[]);
    row(&lines, "a");
    row(&lines, "b");
}

fn self_referencing() -> Value {
    json!({"components": {"schemas": {"Self": {"allOf": [
        {"$ref": "#/components/schemas/Self"},
        {"properties": {"name": {"type": "string"}}},
    ]}}}})
}

#[test]
fn test_allof_circular_ref_skipped() {
    let spec = self_referencing();
    let lines = lines_of(&spec["components"]["schemas"]["Self"], &spec, &["Self"]);
    row(&lines, "name");
}

#[test]
fn test_allof_circular_ref_terminates_without_preseeding() {
    let spec = self_referencing();
    let lines = lines_of(&spec["components"]["schemas"]["Self"], &spec, &[]);
    row(&lines, "name");
}

#[test]
fn test_allof_nested_allof_properties_not_dropped() {
    let spec = json!({"components": {"schemas": {
        "Base": {"allOf": [{"properties": {"id": {"type": "string"}}, "required": ["id"]}]},
        "Ext": {"allOf": [
            {"$ref": "#/components/schemas/Base"},
            {"properties": {"name": {"type": "string"}}},
        ]},
    }}});
    let lines = lines_of(&spec["components"]["schemas"]["Ext"], &spec, &[]);
    row(&lines, "name");
    assert!(row(&lines, "id").contains("Yes"));
}

// Response codes. JSON object keys are always strings, so the numeric codes
// arrive as their string form.

#[test]
fn test_spec_to_markdown_integer_response_code_no_crash() {
    let spec = json!({"paths": {"/test": {"get": {
        "summary": "Test endpoint",
        "responses": {"200": {"description": "OK"}, "404": {"description": "Not found"}},
    }}}});
    let md = spec_to_markdown("Test", &spec);
    assert!(md.contains("**200** - OK"));
    assert!(md.contains("**404** - Not found"));
}

#[test]
fn test_spec_to_markdown_integer_200_shows_schema() {
    let spec = json!({
        "components": {"schemas": {
            "MyObj": {"type": "object", "properties": {"field": {"type": "string"}}},
        }},
        "paths": {"/test": {"get": {"responses": {"200": {
            "description": "Success",
            "content": {"application/json": {"schema": {"$ref": "#/components/schemas/MyObj"}}},
        }}}}},
    });
    assert!(spec_to_markdown("Test", &spec).contains("field"));
}

// filter_resources

fn sample_resources() -> Vec<Value> {
    [
        ("Clients", "json/clients_v2_swagger.json"),
        ("Loan Accounts", "json/loanaccounts_v2_swagger.json"),
        ("Deposits", "json/deposits_v1_swagger.json"),
        (
            "Credit Arrangements",
            "json/creditarrangements_v2_swagger.json",
        ),
    ]
    .map(|(label, path)| json!({"label": label, "jsonPath": path}))
    .to_vec()
}

fn matched(filter: &str) -> Vec<String> {
    filter_resources(&sample_resources(), filter)
        .0
        .iter()
        .map(|r| r["label"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn test_filter_resources_single_match() {
    assert_eq!(matched("clients"), ["Clients"]);
}

#[test]
fn test_filter_resources_case_insensitive() {
    assert_eq!(matched("LOAN"), ["Loan Accounts"]);
}

#[test]
fn test_filter_resources_multiple_csv() {
    assert_eq!(matched("clients,deposits"), ["Clients", "Deposits"]);
}

#[test]
fn test_filter_resources_substring_match() {
    assert_eq!(matched("credit"), ["Credit Arrangements"]);
}

#[test]
fn test_filter_resources_no_match_returns_empty() {
    let (found, available) = filter_resources(&sample_resources(), "nonexistent");
    assert!(found.is_empty());
    assert_eq!(available.len(), 4);
}

#[test]
fn test_filter_resources_returns_available_labels() {
    let (_, available) = filter_resources(&sample_resources(), "clients");
    assert!(available.contains(&"Clients".to_string()));
    assert!(available.contains(&"Deposits".to_string()));
}

#[test]
fn test_filter_resources_preserves_order() {
    assert_eq!(matched("loan,clients"), ["Clients", "Loan Accounts"]);
}

// load_saved_output

fn load(content: &str) -> Result<Value, LoadError> {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("saved.json");
    std::fs::write(&path, content).unwrap();
    load_saved_output(&path)
}

fn saved_output() -> String {
    let op = |summary: &str, code: &str| json!({"summary": summary, "responses": {code: {"description": "OK"}}});
    let resource = |label: &str, paths: Value| {
        json!({"label": label, "spec": {
            "openapi": "3.0.0",
            "info": {"title": label, "version": "v1"},
            "paths": paths,
        }})
    };
    let clients = json!({
        "/clients": {"get": op("List clients", "200"), "post": op("Create client", "201")},
        "/clients/{id}": {"get": op("Get client", "200")},
    });
    let deposits = json!({
        "/deposits": {"get": op("List deposits", "200"), "post": op("Create deposit", "201")},
    });
    json!({
        "timestamp": "2026-04-02T15:58:45Z",
        "tenant": "test.mambu.com",
        "resources_total": 2,
        "resources_failed": 0,
        "endpoints_total": 5,
        "resources": [resource("Clients", clients), resource("Deposits", deposits)],
    })
    .to_string()
}

#[test]
fn test_load_saved_output_basic() {
    let data = load(&saved_output()).unwrap();
    assert_eq!(data["resources"].as_array().unwrap().len(), 2);
    assert_eq!(data["tenant"], "test.mambu.com");
}

#[test]
fn test_load_saved_output_recomputes_endpoint_count() {
    let data = load(&saved_output()).unwrap();
    let total: usize = data["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| count_endpoints(&r["spec"]))
        .sum();
    assert_eq!(total, 5);
}

fn load_error(content: &str) -> String {
    load(content).unwrap_err().to_string()
}

#[test]
fn test_load_saved_output_missing_resources_raises() {
    assert!(load_error(r#"{"tenant": "x"}"#).contains("missing 'resources'"));
}

#[test]
fn test_load_saved_output_non_list_resources_raises() {
    assert!(load_error(r#"{"resources": "not-a-list"}"#).contains("must be a list"));
}

#[test]
fn test_load_saved_output_non_object_raises() {
    assert!(load_error("[1, 2, 3]").contains("Expected a JSON object"));
}

#[test]
fn test_load_saved_output_missing_file_raises() {
    let error = load_saved_output(Path::new("/nonexistent/file.json")).unwrap_err();
    assert!(matches!(error, LoadError::Io(_)));
}

#[test]
fn test_load_saved_output_bounds_nesting() {
    let nested = |depth: usize| {
        let (open, close) = ("[".repeat(depth), "]".repeat(depth));
        format!(r#"{{"resources": [], "x": {open}{close}}}"#)
    };
    // Deeper than serde_json's default limit of 128.
    assert!(load(&nested(500)).is_ok());
    assert!(load_error(&nested(100_000)).contains("nested"));
}

mod strip_artifacts {
    use super::*;

    fn stripped(mut node: Value) -> Value {
        strip_swagger_artifacts(&mut node);
        node
    }

    #[test]
    fn test_removes_leaked_keys_and_redundant_types() {
        let node = stripped(json!({"schema": {
            "type": "integer", "format": "int32",
            "exampleSetFlag": false, "specVersion": "V30", "types": ["integer"],
        }}));
        assert_eq!(
            node["schema"],
            json!({"type": "integer", "format": "int32"})
        );
    }

    #[test]
    fn test_promotes_single_types_when_type_absent() {
        let node = stripped(json!({"types": ["string"], "exampleSetFlag": true}));
        assert_eq!(node, json!({"type": "string"}));
    }

    #[test]
    fn test_property_names_never_touched() {
        let node = stripped(json!({"properties": {
            "exampleSetFlag": {"type": "boolean", "specVersion": "V30"},
            "types": {"type": "string"},
        }}));
        assert_eq!(
            node["properties"],
            json!({"exampleSetFlag": {"type": "boolean"}, "types": {"type": "string"}})
        );
    }

    #[test]
    fn test_extensions_wrapper_hoisted() {
        let node = stripped(json!({
            "summary": "Get clients",
            "extensions": {"x-permissions-allowed": {"allowed": ["VIEW"]}},
        }));
        assert_eq!(
            node,
            json!({"summary": "Get clients", "x-permissions-allowed": {"allowed": ["VIEW"]}})
        );
    }

    #[test]
    fn test_non_x_extensions_object_left_alone() {
        let node = json!({"extensions": {"foo": 1}});
        assert_eq!(stripped(node.clone()), node);
    }

    #[test]
    fn test_empty_extensions_wrapper_dropped() {
        let node = stripped(json!({"summary": "s", "extensions": {}}));
        assert_eq!(node, json!({"summary": "s"}));
    }

    #[test]
    fn test_jsonschema_duplicate_and_property_name_echo_stripped() {
        let node = stripped(json!({
            "type": "object",
            "jsonSchema": {"type": "object"},
            "properties": {
                "city": {"name": "city", "type": "string"},
                "label": {"name": "somethingElse", "type": "string"},
            },
        }));
        assert!(node.get("jsonSchema").is_none());
        assert_eq!(node["properties"]["city"], json!({"type": "string"}));
        assert_eq!(node["properties"]["label"]["name"], "somethingElse");
    }

    #[test]
    fn test_duplicate_enum_values_deduped_in_order() {
        let node = stripped(json!({"enum": ["BASIC", "API_KEY", "BASIC", "API_KEY"]}));
        assert_eq!(node, json!({"enum": ["BASIC", "API_KEY"]}));
    }

    #[test]
    fn test_example_payloads_never_mutated() {
        let payload = json!({
            "jsonSchema": {"anything": 1}, "enum": ["A", "A"], "types": ["x"],
            "exampleSetFlag": true, "extensions": {},
        });
        let node = stripped(json!({
            "schema": {"type": "object", "example": payload},
            "examples": {"sample": {"value": payload}},
            "default": payload,
            "x-vendor": payload,
        }));
        assert_eq!(node["schema"]["example"], payload);
        assert_eq!(node["examples"]["sample"]["value"], payload);
        assert_eq!(node["default"], payload);
        assert_eq!(node["x-vendor"], payload);
    }

    #[test]
    fn test_default_response_object_still_normalized() {
        let node = stripped(json!({"responses": {"default": {
            "description": "default response",
            "content": {"application/json": {"exampleSetFlag": false}},
        }}}));
        let media = &node["responses"]["default"]["content"]["application/json"];
        assert_eq!(*media, json!({}));
    }

    #[test]
    fn test_component_schema_name_echo_stripped() {
        let node = stripped(json!({"schemas": {
            "Webhook": {"name": "Webhook", "type": "object"},
            "Other": {"name": "NotMirror", "type": "object"},
        }}));
        assert_eq!(node["schemas"]["Webhook"], json!({"type": "object"}));
        assert_eq!(node["schemas"]["Other"]["name"], "NotMirror");
    }

    /// Removing a key must not reorder the ones that remain.
    #[test]
    fn test_key_order_preserved() {
        let node = stripped(json!({"a": 1, "specVersion": 2, "b": 3, "c": 4}));
        let keys: Vec<&String> = node.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["a", "b", "c"]);
    }
}
