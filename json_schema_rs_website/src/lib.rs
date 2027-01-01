//! The jsonschemars.com web server, as a library: `main` and the tests build the one
//! [`WebServer`] [`web_server`] returns, so what the tests drive is what production serves.
//!
//! webserver-base serves the pages, the static assets, `/api/v1/health`, the sitemap, the icons,
//! Prometheus metrics (on their own port in production), and relays Plausible and the browser
//! Sentry SDK through this origin. This crate adds the pages, their data, the
//! Content-Security-Policy, the `/playground` redirect and the diagnostic pages.

pub mod diagnostics;
pub mod home;
pub mod reverse;

use json_schema_rs_playground::codegen::{self, CodegenReport, CodegenRequest, CodegenSettings};
use json_schema_rs_playground::{Dialect, Report, Request, example, html, validate};
use serde::Serialize;
use webserver_base::TracesSampleRate;
use webserver_base::analytics::{AnalyticsConfig, ENV_SENTRY_BROWSER_DSN};
use webserver_base::axum::Router;
use webserver_base::axum::http::StatusCode;
use webserver_base::axum::http::header::LOCATION;
use webserver_base::axum::routing::get;
use webserver_base::env;
use webserver_base::templates::{
    BaseTemplateData, Fallback, GoddtriffinParams, PageTemplateData, ThemeColor,
};
use webserver_base::webserver::{
    ContentSecurityPolicy, CspMode, FrontendParams, Pages, SecurityHeaders, WebServer,
    WebServerError, WebServerState,
};

/// The site's name.
pub const PROJECT: &str = "json-schema-rs";

/// The default description.
pub const DESCRIPTION: &str = "Every JSON Schema draft ever released, 100% spec compliant: draft 0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12. Validate JSON, generate Rust types, or generate schemas in any of them.";

/// The production origin, the default for [`Settings::base_url`].
pub const BASE_URL: &str = "https://jsonschemars.com";

/// Overrides [`BASE_URL`] (optional).
pub const ENV_BASE_URL: &str = "JSON_SCHEMA_RS_BASE_URL";

/// Where the validator playground lives; `/playground` redirects here.
pub const VALIDATE_PATH: &str = "/playground/validate";

/// Where the codegen playground (schema in, Rust out) lives.
pub const CODEGEN_PATH: &str = "/playground/codegen";

/// Where the reverse codegen playground (Rust in, schema out) lives.
pub const REVERSE_PATH: &str = "/playground/reverse-codegen";

/// The Content-Security-Policy every HTML page is served with. Scripts run only from this
/// origin or with the response's nonce (the layout's inline theme, analytics and Sentry
/// scripts); `'wasm-unsafe-eval'` lets the worker compile the playground's wasm, and nothing
/// else. Cloudflare Web Analytics is the one other origin: Cloudflare injects its beacon script,
/// which reports to `cloudflareinsights.com`. Plausible and Sentry are relayed through this
/// origin, so `'self'` covers them.
pub const CSP_DIRECTIVES: [(&str, &str); 11] = [
    ("default-src", "'self'"),
    (
        "script-src",
        "'self' 'nonce-{nonce}' 'wasm-unsafe-eval' https://static.cloudflareinsights.com",
    ),
    ("style-src", "'self'"),
    ("img-src", "'self' data:"),
    ("font-src", "'self'"),
    ("connect-src", "'self' https://cloudflareinsights.com"),
    ("worker-src", "'self'"),
    ("object-src", "'none'"),
    ("base-uri", "'self'"),
    ("form-action", "'self'"),
    ("manifest-src", "'self'"),
];

/// Everything this site reads from the environment.
///
/// Plain data, so a test builds it directly rather than mutating process-wide environment
/// variables it would share with every other test.
pub struct Settings {
    /// The site's origin, without a trailing slash.
    pub base_url: String,
    /// Which Plausible site this reports to.
    pub analytics: AnalyticsConfig,
    /// The browser Sentry DSN.
    pub sentry_browser_dsn: String,
    /// The share of page loads that send a browser trace.
    pub browser_traces: TracesSampleRate,
}

impl Settings {
    /// Reads `JSON_SCHEMA_RS_BASE_URL` (optional, default [`BASE_URL`]), `WSB_ANALYTICS_ID`
    /// and `WSB_SENTRY_BROWSER_DSN`. Browser traces are off when `WSB_ENVIRONMENT` is `local`.
    ///
    /// # Errors
    ///
    /// [`WebServerError::Env`] if the environment or the browser DSN is unset or blank.
    pub fn from_env() -> Result<Self, WebServerError> {
        let environment: webserver_base::Environment = webserver_base::Environment::from_env()?;
        Ok(Self {
            base_url: env::optional(ENV_BASE_URL).unwrap_or_else(|| String::from(BASE_URL)),
            analytics: AnalyticsConfig::from_env()?,
            sentry_browser_dsn: env::required(ENV_SENTRY_BROWSER_DSN)?,
            browser_traces: if environment.is_local() {
                TracesSampleRate::OFF
            } else {
                TracesSampleRate::BROWSER_DEFAULT
            },
        })
    }
}

/// One dialect selector option.
#[derive(Debug, Clone, Serialize)]
struct DialectOption {
    value: &'static str,
    label: &'static str,
    selected: bool,
}

/// The validator page's data: the example, already validated, so the first paint shows its
/// results. The editors' texts and line numbers are plain text, which the template escapes.
#[derive(Debug, Clone, Serialize)]
struct ValidatePage {
    schema: String,
    schema_name: String,
    instance: String,
    instance_name: String,
    /// The gutter's line numbers, drawn by the server so the gutter is there at first paint.
    schema_lines: String,
    instance_lines: String,
    results: String,
    summary: String,
    status: &'static str,
    timing: String,
    dialects: Vec<DialectOption>,
}

impl ValidatePage {
    fn new(request: &Request) -> Self {
        let report: Report = validate(request);
        let first = |documents: &[json_schema_rs_playground::Document]| {
            documents.first().map_or_else(Default::default, |document| {
                (document.name.clone(), document.text.clone())
            })
        };
        let (schema_name, schema): (String, String) = first(&request.schemas);
        let (instance_name, instance): (String, String) = first(&request.instances);
        Self {
            schema_lines: line_numbers(&schema),
            instance_lines: line_numbers(&instance),
            schema,
            schema_name,
            instance,
            instance_name,
            results: html::render(&report),
            summary: html::summary(&report),
            status: html::status(&report),
            timing: html::timing(&report),
            dialects: dialect_options(request.settings.dialect),
        }
    }
}

/// The dialect selector's options, `selected` chosen.
fn dialect_options(selected: Dialect) -> Vec<DialectOption> {
    Dialect::ALL
        .iter()
        .map(|dialect: &Dialect| DialectOption {
            value: dialect.value(),
            label: dialect.label(),
            selected: *dialect == selected,
        })
        .collect()
}

/// The codegen page's data: the example schema, already generated, so the first paint shows its
/// Rust. The editor's text and line numbers are plain text, which the template escapes; the
/// output is the core's HTML.
#[derive(Debug, Clone, Serialize)]
struct CodegenPage {
    schema: String,
    schema_name: String,
    schema_lines: String,
    output: String,
    summary: String,
    status: &'static str,
    timing: String,
    /// The download's name (empty when nothing was generated).
    file: String,
    dialects: Vec<DialectOption>,
    /// The checkboxes' first state.
    settings: CodegenSettings,
}

impl CodegenPage {
    fn new(request: &CodegenRequest) -> Self {
        let report: CodegenReport = codegen::generate(request);
        let (schema_name, schema): (String, String) = request
            .schemas
            .first()
            .map_or_else(Default::default, |document| {
                (document.name.clone(), document.text.clone())
            });
        let file: String = match &report.outcome {
            codegen::CodegenOutcome::Code { file, .. } => file.clone(),
            _ => String::new(),
        };
        Self {
            schema_lines: line_numbers(&schema),
            schema,
            schema_name,
            output: html::render_codegen(&report),
            summary: html::codegen_summary(&report),
            status: html::codegen_status(&report),
            timing: html::codegen_timing(&report),
            file,
            dialects: dialect_options(request.settings.dialect),
            settings: request.settings,
        }
    }
}

/// The home page's data: the small playground's first view (the full playground's example,
/// already validated), a diagnostic as the CLI prints it and how many there are, the benchmark
/// charts and the compliance table.
#[derive(Debug, Clone, Serialize)]
struct HomePage {
    playground: ValidatePage,
    finding: diagnostics::Finding,
    diagnostics: usize,
    charts: Vec<home::Chart>,
    compliance: home::Compliance,
}

impl HomePage {
    /// # Panics
    ///
    /// When a committed results file is malformed, or the linter no longer reports the example of
    /// `unknown-keyword` (the tests read all three).
    fn new() -> Self {
        Self {
            playground: ValidatePage::new(&example()),
            finding: diagnostics::finding().expect("the linter reports unknown-keyword's example"),
            diagnostics: json_schema_rs::diagnostics::ALL.len(),
            charts: home::charts(home::BENCHMARK_RESULTS)
                .expect("json_schema_rs_benchmark/results.json is the benchmark harness's JSON"),
            compliance: home::compliance(home::DIFFERENTIAL_RESULTS)
                .expect("json_schema_rs_differential/results.md has the per-draft table"),
        }
    }
}

/// The editor gutter's text for `text`: its line numbers, one per line, as `editor.ts` writes them.
pub(crate) fn line_numbers(text: &str) -> String {
    let count: usize = text.bytes().filter(|byte: &u8| *byte == b'\n').count() + 1;
    let mut out: String = (1..=count)
        .map(|line: usize| line.to_string())
        .collect::<Vec<String>>()
        .join("\n");
    // A trailing line keeps the gutter scrollable as far as the textarea, past its scrollbar.
    out.push_str("\n ");
    out
}

/// The site's security headers: webserver-base's strict defaults plus [`CSP_DIRECTIVES`].
#[must_use]
pub fn security_headers() -> SecurityHeaders {
    let policy: ContentSecurityPolicy = CSP_DIRECTIVES.iter().fold(
        ContentSecurityPolicy::new(CspMode::Enforce),
        |policy: ContentSecurityPolicy, (name, value): &(&str, &str)| policy.directive(name, value),
    );
    SecurityHeaders::new().content_security_policy(policy)
}

/// `/playground` sends a permanent redirect (301) to the validator, and every other spelling of
/// a diagnostic's code or name one to its page ([`diagnostics::redirect`]).
fn redirects() -> Router<WebServerState> {
    Router::new()
        .route(
            "/playground",
            get(|| async { (StatusCode::MOVED_PERMANENTLY, [(LOCATION, VALIDATE_PATH)]) }),
        )
        .route(diagnostics::REDIRECT_ROUTE, get(diagnostics::redirect))
}

/// This site, on `server`.
///
/// Takes the server rather than building one, so `main` can pass [`WebServer::from_env`] and a
/// test can pass one with its own [`root_dir`](WebServer::root_dir).
///
/// # Panics
///
/// When a committed harness results file the home page reads is malformed; the tests read both.
#[must_use]
pub fn web_server(server: WebServer, settings: Settings) -> WebServer {
    let pages: Pages = Pages::new()
        .static_page(
            PageTemplateData::new(
                "home",
                "JSON Schema for Rust: every draft ever released",
                "/",
            )
            .extend_scripts(["static/script/home.js"]),
            HomePage::new(),
        )
        .static_page(
            PageTemplateData::new(
                "validate",
                "Validator playground: every JSON Schema draft",
                VALIDATE_PATH,
            )
            .with_description(
                "Validate JSON in your browser against any JSON Schema draft ever released: \
                     draft 0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12. It runs on your device, \
                     not on a server.",
            )
            .extend_scripts(["static/script/playground.js"]),
            ValidatePage::new(&example()),
        )
        .static_page(
            PageTemplateData::new(
                "codegen",
                "Codegen playground: every JSON Schema draft",
                CODEGEN_PATH,
            )
            .with_description(
                "Generate Rust types in your browser from any JSON Schema draft ever \
                     released: draft 0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12. It runs on \
                     your device, not on a server.",
            )
            .extend_scripts(["static/script/codegen.js"]),
            CodegenPage::new(&codegen::example()),
        )
        .static_page(
            PageTemplateData::new(
                "reverse",
                "Reverse codegen playground: every JSON Schema draft",
                REVERSE_PATH,
            )
            .with_description(
                "Generate a JSON Schema from Rust types in your browser, in any draft ever \
                     released: draft 0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12, or OpenAPI \
                     3.0 and 3.1.",
            )
            .extend_scripts(["static/script/reverse.js"]),
            reverse::ReversePage::new(),
        )
        .static_page(PageTemplateData::new("privacy", "Privacy", "/privacy"), ())
        .static_page(PageTemplateData::new("terms", "Terms", "/terms"), ())
        .extend_images([
            "static/image/social/social.png",
            "static/image/maintainer/todd.webp",
        ]);
    let pages: Pages = diagnostics::pages(pages);

    server
        .security_headers(security_headers())
        .merge(redirects())
        .frontend(
            FrontendParams::new(
                BaseTemplateData::goddtriffin(GoddtriffinParams {
                    project: String::from(PROJECT),
                    description: String::from(DESCRIPTION),
                    base_url: settings.base_url,
                    social_image: String::from("static/image/social/social.png"),
                    theme_color: ThemeColor::light_dark("#f6f7f9", "#14161a"),
                    theme_fallback: Fallback::Dark,
                    copyright_start: String::from("1998"),
                    style_sheets: vec![String::from("static/stylesheet/main.css")],
                    scripts: vec![String::from("static/script/site.js")],
                }),
                pages,
                settings.analytics,
                settings.sentry_browser_dsn,
            )
            .with_browser_traces_sample_rate(settings.browser_traces),
        )
}
