//! Tests for the structural spec diff engine.

mod common;

use common::{envelope, envelope_at, resource, resource_with_schemas};
use mambu_api_tools::diff::{Diff, compute_diff, render_diff};
use serde_json::{Value, json};

fn op() -> Value {
    json!({"summary": "op"})
}

/// An operation with extra members.
fn op_with(extra: Value) -> Value {
    let mut operation = op();
    for (key, value) in extra.as_object().expect("object") {
        operation[key] = value.clone();
    }
    operation
}

fn diff(old: &Value, new: &Value) -> Diff {
    compute_diff(old, new).expect("well-formed snapshots")
}

fn clients(paths: Value) -> Value {
    envelope(vec![resource("Clients", paths)])
}

fn get_with_params(parameters: Value) -> Value {
    clients(json!({"/clients": {"get": op_with(json!({"parameters": parameters}))}}))
}

#[test]
fn test_identical_envelopes_zero_model() {
    let env = clients(json!({"/clients": {"get": op()}}));
    let model = diff(&env, &env);
    assert!(!model.has_changes());
    let md = render_diff(&model);
    assert!(md.contains("No structural changes detected."));
    assert!(md.contains("| Resources | 0 | 0 | 0 |"));
}

#[test]
fn test_endpoint_added() {
    let old = clients(json!({"/clients": {"get": op()}}));
    let new = clients(json!({"/clients": {"get": op(), "post": op()}}));
    let model = diff(&old, &new);
    assert_eq!(model.summary.endpoints_added, 1);
    assert!(model.has_changes());
    assert!(render_diff(&model).contains("Added: `POST /clients`"));
}

#[test]
fn test_endpoint_removed() {
    let old = clients(json!({"/clients": {"get": op(), "delete": op()}}));
    let new = clients(json!({"/clients": {"get": op()}}));
    let model = diff(&old, &new);
    assert_eq!(model.summary.endpoints_removed, 1);
    assert!(render_diff(&model).contains("Removed: `DELETE /clients`"));
}

#[test]
fn test_param_added() {
    let old = get_with_params(json!([]));
    let new = get_with_params(json!([
        {"name": "limit", "in": "query", "schema": {"type": "integer"}},
    ]));
    let model = diff(&old, &new);
    assert_eq!(model.summary.endpoints_changed, 1);
    assert!(render_diff(&model).contains("Parameter added: `limit` (in query)"));
}

#[test]
fn test_param_type_change() {
    let with = |kind: &str| {
        get_with_params(json!([{"name": "limit", "in": "query", "schema": {"type": kind}}]))
    };
    let model = diff(&with("string"), &with("integer"));
    assert_eq!(model.summary.endpoints_changed, 1);
    assert!(render_diff(&model).contains("type: string -> integer"));
}

fn state_enum(values: Value) -> Value {
    get_with_params(json!([
        {"name": "state", "in": "query", "schema": {"type": "string", "enum": values}},
    ]))
}

#[test]
fn test_param_enum_extended() {
    let model = diff(&state_enum(json!(["A"])), &state_enum(json!(["A", "B"])));
    assert_eq!(model.summary.endpoints_changed, 1);
    assert!(render_diff(&model).contains("enum:"));
}

#[test]
fn test_param_enum_order_insensitive() {
    let model = diff(
        &state_enum(json!(["A", "B"])),
        &state_enum(json!(["B", "A"])),
    );
    assert_eq!(model.summary.endpoints_changed, 0);
}

#[test]
fn test_param_required_transition() {
    let with = |required: bool| {
        get_with_params(json!([
            {"name": "id", "in": "query", "required": required, "schema": {"type": "string"}},
        ]))
    };
    let model = diff(&with(false), &with(true));
    assert_eq!(model.summary.endpoints_changed, 1);
    assert!(render_diff(&model).contains("required: False -> True"));
}

#[test]
fn test_request_body_property_added() {
    let with = |properties: Value| {
        let body = json!({"content": {"application/json": {"schema": {"properties": properties}}}});
        clients(json!({"/clients": {"post": op_with(json!({"requestBody": body}))}}))
    };
    let old = with(json!({"a": {"type": "string"}}));
    let new = with(json!({"a": {"type": "string"}, "b": {"type": "integer"}}));
    let model = diff(&old, &new);
    assert_eq!(model.summary.endpoints_changed, 1);
    assert!(render_diff(&model).contains("Request body property added: `b`"));
}

#[test]
fn test_response_code_added() {
    let with = |responses: Value| {
        clients(json!({"/clients": {"get": op_with(json!({"responses": responses}))}}))
    };
    let old = with(json!({"200": {"description": "ok"}}));
    let new = with(json!({"200": {"description": "ok"}, "404": {"description": "nope"}}));
    let model = diff(&old, &new);
    assert_eq!(model.summary.endpoints_changed, 1);
    assert!(render_diff(&model).contains("Response code added: `404`"));
}

fn get_deprecated(deprecated: bool) -> Value {
    clients(json!({"/clients": {"get": op_with(json!({"deprecated": deprecated}))}}))
}

#[test]
fn test_deprecated_transition_added() {
    let model = diff(&get_deprecated(false), &get_deprecated(true));
    assert_eq!(model.summary.deprecations_added, 1);
    assert_eq!(model.summary.deprecations_removed, 0);
    assert!(render_diff(&model).contains("Deprecated: False -> True"));
}

#[test]
fn test_deprecated_transition_removed() {
    let model = diff(&get_deprecated(true), &get_deprecated(false));
    assert_eq!(model.summary.deprecations_removed, 1);
    assert_eq!(model.summary.deprecations_added, 0);
}

fn clients_with_schemas(schemas: Value) -> Value {
    envelope(vec![resource_with_schemas(
        "Clients",
        json!({"/clients": {"get": op()}}),
        schemas,
    )])
}

#[test]
fn test_schema_added() {
    let old = clients_with_schemas(json!({}));
    let new = clients_with_schemas(json!({
        "Client": {"type": "object", "properties": {"id": {"type": "string"}}},
    }));
    let model = diff(&old, &new);
    assert_eq!(model.summary.schemas_added, 1);
    assert!(render_diff(&model).contains("Schema added: `Client`"));
}

#[test]
fn test_schema_changed_property() {
    let old = clients_with_schemas(json!({
        "Client": {"properties": {"id": {"type": "string"}}},
    }));
    let new = clients_with_schemas(json!({
        "Client": {"properties": {"id": {"type": "string"}, "name": {"type": "string"}}},
    }));
    let model = diff(&old, &new);
    assert_eq!(model.summary.schemas_changed, 1);
    let md = render_diff(&model);
    assert!(md.contains("Schema changed: `Client`"));
    assert!(md.contains("Property added: `name`"));
}

#[test]
fn test_resource_added() {
    let old = clients(json!({"/clients": {"get": op()}}));
    let new = envelope(vec![
        resource("Clients", json!({"/clients": {"get": op()}})),
        resource("Loans", json!({"/loans": {"get": op()}})),
    ]);
    let model = diff(&old, &new);
    assert_eq!(model.summary.resources_added, 1);
    assert!(render_diff(&model).contains("Loans"));
}

#[test]
fn test_resource_removed() {
    let old = envelope(vec![
        resource("Clients", json!({"/clients": {"get": op()}})),
        resource("Loans", json!({"/loans": {"get": op()}})),
    ]);
    let new = clients(json!({"/clients": {"get": op()}}));
    assert_eq!(diff(&old, &new).summary.resources_removed, 1);
}

#[test]
fn test_summary_counts_equal_detail_lengths() {
    let old = envelope(vec![
        resource_with_schemas(
            "Clients",
            json!({"/clients": {"get": op_with(json!({"parameters": []})), "delete": op()}}),
            json!({"Old": {"properties": {}}}),
        ),
        resource("Gone", json!({"/gone": {"get": op()}})),
    ]);
    let query = json!([{"name": "q", "in": "query", "schema": {"type": "string"}}]);
    let new = envelope(vec![
        resource_with_schemas(
            "Clients",
            json!({"/clients": {"get": op_with(json!({"parameters": query})), "post": op()}}),
            json!({"New": {"properties": {}}}),
        ),
        resource("Fresh", json!({"/fresh": {"get": op()}})),
    ]);
    let model = diff(&old, &new);
    let s = &model.summary;
    assert_eq!(s.resources_added, model.resources_added.len());
    assert_eq!(s.resources_removed, model.resources_removed.len());
    assert_eq!(s.resources_changed, model.resources_changed.len());

    let mut counted = [0usize; 8];
    for d in &model.resources_changed {
        for (slot, n) in counted.iter_mut().zip([
            d.endpoints.added.len(),
            d.endpoints.removed.len(),
            d.endpoints.changed.len(),
            d.schemas.added.len(),
            d.schemas.removed.len(),
            d.schemas.changed.len(),
            d.deprecations_added,
            d.deprecations_removed,
        ]) {
            *slot += n;
        }
    }
    assert_eq!(
        counted,
        [
            s.endpoints_added,
            s.endpoints_removed,
            s.endpoints_changed,
            s.schemas_added,
            s.schemas_removed,
            s.schemas_changed,
            s.deprecations_added,
            s.deprecations_removed,
        ]
    );
}

#[test]
fn test_golden_render() {
    let query = |kind: &str| {
        op_with(json!({"parameters": [{"name": "limit", "in": "query", "schema": {"type": kind}}]}))
    };
    let at = |resources, timestamp| envelope_at(resources, timestamp, "demo.example.com");
    let old = at(
        vec![
            resource_with_schemas(
                "Clients",
                json!({"/clients": {"get": query("string")}, "/clients/{id}": {"delete": op()}}),
                json!({"Client": {"properties": {"id": {"type": "string"}}}}),
            ),
            resource("Legacy", json!({"/legacy": {"get": op()}})),
        ],
        "2026-01-01T00:00:00+00:00",
    );
    let body = json!({"content": {"application/json": {"schema": {
        "properties": {"name": {"type": "string"}}}}}});
    let new = at(
        vec![
            resource_with_schemas(
                "Clients",
                json!({"/clients": {
                    "get": query("integer"),
                    "post": op_with(json!({"requestBody": body})),
                }}),
                json!({"Client": {"properties": {
                    "id": {"type": "string"}, "name": {"type": "string"}}}}),
            ),
            resource(
                "Loans",
                json!({"/loans": {"get": op_with(json!({"deprecated": true}))}}),
            ),
        ],
        "2026-02-01T00:00:00+00:00",
    );
    assert_eq!(
        render_diff(&diff(&old, &new)),
        include_str!("golden/diff_sample.md")
    );
}

fn one_resource(spec: Value) -> Value {
    json!({
        "timestamp": "t",
        "tenant": "x",
        "resources_total": 1,
        "endpoints_total": 1,
        "resources": [{"label": "Things", "endpoints": 1, "spec": spec}],
    })
}

fn spec_with_paths(paths: Value) -> Value {
    one_resource(json!({
        "openapi": "3.0.3",
        "info": {"title": "t", "version": "1"},
        "paths": paths,
    }))
}

#[test]
fn test_inline_response_schema_change_detected() {
    let with = |kind: &str| {
        spec_with_paths(json!({"/things": {"get": {"responses": {"200": {
            "description": "ok",
            "content": {"application/json": {"schema": {"type": kind}}},
        }}}}}))
    };
    let model = diff(&with("string"), &with("integer"));
    assert_eq!(model.summary.endpoints_changed, 1);
    let changes = &model.resources_changed[0].endpoints.changed[0].changes;
    let schema = changes.response_schema.as_ref().expect("response_schema");
    let old = &schema.old["200 application/json"];
    let new = &schema.new["200 application/json"];
    assert!(old.starts_with("inline:") && new.starts_with("inline:"));
    assert_ne!(old, new);

    let same = diff(&with("string"), &with("string"));
    assert_eq!(same.summary.endpoints_changed, 0);
}

fn id_param(kind: &str) -> Value {
    json!({"name": "id", "in": "path", "required": true, "schema": {"type": kind}})
}

#[test]
fn test_path_level_parameter_change_detected() {
    let with = |kind: &str| {
        spec_with_paths(json!({"/things/{id}": {
            "parameters": [id_param(kind)],
            "get": {"responses": {"200": {"description": "ok"}}},
        }}))
    };
    let model = diff(&with("string"), &with("integer"));
    assert_eq!(model.summary.endpoints_changed, 1);
    let changes = &model.resources_changed[0].endpoints.changed[0].changes;
    assert!(changes.parameters.is_some());

    let same = diff(&with("string"), &with("string"));
    assert_eq!(same.summary.endpoints_changed, 0);
}

#[test]
fn test_operation_level_param_overrides_path_level() {
    // Same (name, in) at both levels: the operation wins, so changing only the
    // path-level copy must not register.
    let with = |kind: &str| {
        spec_with_paths(json!({"/things/{id}": {
            "parameters": [id_param(kind)],
            "get": {
                "parameters": [id_param("string")],
                "responses": {"200": {"description": "ok"}},
            },
        }}))
    };
    let model = diff(&with("string"), &with("integer"));
    assert_eq!(model.summary.endpoints_changed, 0);
}

#[test]
fn test_second_success_response_schema_change_detected() {
    let with = |name: &str| {
        let json_ref = |target: &str| {
            let pointer = format!("#/components/schemas/{target}");
            json!({"application/json": {"schema": {"$ref": pointer}}})
        };
        one_resource(json!({
            "openapi": "3.0.3",
            "info": {"title": "t", "version": "1"},
            "components": {"schemas": {
                "A": {"type": "object", "properties": {"x": {"type": "string"}}},
                "B": {"type": "object", "properties": {"y": {"type": "string"}}},
            }},
            "paths": {"/things": {"post": {"responses": {
                "200": {"description": "ok", "content": json_ref("A")},
                "201": {"description": "created", "content": json_ref(name)},
            }}}},
        }))
    };
    let model = diff(&with("A"), &with("B"));
    assert_eq!(model.summary.endpoints_changed, 1);
    let changes = &model.resources_changed[0].endpoints.changed[0].changes;
    let schema = changes.response_schema.as_ref().expect("response_schema");
    assert_eq!(schema.old["200 application/json"], "A");
    assert_eq!(schema.new["200 application/json"], "A");
    assert_eq!(schema.old["201 application/json"], "A");
    assert_eq!(schema.new["201 application/json"], "B");
}

/// A gate must not read a broken snapshot as "nothing changed".
#[test]
fn test_wrongly_shaped_snapshot_is_an_error() {
    let good = clients(json!({"/clients": {"get": op()}}));
    for bad in [
        json!({"resources": ["not an object"]}),
        envelope(vec![json!({"label": "Clients", "spec": []})]),
        clients(json!([])),
    ] {
        assert!(compute_diff(&bad, &good).is_err(), "{bad}");
    }
}
