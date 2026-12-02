//! The home page's data: the small playground's first view, the benchmark charts and the
//! compliance table.
//!
//! The numbers come from the committed harness results, read when the server is compiled, so
//! the page shows exactly what the linked results files say: the charts from
//! `json_schema_rs_benchmark/results.json` (`make benchmark_full`) and the compliance from
//! `json_schema_rs_differential/results.md` (`make differential`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// The benchmark harness's committed results.
pub const BENCHMARK_RESULTS: &str = include_str!("../../json_schema_rs_benchmark/results.json");

/// The differential harness's committed results.
pub const DIFFERENTIAL_RESULTS: &str = include_str!("../../json_schema_rs_differential/results.md");

/// Our tool's name in the benchmark results.
pub const OUR_TOOL: &str = "jsonschemars";

/// The CLI tables' row of each tool on a trivial input: process start, not work. As in the
/// benchmark report, it never counts toward a chart or a win.
pub const STARTUP_FIXTURE: &str = "startup";

/// The narrowest bar drawn, in percent of the track, so the fastest tools stay visible next to
/// ones hundreds of times slower. The value beside every bar is exact.
const MIN_BAR_PERCENT: f64 = 1.0;

/// A cell's best tool wins outright only when its lead over the runner-up beats this share of
/// its median (and the two tools' summed standard deviations): the benchmark report's rule
/// (`json_schema_rs_benchmark::decide_cell`), so the wins line agrees with its category winners.
const TIE_THRESHOLD: f64 = 0.03;

/// One headline chart: an operation of the benchmark results, every tool measured on it.
#[derive(Debug, Clone, Copy)]
pub struct ChartSpec {
    pub title: &'static str,
    pub tier: &'static str,
    pub operation: &'static str,
    /// What one measurement times, for the caption.
    pub measures: &'static str,
}

/// The headline charts, in page order.
pub const CHARTS: [ChartSpec; 3] = [
    ChartSpec {
        title: "Validate",
        tier: "in_process",
        operation: "validate_valid",
        measures: "to validate one valid instance, called as a library",
    },
    ChartSpec {
        title: "Schema to code",
        tier: "cli",
        operation: "codegen",
        measures: "for one CLI run, process start included",
    },
    ChartSpec {
        title: "Code to schema",
        tier: "cli",
        operation: "reverse_codegen",
        measures: "for one CLI run, process start included",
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
    #[serde(default)]
    stddev: f64,
}

/// One tool's bar.
#[derive(Debug, Clone, Serialize)]
pub struct Bar {
    /// The name shown: `json-schema-rs` for ours, the results' name for the others.
    pub tool: String,
    /// The tool's language, from its runtime in the results.
    pub language: String,
    /// The geometric mean of its medians over the chart's fixtures, formatted with its unit.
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
    pub caption: String,
    /// The fixtures the means are over, comma separated.
    pub fixtures: String,
    pub bars: Vec<Bar>,
    /// Who is fastest on how many fixtures (`json-schema-rs is fastest on 2 of 13 fixtures;
    /// jsonschema-macros on 8.`).
    pub wins: String,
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

/// The name a results tool goes by on the page.
fn display_name(tool: &str) -> String {
    if tool == OUR_TOOL {
        "json-schema-rs".to_string()
    } else {
        tool.to_string()
    }
}

/// The geometric mean of `values` (all positive); `0.0` when there are none.
fn geometric_mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let count: f64 = f64::from(u32::try_from(values.len()).unwrap_or(u32::MAX));
    (values.iter().map(|value: &f64| value.ln()).sum::<f64>() / count).exp()
}

/// The tool that wins one fixture's cell outright, by the benchmark report's rule: ranked by
/// median (then name), the best wins only when its lead over the runner-up beats both
/// [`TIE_THRESHOLD`] of its median and their summed standard deviations. `None` for a tie or a
/// cell with one tool.
fn outright_winner<'a>(cell: &BTreeMap<&'a str, &Stats>) -> Option<&'a str> {
    let mut ranked: Vec<(&'a str, &Stats)> = cell
        .iter()
        .map(|(tool, stats): (&&'a str, &&Stats)| (*tool, *stats))
        .collect();
    ranked.sort_by(|a: &(&str, &Stats), b: &(&str, &Stats)| {
        a.1.median.total_cmp(&b.1.median).then_with(|| a.0.cmp(b.0))
    });
    let [(best, best_stats), (_, next_stats), ..] = ranked.as_slice() else {
        return None;
    };
    let gap: f64 = next_stats.median - best_stats.median;
    let threshold: f64 =
        (TIE_THRESHOLD * best_stats.median).max(best_stats.stddev + next_stats.stddev);
    (gap > threshold).then_some(*best)
}

/// The wins line: how many of the `contested` fixtures (two or more tools measured) we win
/// outright, then every other tool that wins any (most first), then the ties.
fn wins_line(ours: usize, others: &[(String, usize)], ties: usize, contested: usize) -> String {
    let mut line: String = format!("json-schema-rs is fastest on {ours} of {contested} fixtures");
    if !others.is_empty() {
        let others: Vec<String> = others
            .iter()
            .map(|(tool, wins): &(String, usize)| format!("{tool} on {wins}"))
            .collect();
        let _ = write!(line, "; {}", others.join(", "));
    }
    match ties {
        0 => {}
        1 => line.push_str("; 1 is a tie"),
        _ => {
            let _ = write!(line, "; {ties} are ties");
        }
    }
    line.push('.');
    line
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

/// One chart: each tool's geometric mean over the fixtures every tool in it was measured on
/// (so no one fixture decides the order), and the wins over every fixture.
fn chart(results: &BenchmarkResults, spec: &ChartSpec) -> Chart {
    // Fixture, then tool, to the cell's statistics.
    let mut cells: BTreeMap<&str, BTreeMap<&str, &Stats>> = BTreeMap::new();
    for measurement in &results.measurements {
        if measurement.tier == spec.tier
            && measurement.operation == spec.operation
            && measurement.metric == "time_secs"
            && measurement.fixture != STARTUP_FIXTURE
        {
            cells
                .entry(measurement.fixture.as_str())
                .or_default()
                .insert(measurement.tool.as_str(), &measurement.stats);
        }
    }
    let tools: BTreeSet<&str> = cells
        .values()
        .flat_map(|cell: &BTreeMap<&str, &Stats>| cell.keys().copied())
        .collect();
    let fixtures: Vec<&str> = cells
        .iter()
        .filter(|(_, cell): &(&&str, &BTreeMap<&str, &Stats>)| {
            tools.iter().all(|tool: &&str| cell.contains_key(tool))
        })
        .map(|(fixture, _): (&&str, &BTreeMap<&str, &Stats>)| *fixture)
        .collect();

    let mut means: Vec<(f64, &str)> = if fixtures.is_empty() {
        Vec::new()
    } else {
        tools
            .iter()
            .map(|tool: &&str| {
                let medians: Vec<f64> = fixtures
                    .iter()
                    .map(|fixture: &&str| cells[fixture][tool].median)
                    .collect();
                (geometric_mean(&medians), *tool)
            })
            .collect()
    };
    means
        .sort_by(|a: &(f64, &str), b: &(f64, &str)| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    let slowest: f64 = means
        .iter()
        .map(|(mean, _): &(f64, &str)| *mean)
        .fold(0.0, f64::max);
    let bars: Vec<Bar> = means
        .iter()
        .map(|(mean, tool): &(f64, &str)| {
            let share: f64 = if slowest > 0.0 {
                (mean / slowest * 100.0).max(MIN_BAR_PERCENT)
            } else {
                MIN_BAR_PERCENT
            };
            Bar {
                tool: display_name(tool),
                language: results
                    .tools
                    .get(*tool)
                    .map_or_else(String::new, |info: &ToolInfo| language(&info.runtime)),
                value: format_duration(*mean),
                width: percent(share),
                base: percent(share / 2.0),
                ours: *tool == OUR_TOOL,
            }
        })
        .collect();

    let mut wins: BTreeMap<&str, usize> = BTreeMap::new();
    let mut ties: usize = 0;
    let mut contested: usize = 0;
    for cell in cells
        .values()
        .filter(|cell: &&BTreeMap<&str, &Stats>| cell.len() > 1)
    {
        contested += 1;
        match outright_winner(cell) {
            Some(tool) => *wins.entry(tool).or_default() += 1,
            None => ties += 1,
        }
    }
    let ours: usize = wins.remove(OUR_TOOL).unwrap_or(0);
    let mut others: Vec<(String, usize)> = wins
        .into_iter()
        .map(|(tool, count): (&str, usize)| (display_name(tool), count))
        .collect();
    others.sort_by(|a: &(String, usize), b: &(String, usize)| {
        b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0))
    });

    Chart {
        title: spec.title,
        caption: format!(
            "Geometric mean of the median time {}, over the {} fixtures every tool here \
             completes. Lower is faster.",
            spec.measures,
            fixtures.len()
        ),
        fixtures: fixtures.join(", "),
        bars,
        wins: wins_line(ours, &others, ties, contested),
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

    /// A `results.json` with one `in_process` `validate_valid` time cell per (tool, fixture,
    /// median, stddev).
    fn validate_results(cells: &[(&str, &str, f64, f64)]) -> String {
        let measurements: Vec<String> = cells
            .iter()
            .map(|(tool, fixture, median, stddev): &(&str, &str, f64, f64)| {
                format!(
                    r#"{{"tier": "in_process", "tool": "{tool}", "fixture": "{fixture}",
                    "operation": "validate_valid", "metric": "time_secs",
                    "stats": {{"median": {median:e}, "stddev": {stddev:e}}}}}"#
                )
            })
            .collect();
        format!(
            r#"{{"tools": {{}}, "measurements": [{}]}}"#,
            measurements.join(",")
        )
    }

    #[test]
    fn charts_take_the_geometric_mean_over_the_fixtures_every_tool_completes() {
        // jsonschemars: sqrt(1 µs * 4 µs) = 2 µs; b: sqrt(2 µs * 8 µs) = 4 µs. `c-only` is
        // missing b, so neither mean reads it.
        let results: String = validate_results(&[
            ("jsonschemars", "a", 1e-6, 0.0),
            ("jsonschemars", "b", 4e-6, 0.0),
            ("jsonschemars", "c-only", 1.0, 0.0),
            ("other", "a", 2e-6, 0.0),
            ("other", "b", 8e-6, 0.0),
        ]);
        let expected: (Vec<(String, String)>, String, bool) = (
            vec![
                ("json-schema-rs".into(), "2.00 µs".into()),
                ("other".into(), "4.00 µs".into()),
            ],
            "a, b".into(),
            true,
        );
        let actual: (Vec<(String, String)>, String, bool) = charts(&results).map_or_else(
            |_| (Vec::new(), String::new(), false),
            |charts: Vec<Chart>| {
                (
                    charts[0]
                        .bars
                        .iter()
                        .map(|bar: &Bar| (bar.tool.clone(), bar.value.clone()))
                        .collect(),
                    charts[0].fixtures.clone(),
                    charts[0].caption.contains("over the 2 fixtures"),
                )
            },
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn charts_leave_out_the_startup_row() {
        let results: &str = r#"{
            "tools": {},
            "measurements": [
                {"tier": "cli", "tool": "jsonschemars", "fixture": "startup",
                 "operation": "codegen", "metric": "time_secs", "stats": {"median": 1.0}},
                {"tier": "cli", "tool": "other", "fixture": "startup",
                 "operation": "codegen", "metric": "time_secs", "stats": {"median": 9.0}},
                {"tier": "cli", "tool": "jsonschemars", "fixture": "x",
                 "operation": "codegen", "metric": "time_secs", "stats": {"median": 2.0}},
                {"tier": "cli", "tool": "other", "fixture": "x",
                 "operation": "codegen", "metric": "time_secs", "stats": {"median": 3.0}}
            ]
        }"#;
        let expected: (String, Vec<String>, String) = (
            "x".into(),
            vec!["2.00 s".into(), "3.00 s".into()],
            "json-schema-rs is fastest on 1 of 1 fixtures.".into(),
        );
        let actual: (String, Vec<String>, String) =
            charts(results).map_or_default(|charts: Vec<Chart>| {
                (
                    charts[1].fixtures.clone(),
                    charts[1]
                        .bars
                        .iter()
                        .map(|bar: &Bar| bar.value.clone())
                        .collect(),
                    charts[1].wins.clone(),
                )
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn wins_count_outright_wins_ties_and_only_contested_fixtures() {
        // a: other leads by 50%, outright. b: ours leads by 2%, under the 3% threshold, a tie.
        // c: ours leads by 20% but the summed stddev is 30%, a tie. d: ours leads clearly.
        // e: only ours, uncontested, not counted.
        let results: String = validate_results(&[
            ("jsonschemars", "a", 3.0, 0.0),
            ("other", "a", 2.0, 0.0),
            ("jsonschemars", "b", 1.0, 0.0),
            ("other", "b", 1.02, 0.0),
            ("jsonschemars", "c", 1.0, 0.15),
            ("other", "c", 1.2, 0.15),
            ("jsonschemars", "d", 1.0, 0.0),
            ("other", "d", 2.0, 0.0),
            ("jsonschemars", "e", 1.0, 0.0),
        ]);
        let expected: String =
            "json-schema-rs is fastest on 1 of 4 fixtures; other on 1; 2 are ties.".into();
        let actual: String =
            charts(&results).map_or_default(|charts: Vec<Chart>| charts[0].wins.clone());
        assert_eq!(expected, actual);
    }

    #[test]
    fn wins_line_joins_the_other_winners_and_says_one_tie() {
        let expected: String =
            "json-schema-rs is fastest on 2 of 13 fixtures; jsonschema-macros on 8, jsonschema on 3; 1 is a tie."
                .into();
        let actual: String = wins_line(
            2,
            &[("jsonschema-macros".into(), 8), ("jsonschema".into(), 3)],
            1,
            13,
        );
        assert_eq!(expected, actual);
    }
}
