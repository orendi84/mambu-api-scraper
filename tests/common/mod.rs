//! Snapshot builders shared by the integration tests.
#![allow(dead_code)]

use serde_json::{Value, json};

pub fn envelope_at(resources: Vec<Value>, timestamp: &str, tenant: &str) -> Value {
    json!({
        "timestamp": timestamp,
        "tenant": tenant,
        "resources_total": resources.len(),
        "resources_failed": 0,
        "endpoints_total": 0,
        "resources": resources,
    })
}

pub fn envelope(resources: Vec<Value>) -> Value {
    envelope_at(resources, "2026-01-01T00:00:00+00:00", "t.example.com")
}

pub fn resource(label: &str, paths: Value) -> Value {
    let spec = json!({
        "openapi": "3.0.3",
        "info": {"title": label, "version": "1"},
        "paths": paths,
    });
    json!({"label": label, "json_path": "json/x_v2_swagger.json", "endpoints": 0, "spec": spec})
}

pub fn resource_with_schemas(label: &str, paths: Value, schemas: Value) -> Value {
    let mut entry = resource(label, paths);
    entry["spec"]["components"] = json!({"schemas": schemas});
    entry
}
