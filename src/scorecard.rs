//! API documentation quality scorecard.

use serde_json::Value;

use crate::common::{
    ShapeError, array_at, as_object, deref_object, empty_object, is_http_method, object_at,
    resolve_param, string_at, text_at, truthy_at,
};

type Result<T> = std::result::Result<T, ShapeError>;

/// Composite weights, also printed in the rendered output.
pub const WEIGHT_DESCRIBED: u32 = 25;
pub const WEIGHT_2XX_SCHEMA: u32 = 25;
pub const WEIGHT_EXAMPLES: u32 = 20;
pub const WEIGHT_PARAMS_DESCRIBED: u32 = 20;
pub const WEIGHT_DEPRECATION: u32 = 10;

/// Raw numerators and denominators, poolable across resources.
#[derive(Default, Clone, Copy)]
struct Counts {
    operations: usize,
    described: usize,
    with_2xx: usize,
    with_2xx_schema: usize,
    with_examples: usize,
    parameters: usize,
    parameters_described: usize,
    deprecated: usize,
}

impl std::ops::AddAssign for Counts {
    fn add_assign(&mut self, other: Self) {
        self.operations += other.operations;
        self.described += other.described;
        self.with_2xx += other.with_2xx;
        self.with_2xx_schema += other.with_2xx_schema;
        self.with_examples += other.with_examples;
        self.parameters += other.parameters;
        self.parameters_described += other.parameters_described;
        self.deprecated += other.deprecated;
    }
}

/// Metrics rounded to one decimal. `None` means there was nothing to measure.
#[derive(Debug, Clone, PartialEq)]
pub struct Metrics {
    pub pct_described: Option<f64>,
    pub pct_2xx_schema: Option<f64>,
    pub pct_examples: Option<f64>,
    pub pct_params_described: Option<f64>,
    pub deprecated_ops: usize,
    pub deprecation_hygiene: f64,
    pub composite: f64,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub label: String,
    pub ops_total: usize,
    pub params_total: usize,
    pub crud: String,
    pub metrics: Metrics,
}

#[derive(Debug, Clone)]
pub struct Scorecard {
    pub rows: Vec<Row>,
    pub overall: Metrics,
    pub resources_total: usize,
    pub ops_total: usize,
}

/// Round half-up to one decimal, working on the shortest decimal form so that
/// values such as 0.25 are not dragged down by binary representation.
fn round1(value: f64) -> f64 {
    let text = format!("{}", value.abs());
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let mut digits = fraction.bytes().map(|b| u64::from(b - b'0'));
    let tenth = digits.next().unwrap_or(0);
    let round_up = digits.next().unwrap_or(0) >= 5;
    let tenths = whole.parse::<u64>().unwrap_or(0) * 10 + tenth + u64::from(round_up);
    (tenths as f64 / 10.0).copysign(value)
}

fn percent(numerator: usize, denominator: usize) -> Option<f64> {
    (denominator != 0).then(|| 100.0 * numerator as f64 / denominator as f64)
}

impl Counts {
    fn metrics(&self) -> Metrics {
        let described = percent(self.described, self.operations);
        let schema = percent(self.with_2xx_schema, self.with_2xx);
        let examples = percent(self.with_examples, self.operations);
        let params = percent(self.parameters_described, self.parameters);
        let hygiene = if self.deprecated == 0 || self.operations == 0 {
            100.0
        } else {
            100.0 * (1.0 - self.deprecated as f64 / self.operations as f64)
        };

        // Weighted mean over the metrics that exist; missing ones renormalize.
        let (mut sum, mut total_weight) = (0.0, 0.0);
        for (value, weight) in [
            (described, WEIGHT_DESCRIBED),
            (schema, WEIGHT_2XX_SCHEMA),
            (examples, WEIGHT_EXAMPLES),
            (params, WEIGHT_PARAMS_DESCRIBED),
            (Some(hygiene), WEIGHT_DEPRECATION),
        ] {
            if let Some(value) = value {
                sum += f64::from(weight) * value;
                total_weight += f64::from(weight);
            }
        }

        Metrics {
            pct_described: described.map(round1),
            pct_2xx_schema: schema.map(round1),
            pct_examples: examples.map(round1),
            pct_params_described: params.map(round1),
            deprecated_ops: self.deprecated,
            deprecation_hygiene: round1(hygiene),
            composite: round1(sum / total_weight),
        }
    }
}

struct Operation<'a> {
    method: String,
    path: &'a str,
    details: &'a Value,
}

fn operations(spec: &Value) -> Result<Vec<Operation<'_>>> {
    let mut operations = Vec::new();
    for (path, item) in object_at(spec, "paths")? {
        let Some(methods) = item.as_object() else {
            continue;
        };
        for (method, details) in methods {
            if is_http_method(method) && details.is_object() {
                operations.push(Operation {
                    method: method.to_lowercase(),
                    path,
                    details,
                });
            }
        }
    }
    Ok(operations)
}

fn is_described(details: &Value) -> Result<bool> {
    Ok(!string_at(details, "summary")?.trim().is_empty()
        || !string_at(details, "description")?.trim().is_empty())
}

fn content_of(value: &Value) -> Result<impl Iterator<Item = &Value>> {
    Ok(object_at(value, "content")?
        .values()
        .filter(|info| info.is_object()))
}

/// True if a media type object or its schema carries an example.
fn media_has_example(info: &Value) -> bool {
    info.get("example").is_some_and(|v| !v.is_null())
        || truthy_at(info, "examples").is_some()
        || info
            .get("schema")
            .and_then(|s| s.get("example"))
            .is_some_and(|v| !v.is_null())
}

fn has_example(spec: &Value, details: &Value) -> Result<bool> {
    for raw in array_at(details, "parameters")? {
        if resolve_param(spec, raw).is_some_and(media_has_example) {
            return Ok(true);
        }
    }
    let body = details.get("requestBody").map(|b| deref_object(spec, b));
    if let Some(body) = body.filter(|b| b.is_object())
        && content_of(body)?.any(media_has_example)
    {
        return Ok(true);
    }
    for response in object_at(details, "responses")?.values() {
        let response = deref_object(spec, response);
        if response.is_object() && content_of(response)?.any(media_has_example) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn count(spec: &Value, operations: &[Operation]) -> Result<Counts> {
    let mut counts = Counts::default();
    for Operation { details, .. } in operations {
        counts.operations += 1;
        counts.described += usize::from(is_described(details)?);

        let successes: Vec<&Value> = object_at(details, "responses")?
            .iter()
            .filter(|(code, _)| code.starts_with('2') || *code == "102")
            .map(|(_, response)| deref_object(spec, response))
            .filter(|response| response.is_object())
            .collect();
        if !successes.is_empty() {
            counts.with_2xx += 1;
            let mut has_schema = false;
            for response in successes {
                has_schema = has_schema
                    || content_of(response)?.any(|info| truthy_at(info, "schema").is_some());
            }
            counts.with_2xx_schema += usize::from(has_schema);
        }

        counts.with_examples += usize::from(has_example(spec, details)?);
        counts.deprecated += usize::from(truthy_at(details, "deprecated").is_some());
        for raw in array_at(details, "parameters")? {
            let Some(parameter) = resolve_param(spec, raw) else {
                continue;
            };
            counts.parameters += 1;
            counts.parameters_described +=
                usize::from(!string_at(parameter, "description")?.trim().is_empty());
        }
    }
    Ok(counts)
}

/// Five flags: list, item read, create, update, delete.
fn crud_flags(operations: &[Operation]) -> String {
    let mut flags = ['-'; 5];
    for Operation { method, path, .. } in operations {
        let last = path.split('/').rfind(|s| !s.is_empty()).unwrap_or("");
        let is_item = last.starts_with('{') && last.ends_with('}');
        let (slot, letter) = match (method.as_str(), is_item) {
            ("get", false) => (0, 'L'),
            ("get", true) => (1, 'R'),
            ("post", false) => (2, 'C'),
            ("put" | "patch", true) => (3, 'U'),
            ("delete", true) => (4, 'D'),
            _ => continue,
        };
        flags[slot] = letter;
    }
    flags.iter().collect()
}

/// Compute the scorecard model for a snapshot envelope.
pub fn compute_scorecard(envelope: &Value) -> Result<Scorecard> {
    let mut rows = Vec::new();
    let mut pooled = Counts::default();
    for entry in array_at(envelope, "resources")? {
        let spec = as_object(entry, "resources")?
            .get("spec")
            .unwrap_or_else(|| empty_object());
        let operations = operations(spec)?;
        let counts = count(spec, &operations)?;
        pooled += counts;
        rows.push(Row {
            label: text_at(entry, "label", "Unknown"),
            ops_total: counts.operations,
            params_total: counts.parameters,
            crud: crud_flags(&operations),
            metrics: counts.metrics(),
        });
    }
    Ok(Scorecard {
        resources_total: rows.len(),
        ops_total: pooled.operations,
        // Pooled rather than averaged, so resources without parameters do not
        // skew the parameter metric.
        overall: pooled.metrics(),
        rows,
    })
}

fn cell(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |v| format!("{v:.1}"))
}

/// Render the scorecard as Markdown.
pub fn render_scorecard(model: &Scorecard) -> String {
    let overall = &model.overall;
    let mut lines = vec![
        "# Mambu API Quality Scorecard".to_string(),
        String::new(),
        "## Overall".to_string(),
        String::new(),
        "| Metric | Value |".to_string(),
        "|--------|-------|".to_string(),
        format!("| Composite | {:.1} |", overall.composite),
        format!("| Resources | {} |", model.resources_total),
        format!("| Operations | {} |", model.ops_total),
        format!("| Described % | {} |", cell(overall.pct_described)),
        format!("| 2xx schema % | {} |", cell(overall.pct_2xx_schema)),
        format!("| Examples % | {} |", cell(overall.pct_examples)),
        format!(
            "| Params described % | {} |",
            cell(overall.pct_params_described)
        ),
        format!(
            "| Deprecation hygiene | {:.1} |",
            overall.deprecation_hygiene
        ),
        format!("| Deprecated ops | {} |", overall.deprecated_ops),
        String::new(),
        "## Per resource".to_string(),
        String::new(),
        "Sorted worst composite first.".to_string(),
        String::new(),
        "| Resource | Composite | Ops | Described % | 2xx schema % | Examples % | Params described % | CRUD | Deprecated |".to_string(),
        "|----------|-----------|-----|-------------|--------------|------------|--------------------|------|------------|".to_string(),
    ];

    let mut ordered: Vec<&Row> = model.rows.iter().collect();
    ordered.sort_by(|a, b| {
        a.metrics
            .composite
            .total_cmp(&b.metrics.composite)
            .then_with(|| a.label.cmp(&b.label))
    });
    for row in ordered {
        let m = &row.metrics;
        lines.push(format!(
            "| {} | {:.1} | {} | {} | {} | {} | {} | {} | {} |",
            row.label,
            m.composite,
            row.ops_total,
            cell(m.pct_described),
            cell(m.pct_2xx_schema),
            cell(m.pct_examples),
            cell(m.pct_params_described),
            row.crud,
            m.deprecated_ops
        ));
    }

    lines.extend([
        String::new(),
        "## Metric definitions and weights".to_string(),
        String::new(),
        format!(
            "- Described (weight {WEIGHT_DESCRIBED}): operations with a non-empty summary or description, over all operations."
        ),
        format!(
            "- 2xx schema (weight {WEIGHT_2XX_SCHEMA}): among operations with at least one 2xx or 102 response, those where at least one such response has a content schema."
        ),
        format!(
            "- Examples (weight {WEIGHT_EXAMPLES}): operations carrying any example (parameter, requestBody content, or response content), over all operations."
        ),
        format!(
            "- Params described (weight {WEIGHT_PARAMS_DESCRIBED}): resolved parameters with a non-empty description, over all parameters; resources with zero parameters are excluded (n/a) and renormalized."
        ),
        format!(
            "- Deprecation hygiene (weight {WEIGHT_DEPRECATION}): 100 if no deprecated operations, otherwise 100 times (1 minus deprecated divided by total operations)."
        ),
        "- Composite: weighted mean of the metrics above, 0 to 100; n/a metrics are dropped and remaining weights renormalized. CRUD is reported as flags (L list, R item read, C create, U update, D delete) and is not part of the composite. All values rounded half-up to 1 decimal.".to_string(),
        String::new(),
    ]);

    lines.join("\n")
}
