//! Tests for the merged OpenAPI document builder.

use std::collections::HashSet;

use mambu_api_tools::common::resolve_ref;
use mambu_api_tools::merge::build_merged_spec;
use serde_json::{Value, json};

const TS: &str = "20260101_000000";
const TENANT: &str = "demo.example.com";

fn merge(specs: &[(&str, Value)]) -> Value {
    let specs: Vec<(String, &Value)> = specs
        .iter()
        .map(|(label, spec)| (label.to_string(), spec))
        .collect();
    build_merged_spec(&specs, TENANT, TS)
}

fn ok() -> Value {
    json!({"200": {"description": "ok"}})
}

fn spec(path: &str, schemas: Value) -> Value {
    json!({
        "openapi": "3.0.3",
        "paths": {path: {"get": {"responses": ok()}}},
        "components": {"schemas": schemas},
    })
}

#[test]
fn test_identical_schema_name_is_shared() {
    let common = json!({"Common": {"type": "object", "properties": {"id": {"type": "string"}}}});
    let merged = merge(&[("A", spec("/a", common.clone())), ("B", spec("/b", common))]);
    let schemas = merged["components"]["schemas"].as_object().unwrap();
    assert!(schemas.contains_key("Common"));
    assert_eq!(schemas.len(), 1);
}

#[test]
fn test_conflicting_schema_renamed_and_refs_rewritten() {
    let money = json!({"$ref": "#/components/schemas/Money"});
    let spec_a = spec(
        "/a",
        json!({"Money": {"type": "object", "properties": {"amount": {"type": "number"}}}}),
    );
    let spec_b = json!({
        "openapi": "3.0.3",
        "paths": {"/b": {"post": {
            "parameters": [{"name": "p", "in": "query", "schema": money}],
            "requestBody": {"content": {"application/json": {
                "schema": {"allOf": [money, {"type": "object"}]},
            }}},
            "responses": {"200": {
                "description": "ok",
                "content": {"application/json": {"schema": {"type": "array", "items": money}}},
            }},
        }}},
        "components": {"schemas": {
            "Money": {"type": "object", "properties": {"value": {"type": "integer"}}},
            "Wallet": {"type": "object", "properties": {"balance": money}},
        }},
    });
    let merged = merge(&[("Loan Accounts (v2)", spec_a), ("Billing", spec_b)]);
    let schemas = &merged["components"]["schemas"];
    assert!(schemas.get("Money").is_some());
    assert_eq!(
        schemas["Billing_Money"]["properties"],
        json!({"value": {"type": "integer"}})
    );
    let renamed = "#/components/schemas/Billing_Money";
    let op = &merged["paths"]["/b"]["post"];
    assert_eq!(op["parameters"][0]["schema"]["$ref"], renamed);
    let body = &op["requestBody"]["content"]["application/json"]["schema"];
    assert_eq!(body["allOf"][0]["$ref"], renamed);
    let response = &op["responses"]["200"]["content"]["application/json"]["schema"];
    assert_eq!(response["items"]["$ref"], renamed);
    // Components contributed by the same spec follow the rename too.
    assert_eq!(schemas["Wallet"]["properties"]["balance"]["$ref"], renamed);
}

#[test]
fn test_component_name_with_slash_escaping() {
    let spec_a = spec("/a", json!({"a/b": {"type": "string", "maxLength": 1}}));
    let mut spec_b = spec("/b", json!({"a/b": {"type": "string", "maxLength": 99}}));
    spec_b["paths"]["/b"]["get"]["responses"]["200"]["content"] =
        json!({"application/json": {"schema": {"$ref": "#/components/schemas/a~1b"}}});
    let merged = merge(&[("First", spec_a), ("Second", spec_b)]);
    let schemas = &merged["components"]["schemas"];
    assert!(schemas.get("a/b").is_some());
    assert!(schemas.get("Second_a/b").is_some());
    let response = &merged["paths"]["/b"]["get"]["responses"]["200"];
    assert_eq!(
        response["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Second_a~1b"
    );
}

fn shared_path(summary: &str) -> Value {
    json!({
        "openapi": "3.0.3",
        "paths": {"/shared": {"get": {"summary": summary, "responses": ok()}}},
    })
}

#[test]
fn test_path_collision_first_wins_with_warning() {
    let merged = merge(&[("A", shared_path("from A")), ("B", shared_path("from B"))]);
    assert_eq!(merged["paths"]["/shared"]["get"]["summary"], "from A");
    let warnings = merged["info"]["x-merge-warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains("/shared"));
    assert!(warning.contains('B'));
}

#[test]
fn test_no_collision_no_warnings_key() {
    let merged = merge(&[("A", spec("/a", json!({}))), ("B", spec("/b", json!({})))]);
    assert!(merged["info"].get("x-merge-warnings").is_none());
}

#[test]
fn test_info_and_servers() {
    let merged = merge(&[("Clients", spec("/a", json!({})))]);
    assert_eq!(merged["info"]["title"], "Mambu API (merged)");
    assert_eq!(merged["info"]["version"], TS);
    let description = merged["info"]["description"].as_str().unwrap();
    assert!(description.contains(TENANT));
    assert_eq!(merged["info"]["x-merged-from"], json!(["Clients"]));
    assert_eq!(
        merged["servers"],
        json!([{"url": format!("https://{TENANT}/api")}])
    );
}

fn refs<'a>(node: &'a Value, out: &mut Vec<&'a str>) {
    match node {
        Value::Object(map) => {
            out.extend(map.get("$ref").and_then(Value::as_str));
            map.values().for_each(|v| refs(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| refs(v, out)),
        _ => {}
    }
}

/// The official OpenAPI 3.0 schema, plus the two semantic rules it cannot
/// express: every `$ref` resolves and operationIds are unique.
fn assert_valid_openapi(document: &Value) {
    let schema: Value =
        serde_json::from_str(include_str!("fixtures/openapi-3.0-schema.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(document)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");

    let mut pointers = Vec::new();
    refs(document, &mut pointers);
    for pointer in pointers {
        assert!(resolve_ref(document, pointer).is_some(), "{pointer}");
    }
    let mut ids = HashSet::new();
    for item in document["paths"].as_object().unwrap().values() {
        for operation in item.as_object().unwrap().values() {
            if let Some(id) = operation.get("operationId").and_then(Value::as_str) {
                assert!(ids.insert(id), "duplicate operationId {id}");
            }
        }
    }
}

#[test]
fn test_merged_document_validates() {
    let spec_a = json!({
        "openapi": "3.0.3",
        "info": {"title": "Clients", "version": "1"},
        "paths": {"/clients": {"get": {
            "summary": "List clients",
            "responses": {"200": {
                "description": "A list of clients",
                "content": {"application/json": {"schema": {
                    "type": "array", "items": {"$ref": "#/components/schemas/Client"},
                }}},
            }},
        }}},
        "components": {"schemas": {
            "Client": {"type": "object", "properties": {"id": {"type": "string"}}},
        }},
    });
    let spec_b = json!({
        "openapi": "3.0.3",
        "info": {"title": "Loans", "version": "1"},
        "paths": {"/loans": {"post": {
            "summary": "Create a loan",
            "requestBody": {"content": {"application/json": {
                "schema": {"$ref": "#/components/schemas/Client"},
            }}},
            "responses": {"201": {"description": "Created"}},
        }}},
        // A conflicting Client forces a rename and a ref rewrite.
        "components": {"schemas": {
            "Client": {"type": "object", "properties": {"loanId": {"type": "string"}}},
        }},
    });
    let merged = merge(&[("Clients", spec_a), ("Loans", spec_b)]);
    assert!(
        merged["components"]["schemas"]
            .get("Loans_Client")
            .is_some()
    );
    let body = &merged["paths"]["/loans"]["post"]["requestBody"];
    assert_eq!(
        body["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Loans_Client"
    );
    assert_valid_openapi(&merged);
}

fn with_operation(id: &str, path: &str) -> Value {
    json!({
        "openapi": "3.0.3",
        "info": {"title": "t", "version": "1"},
        "paths": {path: {"get": {"operationId": id, "responses": ok()}}},
    })
}

#[test]
fn test_duplicate_operation_ids_renamed_with_prefix() {
    let merged = merge(&[
        ("Branches", with_operation("getAll", "/branches")),
        ("Centres", with_operation("getAll", "/centres")),
    ]);
    assert_eq!(merged["paths"]["/branches"]["get"]["operationId"], "getAll");
    assert_eq!(
        merged["paths"]["/centres"]["get"]["operationId"],
        "getAll_Centres"
    );
}

#[test]
fn test_link_reference_to_renamed_operation_id_updated() {
    let mut spec_b = with_operation("getAll", "/centres");
    spec_b["paths"]["/centres"]["get"]["responses"]["200"]["links"] =
        json!({"self": {"operationId": "getAll"}});
    let merged = merge(&[
        ("Branches", with_operation("getAll", "/branches")),
        ("Centres", spec_b),
    ]);
    let get = &merged["paths"]["/centres"]["get"];
    assert_eq!(
        get["responses"]["200"]["links"]["self"]["operationId"],
        "getAll_Centres"
    );
    assert_eq!(get["operationId"], "getAll_Centres");
}

#[test]
fn test_unique_operation_ids_untouched() {
    let merged = merge(&[
        ("Branches", with_operation("listBranches", "/branches")),
        ("Centres", with_operation("listCentres", "/centres")),
    ]);
    assert_eq!(
        merged["paths"]["/branches"]["get"]["operationId"],
        "listBranches"
    );
    assert_eq!(
        merged["paths"]["/centres"]["get"]["operationId"],
        "listCentres"
    );
}
