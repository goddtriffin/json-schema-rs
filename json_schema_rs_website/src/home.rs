//! The home page's data: the small playground's first view, the benchmark charts and the
//! compliance table.
//!
//! The numbers come from the committed harness results, read when the server is compiled, so
//! the page shows exactly what the linked results files say: the charts from
//! `json_schema_rs_benchmark/results.json` (`make benchmark_full`) and the compliance from
//! `json_schema_rs_differential/results.md` (`make differential`).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// The benchmark harness's committed results.
pub const BENCHMARK_RESULTS: &str = include_str!("../../json_schema_rs_benchmark/results.json");

/// The differential harness's committed results.
pub const DIFFERENTIAL_RESULTS: &str = include_str!("../../json_schema_rs_differential/results.md");

/// Our tool's name in the benchmark results.
pub const OUR_TOOL: &str = "jsonschemars";

/// The fixture every chart reads: the one fixture every competitor is measured on in all three
/// charts' cells.
pub const CHART_FIXTURE: &str = "medium/user-profile";

/// The narrowest bar drawn, in percent of the track, so the fastest tools stay visible next to
/// ones hundreds of times slower. The value beside every bar is exact.
const MIN_BAR_PERCENT: f64 = 1.0;

/// One headline chart: a cell of the benchmark results, every tool measured on it.
#[derive(Debug, Clone, Copy)]
pub struct ChartSpec {
    pub title: &'static str,
    pub tier: &'static str,
    pub operation: &'static str,
    pub caption: &'static str,
}

/// The headline charts, in page order.
pub const CHARTS: [ChartSpec; 3] = [
    ChartSpec {
        title: "Validate",
        tier: "in_process",
        operation: "validate_valid",
        caption: "Median time to validate one valid instance, called as a library. Lower is faster.",
    },
    ChartSpec {
        title: "Schema to code",
        tier: "cli",
        operation: "codegen",
        caption: "Median time for one CLI run, process start included. Lower is faster.",
    },
    ChartSpec {
        title: "Code to schema",
        tier: "cli",
        operation: "reverse_codegen",
        caption: "Median time for one CLI run, process start included. Lower is faster.",
    },
];

#[derive(Debug, Deserialize)]
struct BenchmarkResults {
    tools: BTreeMap<String, ToolInfo>,
    measurements: Vec<Measurement>,
}

#[derive(Debug, Deserialize)]
struct ToolInfo {
    runtime: String,
}

#[derive(Debug, Deserialize)]
struct Measurement {
    tier: String,
    tool: String,
    fixture: String,
    operation: String,
    metric: String,
    stats: Stats,
}

#[derive(Debug, Deserialize)]
struct Stats {
    median: f64,
}

/// One tool's bar.
#[derive(Debug, Clone, Serialize)]
pub struct Bar {
    /// The name shown: `json-schema-rs` for ours, the results' name for the others.
    pub tool: String,
    /// The tool's language, from its runtime in the results.
    pub language: String,
    /// The median, formatted with its unit.
    pub value: String,
    /// The bar's length in percent of the track (the slowest tool fills it).
    pub width: String,
    /// Half the bar: the square rectangle that keeps its baseline end square.
    pub base: String,
    pub ours: bool,
}

/// One chart, fastest tool first.
#[derive(Debug, Clone, Serialize)]
pub struct Chart {
    pub title: &'static str,
    pub caption: &'static str,
    pub bars: Vec<Bar>,
}

/// One draft's row of the compliance table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DraftCompliance {
    /// The draft as the page names it (`Draft 4`, `2020-12`).
    pub draft: String,
    pub tests: u32,
    /// The compliance as the results file writes it (`100.00%`).
    pub compliance: String,
}

/// The compliance section's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Compliance {
    pub drafts: Vec<DraftCompliance>,
    pub tests: u32,
    /// Every draft passes every test.
    pub all_pass: bool,
}

/// `seconds` with the unit that keeps it between 1 and 1000, to three significant figures:
/// `579 ns`, `1.88 µs`, `2.39 ms`, `1.05 s`.
#[must_use]
pub fn format_duration(seconds: f64) -> String {
    let (value, unit): (f64, &str) = if seconds < 1e-6 {
        (seconds * 1e9, "ns")
    } else if seconds < 1e-3 {
        (seconds * 1e6, "µs")
    } else if seconds < 1.0 {
        (seconds * 1e3, "ms")
    } else {
        (seconds, "s")
    };
    let decimals: usize = if value >= 100.0 {
        0
    } else if value >= 10.0 {
        1
    } else {
        2
    };
    format!("{value:.decimals$} {unit}")
}

/// A percentage for an SVG attribute, trimmed of needless zeros.
fn percent(value: f64) -> String {
    let mut out: String = String::new();
    let _ = write!(out, "{value:.2}");
    let trimmed: &str = out.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed}%")
}

/// The language a runtime string names: its first word (`Rust (native)` is `Rust`).
fn language(runtime: &str) -> String {
    runtime
        .split_whitespace()
        .next()
        .unwrap_or(runtime)
        .to_string()
}

/// The headline charts from `results` (the benchmark harness's `results.json`).
///
/// # Errors
///
/// When `results` is not the harness's JSON.
pub fn charts(results: &str) -> Result<Vec<Chart>, serde_json::Error> {
    let results: BenchmarkResults = serde_json::from_str(results)?;
    Ok(CHARTS
        .iter()
        .map(|spec: &ChartSpec| chart(&results, spec))
        .collect())
}

fn chart(results: &BenchmarkResults, spec: &ChartSpec) -> Chart {
    let mut cells: Vec<&Measurement> = results
        .measurements
        .iter()
        .filter(|measurement: &&Measurement| {
            measurement.tier == spec.tier
                && measurement.operation == spec.operation
                && measurement.fixture == CHART_FIXTURE
                && measurement.metric == "time_secs"
        })
        .collect();
    cells.sort_by(|a: &&Measurement, b: &&Measurement| {
        a.stats
            .median
            .total_cmp(&b.stats.median)
            .then_with(|| a.tool.cmp(&b.tool))
    });
    let slowest: f64 = cells
        .iter()
        .map(|measurement: &&Measurement| measurement.stats.median)
        .fold(0.0, f64::max);
    let bars: Vec<Bar> = cells
        .iter()
        .map(|measurement: &&Measurement| {
            let ours: bool = measurement.tool == OUR_TOOL;
            let share: f64 = if slowest > 0.0 {
                (measurement.stats.median / slowest * 100.0).max(MIN_BAR_PERCENT)
            } else {
                MIN_BAR_PERCENT
            };
            Bar {
                tool: if ours {
                    "json-schema-rs".to_string()
                } else {
                    measurement.tool.clone()
                },
                language: results
                    .tools
                    .get(&measurement.tool)
                    .map_or_else(String::new, |info: &ToolInfo| language(&info.runtime)),
                value: format_duration(measurement.stats.median),
                width: percent(share),
                base: percent(share / 2.0),
                ours,
            }
        })
        .collect();
    Chart {
        title: spec.title,
        caption: spec.caption,
        bars,
    }
}

/// Why the compliance table could not be read from the differential results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComplianceError {
    /// The per-draft table's heading is missing.
    MissingTable,
    /// A row does not have a draft, a test count and a compliance.
    BadRow(String),
}

impl std::fmt::Display for ComplianceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingTable => formatter.write_str("the per-draft results table is missing"),
            Self::BadRow(row) => {
                write!(formatter, "the per-draft results row `{row}` is malformed")
            }
        }
    }
}

impl std::error::Error for ComplianceError {}

/// The heading of the differential results' table of our per-draft results.
const DRAFT_TABLE_HEADING: &str = "### Our results per draft (non-optional suite)";

/// A draft's name as the page writes it.
fn draft_name(draft: &str) -> String {
    draft.strip_prefix("draft").map_or_else(
        || draft.to_string(),
        |version: &str| {
            if version.contains('-') {
                version.to_string()
            } else {
                format!("Draft {version}")
            }
        },
    )
}

/// The compliance table from `results` (the differential harness's `results.md`): its table of
/// our results per draft on the required (non-optional) official test suite.
///
/// # Errors
///
/// When the table is missing or one of its rows is malformed.
pub fn compliance(results: &str) -> Result<Compliance, ComplianceError> {
    let table = results
        .split_once(DRAFT_TABLE_HEADING)
        .ok_or(ComplianceError::MissingTable)?
        .1
        .lines()
        .map(str::trim)
        .skip_while(|line: &&str| !line.starts_with('|'))
        .take_while(|line: &&str| line.starts_with('|'))
        // The header and its separator.
        .skip(2);
    let mut drafts: Vec<DraftCompliance> = Vec::new();
    for row in table {
        let cells: Vec<&str> = row.trim_matches('|').split('|').map(str::trim).collect();
        let bad = || ComplianceError::BadRow(row.to_string());
        let [draft, tests, compliance, ..] = cells.as_slice() else {
            return Err(bad());
        };
        drafts.push(DraftCompliance {
            draft: draft_name(draft),
            tests: tests.parse().map_err(|_| bad())?,
            compliance: (*compliance).to_string(),
        });
    }
    if drafts.is_empty() {
        return Err(ComplianceError::MissingTable);
    }
    let tests: u32 = drafts
        .iter()
        .map(|draft: &DraftCompliance| draft.tests)
        .sum();
    let all_pass: bool = drafts
        .iter()
        .all(|draft: &DraftCompliance| draft.compliance == "100.00%");
    Ok(Compliance {
        drafts,
        tests,
        all_pass,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_duration_picks_nanoseconds() {
        let expected: &str = "579 ns";
        let actual: String = format_duration(578.983e-9);
        assert_eq!(expected, actual);
    }

    #[test]
    fn format_duration_picks_microseconds() {
        let expected: &str = "1.88 µs";
        let actual: String = format_duration(1.877e-6);
        assert_eq!(expected, actual);
    }

    #[test]
    fn format_duration_keeps_one_decimal_from_ten() {
        let expected: &str = "33.9 ms";
        let actual: String = format_duration(33.901e-3);
        assert_eq!(expected, actual);
    }

    #[test]
    fn format_duration_picks_seconds() {
        let expected: &str = "1.05 s";
        let actual: String = format_duration(1.052);
        assert_eq!(expected, actual);
    }

    #[test]
    fn percent_trims_zeros() {
        let expected: Vec<String> = vec!["100%".into(), "12.5%".into(), "0.33%".into()];
        let actual: Vec<String> = vec![percent(100.0), percent(12.5), percent(1.0 / 3.0)];
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_names_read_as_the_page_writes_them() {
        let expected: Vec<String> = vec!["Draft 4".into(), "2019-09".into(), "other".into()];
        let actual: Vec<String> = vec![
            draft_name("draft4"),
            draft_name("draft2019-09"),
            draft_name("other"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn compliance_reads_the_per_draft_table() {
        let results: &str = "# R\n\n### Our results per draft (non-optional suite)\n\n\
            | Draft | Tests | Compliance | Coverage |\n|---|---|---|---|\n\
            | draft7 | 10 | 90.00% | 100.00% |\n| draft2020-12 | 5 | 100.00% | 100.00% |\n\n## Next\n";
        let expected: Result<Compliance, ComplianceError> = Ok(Compliance {
            drafts: vec![
                DraftCompliance {
                    draft: "Draft 7".into(),
                    tests: 10,
                    compliance: "90.00%".into(),
                },
                DraftCompliance {
                    draft: "2020-12".into(),
                    tests: 5,
                    compliance: "100.00%".into(),
                },
            ],
            tests: 15,
            all_pass: false,
        });
        let actual: Result<Compliance, ComplianceError> = compliance(results);
        assert_eq!(expected, actual);
    }

    #[test]
    fn compliance_without_the_table_is_an_error() {
        let expected: Result<Compliance, ComplianceError> = Err(ComplianceError::MissingTable);
        let actual: Result<Compliance, ComplianceError> = compliance("# Nothing here\n");
        assert_eq!(expected, actual);
    }

    #[test]
    fn compliance_with_a_bad_test_count_is_an_error() {
        let results: &str = "### Our results per draft (non-optional suite)\n\
            | Draft | Tests | Compliance |\n|---|---|---|\n| draft7 | many | 90.00% |\n";
        let expected: Result<Compliance, ComplianceError> =
            Err(ComplianceError::BadRow("| draft7 | many | 90.00% |".into()));
        let actual: Result<Compliance, ComplianceError> = compliance(results);
        assert_eq!(expected, actual);
    }

    #[test]
    fn charts_sort_fastest_first_and_scale_to_the_slowest() {
        let results: &str = r#"{
            "tools": {"jsonschemars": {"runtime": "Rust (native)"}, "slow": {"runtime": "Python (CPython)"}},
            "measurements": [
                {"tier": "in_process", "tool": "slow", "fixture": "medium/user-profile",
                 "operation": "validate_valid", "metric": "time_secs", "stats": {"median": 4e-6}},
                {"tier": "in_process", "tool": "jsonschemars", "fixture": "medium/user-profile",
                 "operation": "validate_valid", "metric": "time_secs", "stats": {"median": 1e-6}},
                {"tier": "in_process", "tool": "jsonschemars", "fixture": "medium/user-profile",
                 "operation": "validate_valid", "metric": "peak_memory_bytes", "stats": {"median": 9.0}},
                {"tier": "in_process", "tool": "jsonschemars", "fixture": "small/other",
                 "operation": "validate_valid", "metric": "time_secs", "stats": {"median": 1.0}}
            ]
        }"#;
        let expected: Vec<(String, String, String, String, String, bool)> = vec![
            (
                "json-schema-rs".into(),
                "Rust".into(),
                "1.00 µs".into(),
                "25%".into(),
                "12.5%".into(),
                true,
            ),
            (
                "slow".into(),
                "Python".into(),
                "4.00 µs".into(),
                "100%".into(),
                "50%".into(),
                false,
            ),
        ];
        let actual: Vec<(String, String, String, String, String, bool)> = charts(results)
            .map_or_default(|charts: Vec<Chart>| charts[0].bars.clone())
            .into_iter()
            .map(|bar: Bar| {
                (
                    bar.tool,
                    bar.language,
                    bar.value,
                    bar.width,
                    bar.base,
                    bar.ours,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn charts_keep_the_narrowest_bar_visible() {
        let results: &str = r#"{
            "tools": {},
            "measurements": [
                {"tier": "in_process", "tool": "fast", "fixture": "medium/user-profile",
                 "operation": "validate_valid", "metric": "time_secs", "stats": {"median": 1e-9}},
                {"tier": "in_process", "tool": "slow", "fixture": "medium/user-profile",
                 "operation": "validate_valid", "metric": "time_secs", "stats": {"median": 1.0}}
            ]
        }"#;
        let expected: Vec<String> = vec!["1%".into(), "100%".into()];
        let actual: Vec<String> = charts(results)
            .map_or_default(|charts: Vec<Chart>| charts[0].bars.clone())
            .into_iter()
            .map(|bar: Bar| bar.width)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn charts_reject_json_that_is_not_the_results() {
        let actual: Result<Vec<Chart>, serde_json::Error> = charts("[]");
        assert!(actual.is_err());
    }
}
