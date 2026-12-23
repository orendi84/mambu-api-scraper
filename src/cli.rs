//! Command line interface.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::Utc;
use clap::{ArgAction, Args, CommandFactory as _, Parser, Subcommand};
use serde_json::{Value, json};

use crate::common::{DEFAULT_TENANT, MAX_FAILURE_RATIO, parse_auth, text_at};
use crate::diff::{compute_diff, render_diff};
use crate::fetch::{
    count_endpoints, fetch_all_specs, fetch_resource_index, fetch_streaming_api, filter_resources,
    load_saved_output,
};
use crate::http::UreqClient;
use crate::logging;
use crate::merge::build_merged_spec;
use crate::pyfmt::{self, JsonStyle};
use crate::render::{Meta, build_markdown, write_split_markdown};
use crate::scorecard::{compute_scorecard, render_scorecard};

#[derive(Parser)]
#[command(
    name = "mambu-api-tools",
    about = "Mambu API tools",
    infer_long_args = true,
    args_override_self = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch Mambu API documentation via OpenAPI specs
    Fetch(FetchArgs),
    /// Compare two saved output JSON files and emit a structural changelog
    Diff(DiffArgs),
    /// Generate an API quality scorecard from a saved JSON snapshot
    Scorecard(ScorecardArgs),
}

#[derive(Args)]
struct FetchArgs {
    /// Mambu tenant hostname
    #[arg(long, default_value = DEFAULT_TENANT)]
    tenant: String,
    /// Basic auth as user:password (optional). Prefer MAMBU_AUTH env var to
    /// avoid shell history leakage.
    #[arg(long)]
    auth: Option<String>,
    /// Output directory
    #[arg(long, default_value = ".")]
    output_dir: PathBuf,
    /// Exclude Streaming API (included by default)
    #[arg(long, action = ArgAction::SetTrue)]
    no_streaming: bool,
    /// Deprecated no-op: streaming has always been on by default.
    #[arg(long, hide = true, action = ArgAction::SetTrue)]
    include_streaming: bool,
    /// Number of parallel workers for fetching specs (min: 1)
    #[arg(long, default_value_t = 4, allow_negative_numbers = true)]
    workers: i64,
    /// Write JSON output with indent=2 (default: compact)
    #[arg(long, action = ArgAction::SetTrue)]
    pretty_json: bool,
    /// Comma-separated case-insensitive substring filter against resource
    /// labels (e.g. 'clients,loans')
    #[arg(long)]
    resources: Option<String>,
    /// Fetch the resource index, print each label and jsonPath, then exit
    #[arg(long, action = ArgAction::SetTrue)]
    list_resources: bool,
    /// Also write a split directory with one .md per resource plus an index.md
    #[arg(long, action = ArgAction::SetTrue)]
    split_md: bool,
    /// Skip network fetching; load a previously saved output JSON and
    /// regenerate markdown
    #[arg(long, value_name = "FILE")]
    from_json: Option<String>,
}

#[derive(Args)]
struct DiffArgs {
    /// Path to older JSON output
    old: PathBuf,
    /// Path to newer JSON output
    new: PathBuf,
    /// Write markdown to FILE instead of stdout
    #[arg(long, value_name = "FILE")]
    output: Option<String>,
    /// Exit 1 when any structural change is present, 0 when none (for cron
    /// automation)
    #[arg(long, action = ArgAction::SetTrue)]
    exit_code: bool,
}

#[derive(Args)]
struct ScorecardArgs {
    /// Path to saved JSON output
    snapshot: PathBuf,
    /// Write markdown to FILE instead of stdout
    #[arg(long, value_name = "FILE")]
    output: Option<String>,
}

const SUCCESS: u8 = 0;
const FAILURE: u8 = 1;
/// Unusable input to `diff` or `scorecard`.
const BAD_INPUT: u8 = 2;

/// An error already worded for the log, with its exit code.
struct Failure {
    code: u8,
    message: String,
}

fn failure(message: impl Into<String>) -> Failure {
    Failure {
        code: FAILURE,
        message: message.into(),
    }
}

fn bad_input(message: String) -> Failure {
    Failure {
        code: BAD_INPUT,
        message,
    }
}

/// Parse `args` (including the program name), run, and return the exit code.
pub fn run(args: impl IntoIterator<Item = OsString>) -> u8 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return u8::try_from(e.exit_code()).unwrap_or(BAD_INPUT);
        }
    };
    let outcome = match cli.command {
        Some(Command::Fetch(args)) => run_fetch(&args),
        Some(Command::Diff(args)) => run_diff(&args),
        Some(Command::Scorecard(args)) => run_scorecard(&args),
        None => {
            let _ = Cli::command().print_help();
            Ok(FAILURE)
        }
    };
    outcome.unwrap_or_else(|f| {
        logging::error(&f.message);
        f.code
    })
}

fn print_stdout(text: &str) -> Result<(), Failure> {
    writeln!(std::io::stdout(), "{text}").map_err(|e| failure(format!("Cannot write output: {e}")))
}

/// Write a report to `--output`, or to stdout when it is absent or empty.
fn emit(markdown: &str, output: Option<&str>, what: &str) -> Result<(), Failure> {
    let Some(path) = output.filter(|p| !p.is_empty()) else {
        return print_stdout(markdown);
    };
    write_file(Path::new(path), &format!("{markdown}\n"))?;
    logging::info(&format!("{what} written: {path}"));
    Ok(())
}

fn write_file(path: &Path, content: &str) -> Result<(), Failure> {
    std::fs::write(path, content)
        .map_err(|e| failure(format!("Cannot write {}: {e}", path.display())))
}

fn run_diff(args: &DiffArgs) -> Result<u8, Failure> {
    let load = |path| {
        load_saved_output(path).map_err(|e| bad_input(format!("Failed to load diff inputs: {e}")))
    };
    let (old, new) = (load(&args.old)?, load(&args.new)?);
    let model = compute_diff(&old, &new)
        .map_err(|e| bad_input(format!("Failed to load diff inputs: {e}")))?;
    emit(&render_diff(&model), args.output.as_deref(), "Diff")?;
    Ok(if args.exit_code && model.has_changes() {
        FAILURE
    } else {
        SUCCESS
    })
}

fn run_scorecard(args: &ScorecardArgs) -> Result<u8, Failure> {
    let fail =
        |e: &dyn std::fmt::Display| bad_input(format!("Failed to load scorecard input: {e}"));
    let envelope = load_saved_output(&args.snapshot).map_err(|e| fail(&e))?;
    let model = compute_scorecard(&envelope).map_err(|e| fail(&e))?;
    emit(
        &render_scorecard(&model),
        args.output.as_deref(),
        "Scorecard",
    )?;
    Ok(SUCCESS)
}

/// Where and how one `fetch` run writes its artifacts.
struct Run<'a> {
    args: &'a FetchArgs,
    output_dir: PathBuf,
    timestamp: String,
}

/// `datetime.isoformat()` for the current UTC time.
fn iso_now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
}

fn file_kib(content: &str) -> String {
    format!("{:.0} KB", content.len() as f64 / 1024.0)
}

impl Run<'_> {
    fn json_style(&self) -> JsonStyle {
        JsonStyle {
            indent: self.args.pretty_json.then_some(2),
            ..JsonStyle::default()
        }
    }

    /// Write the combined Markdown, the optional split files and the merged
    /// OpenAPI document. Returns the combined Markdown path.
    fn write_documents(&self, meta: &Meta, specs: &[(String, &Value)]) -> Result<PathBuf, Failure> {
        let markdown = build_markdown(meta, specs);
        let markdown_file = self
            .output_dir
            .join(format!("mambu_api_docs_{}.md", self.timestamp));
        write_file(&markdown_file, &markdown)?;
        logging::info(&format!(
            "Markdown saved: {} ({})",
            markdown_file.display(),
            file_kib(&markdown)
        ));

        if self.args.split_md {
            let split_dir = write_split_markdown(meta, specs, &self.output_dir, &self.timestamp)
                .map_err(|e| failure(format!("Cannot write split markdown: {e}")))?;
            let count = std::fs::read_dir(&split_dir).map_or(0, |entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
                    .count()
            });
            logging::info(&format!(
                "Split markdown written: {} ({count} files)",
                split_dir.display()
            ));
        }

        let merged = build_merged_spec(specs, &meta.tenant, &self.timestamp);
        let merged = pyfmt::dumps(&merged, self.json_style());
        let merged_file = self
            .output_dir
            .join(format!("mambu_openapi_{}.json", self.timestamp));
        write_file(&merged_file, &merged)?;
        logging::info(&format!(
            "Merged OpenAPI saved: {} ({})",
            merged_file.display(),
            file_kib(&merged)
        ));
        Ok(markdown_file)
    }
}

fn run_fetch(args: &FetchArgs) -> Result<u8, Failure> {
    let from_json = args.from_json.as_deref().filter(|s| !s.is_empty());
    if from_json.is_some() && args.list_resources {
        return Err(failure(
            "--from-json and --list-resources are mutually exclusive",
        ));
    }

    // "." stays implicit so that logged paths read `name`, not `./name`.
    let output_dir = match args.output_dir.as_os_str() {
        dir if dir.is_empty() || dir == "." => PathBuf::new(),
        _ => args.output_dir.clone(),
    };
    let directory = if output_dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        &output_dir
    };
    std::fs::create_dir_all(directory)
        .and_then(|()| logging::log_to(&output_dir))
        .map_err(|e| {
            failure(format!(
                "Cannot use output directory {}: {e}",
                directory.display()
            ))
        })?;

    let run = Run {
        args,
        output_dir,
        timestamp: Utc::now().format("%Y%m%d_%H%M%S").to_string(),
    };
    match from_json {
        Some(path) => replay(run, path),
        None => fetch_from_tenant(run),
    }
}

/// Regenerate documents from a saved snapshot without touching the network.
fn replay(run: Run, path: &str) -> Result<u8, Failure> {
    if run.args.tenant != DEFAULT_TENANT {
        logging::info("--tenant is ignored in --from-json mode");
    }
    if run.args.resources.as_deref().is_some_and(|r| !r.is_empty()) {
        logging::info("--resources is ignored in --from-json mode");
    }
    logging::info(&format!("Loading saved output from {path}"));
    let fail = |e: &dyn std::fmt::Display| failure(format!("Failed to load {path}: {e}"));
    let saved = load_saved_output(Path::new(path)).map_err(|e| fail(&e))?;

    let mut specs = Vec::new();
    let mut total_endpoints = 0;
    for entry in saved["resources"].as_array().into_iter().flatten() {
        let spec = match entry.as_object().map(|e| e.get("spec")) {
            Some(None) => crate::common::empty_object(),
            Some(Some(spec)) if spec.is_object() => spec,
            _ => return Err(fail(&"every resource and its spec must be objects")),
        };
        total_endpoints += count_endpoints(spec);
        specs.push((text_at(entry, "label", "Unknown"), spec));
    }

    let meta = Meta {
        timestamp: iso_now(),
        tenant: text_at(&saved, "tenant", "(from-json)"),
        resources_total: specs.len(),
        endpoints_total: total_endpoints,
    };
    // The snapshot itself is not rewritten: it would only duplicate the input.
    let markdown_file = run.write_documents(&meta, &specs)?;

    let rule = "=".repeat(60);
    logging::info(&rule);
    logging::info(&format!(
        "Done (from-json). {} resources, {total_endpoints} endpoints",
        specs.len()
    ));
    logging::info(&format!("Markdown: {}", markdown_file.display()));
    logging::info(&rule);
    Ok(SUCCESS)
}

fn fetch_from_tenant(run: Run) -> Result<u8, Failure> {
    let args = run.args;
    logging::info(&format!("Fetching Mambu API docs from {}", args.tenant));

    // The flag wins over the environment variable; empty values mean unset.
    let auth = args
        .auth
        .clone()
        .filter(|a| !a.is_empty())
        .or_else(|| std::env::var("MAMBU_AUTH").ok())
        .filter(|a| !a.is_empty())
        .map(|a| parse_auth(&a))
        .transpose()
        .map_err(failure)?;

    let client = UreqClient::new(auth.as_ref());
    let base_url = format!("https://{}", args.tenant);

    let mut resources = fetch_resource_index(&client, &base_url)
        .map_err(|e| failure(format!("Failed to fetch resource index: {e}")))?;
    if resources.is_empty() {
        return Err(failure("Resource index is empty"));
    }
    if resources.iter().any(|r| !r.is_object()) {
        return Err(failure(
            "Resource index contains an entry that is not an object",
        ));
    }

    if args.list_resources {
        for resource in &resources {
            print_stdout(&format!(
                "{}\t{}",
                text_at(resource, "label", ""),
                text_at(resource, "jsonPath", "")
            ))?;
        }
        return Ok(SUCCESS);
    }

    if let Some(filter) = args.resources.as_deref().filter(|f| !f.is_empty()) {
        let (matched, available) = filter_resources(&resources, filter);
        if matched.is_empty() {
            return Err(failure(format!(
                "--resources filter '{filter}' matched no resources. Available labels: {}",
                available.join(", ")
            )));
        }
        resources = matched;
        logging::info(&format!(
            "Filtered to {} resources matching '{filter}'",
            resources.len()
        ));
    }

    let workers = usize::try_from(args.workers.max(1)).unwrap_or(1);
    let mut fetched = fetch_all_specs(&client, &resources, &base_url, workers)
        .map_err(|e| failure(format!("Cannot start fetch workers: {e}")))?;

    // Quality gate over the resources actually attempted.
    let ratio = fetched.failures as f64 / resources.len() as f64;
    if ratio > MAX_FAILURE_RATIO {
        return Err(failure(format!(
            "Too many failures: {}/{} ({:.0}%) exceeds {:.0}% threshold",
            fetched.failures,
            resources.len(),
            ratio * 100.0,
            MAX_FAILURE_RATIO * 100.0
        )));
    }

    // Outside the failure gate and the --resources filter.
    if !args.no_streaming
        && let Some(spec) = fetch_streaming_api(&client).filter(crate::common::truthy)
    {
        let endpoints = count_endpoints(&spec);
        fetched.total_endpoints += endpoints;
        fetched.specs.push(json!({
            "label": "Streaming API",
            "version": "v1",
            "endpoints": endpoints,
            "spec": spec,
        }));
    }

    let resources_total = fetched.specs.len();
    let timestamp = iso_now();
    let output = json!({
        "timestamp": timestamp,
        "tenant": args.tenant,
        "resources_total": resources_total,
        "resources_failed": fetched.failures,
        "endpoints_total": fetched.total_endpoints,
        "resources": fetched.specs,
    });

    let json_file = run
        .output_dir
        .join(format!("mambu_api_docs_{}.json", run.timestamp));
    let text = pyfmt::dumps(&output, run.json_style());
    write_file(&json_file, &text)?;
    let mebibytes = text.len() as f64 / 1024.0 / 1024.0;
    logging::info(&format!(
        "JSON saved: {} ({mebibytes:.1} MB)",
        json_file.display()
    ));
    if mebibytes > 100.0 {
        logging::warning(&format!(
            "Output file is suspiciously large ({mebibytes:.0} MB)"
        ));
    }
    drop(text);

    let specs: Vec<(String, &Value)> = output["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| (text_at(entry, "label", ""), &entry["spec"]))
        .collect();
    let meta = Meta {
        timestamp,
        tenant: args.tenant.clone(),
        resources_total,
        endpoints_total: fetched.total_endpoints,
    };
    let markdown_file = run.write_documents(&meta, &specs)?;

    let rule = "=".repeat(60);
    logging::info(&rule);
    logging::info(&format!(
        "Done. {resources_total} resources, {} endpoints, {} failures",
        fetched.total_endpoints, fetched.failures
    ));
    logging::info(&format!("JSON: {}", json_file.display()));
    logging::info(&format!("Markdown: {}", markdown_file.display()));
    logging::info(&rule);
    Ok(SUCCESS)
}
