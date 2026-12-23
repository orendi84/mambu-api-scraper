//! Tests for the API quality scorecard.

mod common;

use common::{envelope, envelope_at, resource};
use mambu_api_tools::scorecard::{Scorecard, compute_scorecard, render_scorecard};
use serde_json::{Value, json};

fn score(env: &Value) -> Scorecard {
    compute_scorecard(env).expect("well-formed snapshot")
}

fn score_one(label: &str, paths: Value) -> Scorecard {
    score(&envelope(vec![resource(label, paths)]))
}

fn clients_paths(param_description: &str) -> Value {
    json!({"/clients": {
        "get": {
            "summary": "List clients",
            "parameters": [{
                "name": "limit", "in": "query", "description": param_description,
                "schema": {"type": "integer"},
            }],
            "responses": {"200": {
                "description": "ok",
                "content": {"application/json": {
                    "schema": {"type": "object"}, "example": {"a": 1},
                }},
            }},
        },
        "post": {"responses": {"201": {"description": "created"}}},
    }})
}

#[test]
fn test_hand_computed_metrics() {
    let model = score_one("Clients", clients_paths("Max items"));
    let row = &model.rows[0];
    assert_eq!(row.ops_total, 2);
    assert_eq!(row.metrics.pct_described, Some(50.0));
    assert_eq!(row.metrics.pct_2xx_schema, Some(50.0));
    assert_eq!(row.metrics.pct_examples, Some(50.0));
    assert_eq!(row.metrics.pct_params_described, Some(100.0));
    assert_eq!(row.metrics.deprecated_ops, 0);
    assert_eq!(row.metrics.deprecation_hygiene, 100.0);
    // (25*50 + 25*50 + 20*50 + 20*100 + 10*100) / 100
    assert_eq!(row.metrics.composite, 65.0);
    assert_eq!(model.overall.composite, 65.0);
    assert_eq!(model.ops_total, 2);
    assert_eq!(model.resources_total, 1);
}

#[test]
fn test_zero_params_none_and_renormalization() {
    let model = score_one(
        "Ping",
        json!({"/ping": {"get": {
            "summary": "Ping",
            "responses": {"200": {
                "description": "ok",
                "content": {"application/json": {
                    "schema": {"type": "string"}, "example": "pong",
                }},
            }},
        }}}),
    );
    let row = &model.rows[0];
    assert_eq!(row.metrics.pct_params_described, None);
    // The 20 parameter points drop out: 8000 / 80.
    assert_eq!(row.metrics.composite, 100.0);
    assert_eq!(model.overall.pct_params_described, None);
}

fn operation(summary: &str, code: &str) -> Value {
    json!({"summary": summary, "responses": {code: {"description": "ok"}}})
}

#[test]
fn test_crud_detection_full() {
    let model = score_one(
        "Clients",
        json!({
            "/clients": {"get": operation("list", "200"), "post": operation("create", "201")},
            "/clients/{id}": {
                "get": operation("read", "200"),
                "put": operation("update", "200"),
                "delete": operation("delete", "204"),
            },
        }),
    );
    assert_eq!(model.rows[0].crud, "LRCUD");
}

#[test]
fn test_crud_detection_partial() {
    let model = score_one(
        "Clients",
        json!({"/clients": {
            "get": operation("list", "200"), "post": operation("create", "201"),
        }}),
    );
    assert_eq!(model.rows[0].crud, "L-C--");
}

#[test]
fn test_crud_item_get_via_param_tail() {
    let model = score_one(
        "Clients",
        json!({"/clients/{clientId}": {"get": operation("read", "200")}}),
    );
    assert_eq!(model.rows[0].crud, "-R---");
}

#[test]
fn test_deprecation_hygiene() {
    let mut deprecated = operation("a", "200");
    deprecated["deprecated"] = json!(true);
    let model = score_one(
        "R",
        json!({"/a": {"get": deprecated}, "/b": {"get": operation("b", "200")}}),
    );
    assert_eq!(model.rows[0].metrics.deprecation_hygiene, 50.0);
    assert_eq!(model.rows[0].metrics.deprecated_ops, 1);
}

#[test]
fn test_param_ref_resolution() {
    let spec = json!({
        "openapi": "3.0.3",
        "info": {"title": "Clients", "version": "1"},
        "paths": {"/clients": {"get": {
            "summary": "list",
            "parameters": [{"$ref": "#/components/parameters/Limit"}],
            "responses": {"200": {"description": "ok"}},
        }}},
        "components": {"parameters": {
            "Limit": {"name": "limit", "in": "query", "description": "max"},
        }},
    });
    let model = score(&envelope(vec![json!({"label": "Clients", "spec": spec})]));
    assert_eq!(model.rows[0].metrics.pct_params_described, Some(100.0));
}

#[test]
fn test_golden_render() {
    let poor = json!({"/loans/{id}": {
        "delete": {"deprecated": true, "responses": {"204": {"description": "gone"}}},
    }});
    let env = envelope_at(
        vec![
            resource("Clients", clients_paths("Max")),
            resource("Loans", poor),
        ],
        "2026-02-01T00:00:00+00:00",
        "demo.example.com",
    );
    assert_eq!(
        render_scorecard(&score(&env)),
        include_str!("golden/scorecard_sample.md")
    );
}

#[test]
fn test_rounds_half_up() {
    // 1 of 16 described is 6.25, which binary half-even formatting shows as 6.2.
    let mut paths = serde_json::Map::new();
    for i in 0..16 {
        let summary = if i == 0 { "d" } else { "" };
        paths.insert(format!("/p{i}"), json!({"get": {"summary": summary}}));
    }
    let model = score_one("R", Value::Object(paths));
    assert_eq!(model.rows[0].metrics.pct_described, Some(6.3));
}
