//! End-to-end tests of the `mambu-api-tools` binary, including the checks the
//! Python compatibility shim had. None of them touch the network.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::{envelope, resource};
use mambu_api_tools::common::parse_auth;
use mambu_api_tools::fetch::{count_endpoints, derive_openapi_path};
use serde_json::{Value, json};
use tempfile::TempDir;

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mambu-api-tools"))
        .args(args)
        .env_remove("MAMBU_AUTH")
        .output()
        .expect("binary runs")
}

fn code(args: &[&str]) -> i32 {
    run(args).status.code().expect("exit code")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8")
}

fn write(dir: &Path, name: &str, content: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, content).expect("write fixture");
    path.to_str().expect("utf-8 path").to_string()
}

fn snapshot(dir: &Path, name: &str, paths: Value) -> String {
    let env = envelope(vec![resource("Clients", paths)]);
    write(dir, name, &env.to_string())
}

fn old_and_new(dir: &Path) -> (String, String) {
    let get = json!({"summary": "op"});
    (
        snapshot(dir, "old.json", json!({"/clients": {"get": get}})),
        snapshot(
            dir,
            "new.json",
            json!({"/clients": {"get": get, "post": get}}),
        ),
    )
}

#[test]
fn test_cli_exit_code_changes() {
    let dir = TempDir::new().unwrap();
    let (old, new) = old_and_new(dir.path());
    assert_eq!(code(&["diff", &old, &new, "--exit-code"]), 1);
}

#[test]
fn test_cli_exit_code_no_changes() {
    let dir = TempDir::new().unwrap();
    let (old, _) = old_and_new(dir.path());
    assert_eq!(code(&["diff", &old, &old, "--exit-code"]), 0);
}

#[test]
fn test_cli_no_exit_code_flag_always_zero() {
    let dir = TempDir::new().unwrap();
    let (old, new) = old_and_new(dir.path());
    let output = run(&["diff", &old, &new]);
    assert_eq!(output.status.code(), Some(0));
    assert!(stdout(&output).contains("Added: `POST /clients`"));
}

#[test]
fn test_cli_malformed_input_exits_2() {
    let dir = TempDir::new().unwrap();
    let bad = write(dir.path(), "bad.json", "{not json");
    let shapeless = write(dir.path(), "shapeless.json", r#"{"resources": [1]}"#);
    let (good, _) = old_and_new(dir.path());
    for input in [&bad, &shapeless] {
        assert_eq!(code(&["diff", input, &good, "--exit-code"]), 2);
        assert_eq!(code(&["scorecard", input]), 2);
    }
    assert_eq!(code(&["diff", "/nonexistent.json", &good]), 2);
}

#[test]
fn test_output_file_gets_report_and_newline() {
    let dir = TempDir::new().unwrap();
    let (old, new) = old_and_new(dir.path());
    let report = dir.path().join("report.md");
    let report = report.to_str().unwrap();
    for args in [vec!["diff", &old, &new], vec!["scorecard", &new]] {
        let printed = stdout(&run(&args));
        let mut to_file = args.clone();
        to_file.extend(["--output", report]);
        assert_eq!(code(&to_file), 0);
        assert_eq!(std::fs::read_to_string(report).unwrap(), printed);
    }
}

#[test]
fn test_shim_help_exits_zero() {
    let output = run(&["fetch", "--help"]);
    assert_eq!(output.status.code(), Some(0));
    let help = stdout(&output);
    for flag in [
        "--tenant",
        "--auth",
        "--output-dir",
        "--no-streaming",
        "--workers",
        "--pretty-json",
        "--resources",
        "--list-resources",
        "--split-md",
        "--from-json",
    ] {
        assert!(help.contains(flag), "{flag}");
    }
    assert!(help.contains("demotenant.dev.mambucloud.com"));
    assert!(!help.contains("--include-streaming"));
}

#[test]
fn test_shim_imports_derive_openapi_path() {
    assert_eq!(
        derive_openapi_path("json/clients_v2_swagger.json").as_deref(),
        Some("openapi/resources/clients/v2")
    );
}

#[test]
fn test_shim_imports_count_endpoints() {
    let spec = json!({"paths": {"/x": {"get": {}, "post": {}}}});
    assert_eq!(count_endpoints(&spec), 2);
}

#[test]
fn test_shim_imports_parse_auth() {
    assert_eq!(parse_auth("u:p"), Ok(("u".to_string(), "p".to_string())));
}

#[test]
fn test_usage_errors() {
    assert_eq!(code(&[]), 1);
    assert_eq!(code(&["--help"]), 0);
    assert_eq!(code(&["nonsense"]), 2);
    assert_eq!(code(&["diff", "only-one.json"]), 2);
    assert_eq!(code(&["fetch", "--workers", "many"]), 2);
    let exclusive = ["fetch", "--from-json", "x.json", "--list-resources"];
    assert_eq!(code(&exclusive), 1);
}

#[test]
fn test_malformed_mambu_auth_fails_before_any_request() {
    let dir = TempDir::new().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_mambu-api-tools"))
        .args(["fetch", "--output-dir", dir.path().to_str().unwrap()])
        .env("MAMBU_AUTH", "secretwithoutcolon")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("user:password format"));
    assert!(!log.contains("secretwithoutcolon"));
}

fn names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn file_with(dir: &Path, prefix: &str, suffix: &str) -> PathBuf {
    let name = names(dir)
        .into_iter()
        .find(|n| n.starts_with(prefix) && n.ends_with(suffix))
        .unwrap_or_else(|| panic!("no {prefix}*{suffix}"));
    dir.join(name)
}

#[test]
fn test_from_json_replay_writes_documents() {
    let dir = TempDir::new().unwrap();
    let (old, _) = old_and_new(dir.path());
    let out = dir.path().join("out");
    let args = [
        "fetch",
        "--from-json",
        &old,
        "--output-dir",
        out.to_str().unwrap(),
        "--split-md",
        "--pretty-json",
        "--include-streaming",
    ];
    assert_eq!(code(&args), 0);

    let merged = std::fs::read_to_string(file_with(&out, "mambu_openapi_", ".json")).unwrap();
    assert!(merged.starts_with("{\n  \"openapi\": \"3.0.3\","));
    let markdown = std::fs::read_to_string(file_with(&out, "mambu_api_docs_", ".md")).unwrap();
    assert!(markdown.contains("- [Clients](#clients)"));
    let split = file_with(&out, "mambu_api_docs_", "_split");
    assert!(split.join("index.md").exists());
    assert!(split.join("clients.md").exists());
    assert!(out.join("mambu_openapi_fetcher.log").exists());
    // The snapshot itself is not rewritten.
    let rewritten = names(&out)
        .iter()
        .any(|n| n.starts_with("mambu_api_docs_") && n.ends_with(".json"));
    assert!(!rewritten);
}

#[test]
fn test_from_json_with_unusable_input_exits_1() {
    let dir = TempDir::new().unwrap();
    let bad = write(dir.path(), "bad.json", r#"{"resources": {}}"#);
    let out = dir.path().to_str().unwrap();
    let args = ["fetch", "--from-json", &bad, "--output-dir", out];
    assert_eq!(code(&args), 1);
}
