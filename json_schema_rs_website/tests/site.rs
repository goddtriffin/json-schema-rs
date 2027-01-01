//! The site, driven through the router `main` serves, without a socket. It serves the built
//! `bin/` (`make website`, which `make test` runs first), so the hashed assets are real.

use json_schema_rs::diagnostics::{ALL, Diagnostic, Example, find};
use json_schema_rs_playground::codegen::{self, CodegenRequest, CodegenSettings};
use json_schema_rs_playground::reverse::{self, ReverseRequest};
use json_schema_rs_playground::{
    Document, Request as ValidateRequest, Settings as ValidateSettings, html, validate,
};
use json_schema_rs_website::reverse::{DIALECTS, EXAMPLES, Generated, SchemaFile};
use json_schema_rs_website::{CODEGEN_PATH, REVERSE_PATH, Settings, VALIDATE_PATH, web_server};
use tower::ServiceExt;
use webserver_base::analytics::AnalyticsConfig;
use webserver_base::axum::Router;
use webserver_base::axum::body::{Body, to_bytes};
use webserver_base::axum::http::header::{
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, LOCATION, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use webserver_base::axum::http::{HeaderMap, HeaderName, Request, StatusCode};
use webserver_base::axum::response::Response;
use webserver_base::webserver::{Shutdown, WebServer};
use webserver_base::{Environment, TracesSampleRate};

const BIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/bin");
/// Well-formed, never contacted: the server only checks its shape.
const DSN: &str = "https://public@sentry.invalid/1";

fn router() -> Router {
    let settings: Settings = Settings {
        base_url: String::from("https://jsonschemars.com"),
        analytics: AnalyticsConfig::disabled(),
        sentry_browser_dsn: String::from(DSN),
        browser_traces: TracesSampleRate::OFF,
    };
    let server: WebServer = WebServer::new("127.0.0.1", 0, Environment::Local).root_dir(BIN);
    web_server(server, settings)
        .into_router(Shutdown::manual())
        .expect("the site builds a router (run `make website` first)")
}

async fn get(uri: &str) -> Response {
    router()
        .oneshot(
            Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("a request"),
        )
        .await
        .expect("a router never fails")
}

async fn text(response: Response) -> String {
    let bytes: webserver_base::axum::body::Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    String::from_utf8(bytes.to_vec()).expect("UTF-8")
}

/// The site's HTML pages.
const HTML_PAGES: [&str; 8] = [
    "/",
    VALIDATE_PATH,
    CODEGEN_PATH,
    REVERSE_PATH,
    "/privacy",
    "/terms",
    "/diagnostics",
    UNKNOWN_KEYWORD,
];

/// One diagnostic's page.
const UNKNOWN_KEYWORD: &str = "/diagnostics/jsrs02001-unknown-keyword";

/// Every value of the header `name`, in order.
fn values(headers: &HeaderMap, name: &HeaderName) -> Vec<String> {
    headers
        .get_all(name)
        .iter()
        .map(|value| value.to_str().expect("ASCII").to_owned())
        .collect()
}

/// The one value of the header `name`.
fn header(headers: &HeaderMap, name: &HeaderName) -> String {
    let mut all: Vec<String> = values(headers, name);
    assert_eq!(1, all.len(), "one {name} header, got {all:?}");
    all.remove(0)
}

/// The validator's one Content-Security-Policy header.
async fn csp() -> String {
    header(get(VALIDATE_PATH).await.headers(), &CONTENT_SECURITY_POLICY)
}

/// The values of the header `name` on every HTML page, one list per page.
async fn on_every_page(name: &HeaderName) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    for path in HTML_PAGES {
        out.push(values(get(path).await.headers(), name));
    }
    out
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_page_is_served() {
    let expected: StatusCode = StatusCode::OK;
    let actual: StatusCode = get("/").await.status();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_playground_is_served() {
    let expected: StatusCode = StatusCode::OK;
    let actual: StatusCode = get(VALIDATE_PATH).await.status();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn privacy_page_is_served() {
    let expected: StatusCode = StatusCode::OK;
    let actual: StatusCode = get("/privacy").await.status();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn terms_page_is_served() {
    let expected: StatusCode = StatusCode::OK;
    let actual: StatusCode = get("/terms").await.status();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn unknown_page_is_not_found() {
    let expected: StatusCode = StatusCode::NOT_FOUND;
    let actual: StatusCode = get("/no-such-page").await.status();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn playground_redirects_permanently() {
    let expected: StatusCode = StatusCode::MOVED_PERMANENTLY;
    let actual: StatusCode = get("/playground").await.status();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn playground_redirects_to_the_validator() {
    let expected: &str = VALIDATE_PATH;
    let actual: String = header(get("/playground").await.headers(), &LOCATION);
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn csp_lets_the_worker_load_from_this_origin_only() {
    let expected: bool = true;
    let actual: bool = csp().await.contains("worker-src 'self'");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn csp_lets_the_worker_compile_wasm() {
    let expected: bool = true;
    let actual: bool = csp().await.contains("'wasm-unsafe-eval'");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn csp_never_allows_eval() {
    let expected: bool = false;
    let actual: bool = csp().await.contains("'unsafe-eval'");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn html_pages_send_one_csp_header() {
    let expected: Vec<usize> = vec![1; HTML_PAGES.len()];
    let actual: Vec<usize> = on_every_page(&CONTENT_SECURITY_POLICY)
        .await
        .iter()
        .map(Vec::len)
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn csp_forbids_framing() {
    let expected: bool = true;
    let actual: bool = csp().await.contains("frame-ancestors 'none'");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn html_pages_forbid_framing_for_old_browsers() {
    let expected: Vec<Vec<String>> = vec![vec![String::from("DENY")]; HTML_PAGES.len()];
    let actual: Vec<Vec<String>> = on_every_page(&X_FRAME_OPTIONS).await;
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn html_pages_send_nosniff() {
    let expected: Vec<Vec<String>> = vec![vec![String::from("nosniff")]; HTML_PAGES.len()];
    let actual: Vec<Vec<String>> = on_every_page(&X_CONTENT_TYPE_OPTIONS).await;
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn html_pages_send_the_referrer_policy() {
    let expected: Vec<Vec<String>> =
        vec![vec![String::from("strict-origin-when-cross-origin")]; HTML_PAGES.len()];
    let actual: Vec<Vec<String>> = on_every_page(&REFERRER_POLICY).await;
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn html_pages_send_the_permissions_policy() {
    let expected: Vec<Vec<String>> = vec![
        vec![String::from(
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
        )];
        HTML_PAGES.len()
    ];
    let actual: Vec<Vec<String>> =
        on_every_page(&HeaderName::from_static("permissions-policy")).await;
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn health_check_sends_nosniff() {
    let expected: Vec<String> = vec![String::from("nosniff")];
    let actual: Vec<String> = values(
        get("/api/v1/health").await.headers(),
        &X_CONTENT_TYPE_OPTIONS,
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn csp_nonce_is_filled_in() {
    let expected: bool = false;
    let actual: bool = csp().await.contains("{nonce}");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn csp_nonce_matches_the_page_scripts() {
    let response: Response = get(VALIDATE_PATH).await;
    let policy: String = header(response.headers(), &CONTENT_SECURITY_POLICY);
    let nonce: String = policy
        .split("'nonce-")
        .nth(1)
        .and_then(|rest: &str| rest.split('\'').next())
        .expect("a nonce")
        .to_owned();
    let expected: bool = true;
    let actual: bool = text(response).await.contains(&format!("nonce=\"{nonce}\""));
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_first_paint_shows_the_example_validated() {
    let expected: bool = true;
    let actual: bool = text(get(VALIDATE_PATH).await)
        .await
        .contains("class=\"result result--");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_first_paint_shows_the_example_errors() {
    let expected: bool = true;
    let actual: bool = text(get(VALIDATE_PATH).await)
        .await
        .contains("class=\"error\"");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_first_paint_shows_the_timing() {
    let expected: bool = true;
    let actual: bool = text(get(VALIDATE_PATH).await)
        .await
        .contains("Compiled in ");
    assert_eq!(expected, actual);
}

/// The text of the first element that opens with `open` and closes with `close`, with the
/// template's HTML escapes undone.
fn element_text(body: &str, open: &str, close: &str) -> String {
    let start: usize = body.find(open).expect("the element") + open.len();
    let length: usize = body[start..].find(close).expect("the element's end");
    body[start..start + length]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#x60;", "`")
        .replace("&#x3D;", "=")
        .replace("&amp;", "&")
}

/// The editor gutter's text for `text`: one number per line, then a trailing blank line.
fn gutter(text: &str) -> String {
    let count: usize = text.matches('\n').count() + 1;
    let numbers: Vec<String> = (1..=count).map(|line: usize| line.to_string()).collect();
    format!("{}\n ", numbers.join("\n"))
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_first_paint_keeps_the_editor_texts_byte_for_byte() {
    let request: json_schema_rs_playground::Request = json_schema_rs_playground::example();
    let body: String = text(get(VALIDATE_PATH).await).await;
    let expected: (String, String) = (
        request.schemas[0].text.clone(),
        request.instances[0].text.clone(),
    );
    let actual: (String, String) = (
        element_text(&body, "aria-label=\"Schema JSON\">", "</textarea>"),
        element_text(&body, "aria-label=\"Instance JSON\">", "</textarea>"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_first_paint_numbers_the_editor_lines_byte_for_byte() {
    let request: json_schema_rs_playground::Request = json_schema_rs_playground::example();
    let body: String = text(get(VALIDATE_PATH).await).await;
    let instance_numbers: usize = body
        .find("id=\"instance-editor\"")
        .expect("the instance editor");
    let expected: (String, String) = (
        gutter(&request.schemas[0].text),
        gutter(&request.instances[0].text),
    );
    let actual: (String, String) = (
        element_text(&body, "<div class=\"editor__numbers\">", "</div>"),
        element_text(
            &body[instance_numbers..],
            "<div class=\"editor__numbers\">",
            "</div>",
        ),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_validate_sample_keeps_its_line_breaks() {
    let expected: bool = true;
    let actual: bool = text(get("/").await).await.contains(
        "<pre class=\"code\"><code>use json_schema_rs::{Schema, validate};\nuse serde_json::json;\n\nlet schema: Schema",
    );
    assert_eq!(expected, actual);
}

/// The README's install block: the lines of the first `sh` block under `## Install`.
fn readme_install() -> String {
    let readme: &str = include_str!("../../README.md");
    let install: &str = readme
        .split_once("## Install")
        .expect("the README's Install section")
        .1;
    let block: &str = install.split_once("```sh\n").expect("its sh block").1;
    block
        .split_once("```")
        .expect("the block's end")
        .0
        .trim_end()
        .to_string()
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_install_lines_match_the_readme() {
    let body: String = text(get("/").await).await;
    let install: usize = body.find("id=\"install\"").expect("the Install section");
    let expected: String = readme_install();
    let actual: String = element_text(&body[install..], "<pre class=\"code\"><code>", "</code>");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_links_docs_crates_and_github() {
    let body: String = text(get("/").await).await;
    let install: usize = body.find("id=\"install\"").expect("the Install section");
    let links: &str = &body[install..];
    let expected: [bool; 3] = [true, true, true];
    let actual: [bool; 3] = [
        links.contains("href=\"https://docs.rs/json-schema-rs\""),
        links.contains("href=\"https://crates.io/crates/json-schema-rs\""),
        links.contains("href=\"https://github.com/goddtriffin/json-schema-rs\""),
    ];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_loads_its_script() {
    let expected: bool = true;
    let actual: bool = text(get("/").await).await.contains("/static/script/home.");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_names_the_hashed_worker_and_wasm() {
    let body: String = text(get("/").await).await;
    let expected: [bool; 2] = [true, true];
    let actual: [bool; 2] = [
        body.contains("data-worker=\"/static/script/core-worker."),
        body.contains("data-wasm=\"/static/wasm/json_schema_rs_playground_bg."),
    ];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_playground_keeps_the_example_texts_byte_for_byte() {
    let request: json_schema_rs_playground::Request = json_schema_rs_playground::example();
    let body: String = text(get("/").await).await;
    let expected: (String, String) = (
        request.schemas[0].text.clone(),
        request.instances[0].text.clone(),
    );
    let actual: (String, String) = (
        element_text(&body, "aria-label=\"Schema JSON\">", "</textarea>"),
        element_text(&body, "aria-label=\"Instance JSON\">", "</textarea>"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_playground_first_paint_shows_the_example_validated() {
    let report: json_schema_rs_playground::Report =
        json_schema_rs_playground::validate(&json_schema_rs_playground::example());
    let body: String = text(get("/").await).await;
    let expected: (String, String) = (
        json_schema_rs_playground::html::summary(&report),
        json_schema_rs_playground::html::render(&report),
    );
    let actual: (String, String) = (
        element_text(
            &body,
            "id=\"mini-summary\" aria-live=\"polite\">",
            "</span>",
        ),
        body.split_once("<div class=\"results\" id=\"mini-results\">")
            .and_then(|(_, rest): (&str, &str)| rest.split_once("</div>\n      </div>\n    </div>"))
            .map(|(results, _): (&str, &str)| results.to_string())
            .expect("the results pane"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_playground_links_the_full_playground() {
    let expected: bool = true;
    let actual: bool = text(get("/").await).await.contains(&format!(
        "<a href=\"{VALIDATE_PATH}\" id=\"mini-open\">Open in the full playground</a>"
    ));
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_has_no_inline_styles() {
    let expected: bool = false;
    let actual: bool = text(get("/").await).await.contains(" style=");
    assert_eq!(expected, actual);
}

/// Each chart's rows on the home page, as (tool, value) pairs in page order.
fn chart_rows(body: &str) -> Vec<Vec<(String, String)>> {
    body.split("<figure class=\"chart\">")
        .skip(1)
        .map(|chart: &str| {
            chart
                .split("<th scope=\"row\" class=\"bars__tool\">")
                .skip(1)
                .map(|row: &str| {
                    let tool: &str = row.split(" <span").next().expect("the tool");
                    let value: String = element_text(row, "<td class=\"bars__value\">", "</td>");
                    (tool.to_string(), value)
                })
                .collect()
        })
        .collect()
}

// These literals are worked out by hand from the committed `json_schema_rs_benchmark/results.json`,
// not by the page's code: regenerating the results (`make benchmark_full`) means redoing them.
#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_chart_numbers_match_the_results_worked_by_hand() {
    // Code to schema (CLI `reverse_codegen`): zod, ts-json-schema-generator and schemars each
    // skip some fixtures, so the means run over the 7 every tool completes. Medians in ms:
    //
    //   fixture                    jsonschemars  schemars
    //   generated/deep-nesting        4.507        3.979
    //   generated/large-array         3.467        3.260
    //   generated/many-defs           7.515        5.613
    //   generated/wide-object         9.994        9.803
    //   massive/data-warehouse        3.827        3.362
    //   medium/user-profile           3.570        3.110
    //   small/config                  3.493        3.114
    //
    // jsonschemars: product 56013.1, 7th root 4.77 ms. schemars: product 23236.5, 7th root
    // 4.20 ms. Fastest first, so schemars leads.
    let expected: Vec<(String, String)> = vec![
        ("schemars".into(), "4.20 ms".into()),
        ("json-schema-rs".into(), "4.77 ms".into()),
    ];
    let rows: Vec<Vec<(String, String)>> = chart_rows(&text(get("/").await).await);
    let actual: Vec<(String, String)> = rows[2].iter().take(2).cloned().collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_chart_fixtures_match_the_results_worked_by_hand() {
    // Validate: jsonschema-valid has no `medium/package-json` cell, so 12 of the 13 fixtures.
    // Code to schema: the 7 fixtures in the table above.
    let expected: Vec<String> = vec![
        "Fixtures: generated/deep-nesting, generated/large-array, generated/many-defs, \
         generated/wide-object, large/api-catalog, large/circleci, massive/data-warehouse, \
         massive/k8s-deployment, medium/geojson, medium/user-profile, small/config, \
         small/prettierrc."
            .into(),
        "Fixtures: generated/deep-nesting, generated/large-array, generated/many-defs, \
         generated/wide-object, massive/data-warehouse, medium/user-profile, small/config."
            .into(),
    ];
    let body: String = text(get("/").await).await;
    let fixtures: Vec<String> = body
        .split("<p class=\"chart__fixtures\">")
        .skip(1)
        .map(|rest: &str| rest.split("</p>").next().expect("the fixtures").to_string())
        .collect();
    let actual: Vec<String> = vec![fixtures[0].clone(), fixtures[2].clone()];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_chart_wins_match_the_results_report() {
    // The outright wins per contested fixture, as `results.md`'s Category winners table counts
    // them: validate (valid) jsonschema-macros 12 / 13; CLI codegen jsonschemars 12 / 13; CLI
    // reverse codegen jsonschemars and schemars 2 each / 13. The rest read off its per-fixture
    // tables (bold cells): validate generated/wide-object has no bold winner; codegen typify on
    // massive/k8s-deployment; reverse codegen schemars on generated/many-defs and
    // massive/data-warehouse, jsonschemars on medium/geojson and medium/package-json, and 9
    // cells without a bold winner.
    let expected: Vec<String> = vec![
        "json-schema-rs is fastest on 0 of 13 fixtures; jsonschema-macros on 12; 1 is a tie."
            .into(),
        "json-schema-rs is fastest on 12 of 13 fixtures; typify on 1.".into(),
        "json-schema-rs is fastest on 2 of 13 fixtures; schemars on 2; 9 are ties.".into(),
    ];
    let body: String = text(get("/").await).await;
    let actual: Vec<String> = body
        .split("<p class=\"chart__wins\">")
        .skip(1)
        .map(|rest: &str| rest.split(" <a ").next().expect("the wins").to_string())
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_charts_flag_only_our_row_as_ours() {
    let expected: Vec<Vec<(String, bool)>> = chart_rows(&text(get("/").await).await)
        .into_iter()
        .map(|rows: Vec<(String, String)>| {
            rows.into_iter()
                .map(|(tool, _): (String, String)| {
                    let ours: bool = tool == "json-schema-rs";
                    (tool, ours)
                })
                .collect()
        })
        .collect();
    let body: String = text(get("/").await).await;
    let actual: Vec<Vec<(String, bool)>> = body
        .split("<figure class=\"chart\">")
        .skip(1)
        .map(|chart: &str| {
            chart
                .split("<tr class=\"")
                .skip(1)
                .map(|row: &str| {
                    let ours: bool = row
                        .split('"')
                        .next()
                        .expect("the class")
                        .split(' ')
                        .any(|class: &str| class == "bars__row--ours");
                    let tool: String = element_text(row, "class=\"bars__tool\">", " <span");
                    (tool, ours)
                })
                .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_chart_wins_link_the_full_results() {
    let body: String = text(get("/").await).await;
    let expected: usize = json_schema_rs_website::home::CHARTS.len();
    let actual: usize = body
        .matches("href=\"https://github.com/goddtriffin/json-schema-rs/blob/main/json_schema_rs_benchmark/results.md#category-winners\" rel=\"noopener\">Full results →</a></p>")
        .count();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_charts_compare_us_with_competitors() {
    let expected: Vec<bool> = vec![true; json_schema_rs_website::home::CHARTS.len()];
    let actual: Vec<bool> = chart_rows(&text(get("/").await).await)
        .iter()
        .map(|rows: &Vec<(String, String)>| {
            rows.len() > 1
                && rows
                    .iter()
                    .any(|(tool, _): &(String, String)| tool == "json-schema-rs")
        })
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_charts_say_lower_is_faster() {
    let body: String = text(get("/").await).await;
    let expected: usize = json_schema_rs_website::home::CHARTS.len();
    let actual: usize = body.matches("Lower is faster.</p>").count();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_links_the_results_it_quotes() {
    let body: String = text(get("/").await).await;
    let expected: [bool; 2] = [true, true];
    let actual: [bool; 2] = [
        body.contains("href=\"https://github.com/goddtriffin/json-schema-rs/blob/main/json_schema_rs_benchmark/results.md\""),
        body.contains("href=\"https://github.com/goddtriffin/json-schema-rs/blob/main/json_schema_rs_differential/results.md\""),
    ];
    assert_eq!(expected, actual);
}

/// The differential results' per-draft rows, as (draft, tests, compliance) read straight from
/// the Markdown table.
fn differential_rows() -> Vec<(String, String, String)> {
    let results: &str = json_schema_rs_website::home::DIFFERENTIAL_RESULTS;
    results
        .split_once("### Our results per draft (non-optional suite)")
        .expect("the per-draft table")
        .1
        .lines()
        .filter(|line: &&str| line.starts_with("| draft"))
        .take_while(|line: &&str| line.starts_with('|'))
        .map(|line: &str| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            (
                cells[1].to_string(),
                cells[2].to_string(),
                cells[3].to_string(),
            )
        })
        .collect()
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_shows_a_diagnostic_as_the_cli_prints_it_and_counts_them_all() {
    let body: String = text(get("/").await).await;
    let section: String = element_text(
        &body,
        "<section class=\"home-section\" aria-labelledby=\"diagnostics\">",
        "</section>",
    );
    // The message is what `jsonschemars lint` prints for `{"type": "string", "minLenght": 3}`.
    let expected: Vec<String> = vec![
        String::from("Every error explained"),
        String::from(
            "Every error and warning has a permanent code, and each code has a page that says \
             what it means and how to fix it. This is what a misspelled minLength \
             gets:",
        ),
        String::from(
            "warning[JSRS02001] unknown-keyword: /minLenght: \"minLenght\" is not a draft \
             2020-12 keyword, so it is ignored; did you mean \"minLength\"?",
        ),
        format!("See all {} codes", ALL.len()),
    ];
    let actual: Vec<String> = strip_tags(&section)
        .lines()
        .map(|line: &str| line.trim().to_owned())
        .filter(|line: &String| !line.is_empty())
        .collect();
    assert_eq!(expected, actual);
}

/// The ten drafts, as every full statement of the claim lists them.
const EVERY_DRAFT: &str = "0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12";

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_and_playground_descriptions_name_every_draft() {
    let paths: [&str; 4] = ["/", VALIDATE_PATH, CODEGEN_PATH, REVERSE_PATH];
    let expected: Vec<(&str, bool)> = paths.map(|path: &str| (path, true)).to_vec();
    let mut actual: Vec<(&str, bool)> = Vec::new();
    for path in paths {
        let body: String = text(get(path).await).await;
        let described: bool = body
            .split("<meta name=\"description\" content=\"")
            .nth(1)
            .and_then(|rest: &str| rest.split('"').next())
            .is_some_and(|description: &str| description.contains(EVERY_DRAFT));
        actual.push((path, described));
    }
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_lead_names_every_draft() {
    let body: String = text(get("/").await).await;
    let expected: bool = true;
    let actual: bool = element_text(&body, "<p class=\"lead\">", "</p>").contains(EVERY_DRAFT);
    assert_eq!(expected, actual);
}

/// A phone breaks the line before the claim, never inside it.
#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_lead_keeps_the_compliance_claim_on_one_line() {
    let body: String = text(get("/").await).await;
    let expected: &str = "Every draft ever released. 100%&nbsp;spec&nbsp;compliant.";
    let actual: String = element_text(&body, "<strong>", "</strong>");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_compliance_comes_from_the_differential_results() {
    let body: String = text(get("/").await).await;
    let expected: Vec<(String, String, String)> = differential_rows()
        .into_iter()
        .map(|(draft, tests, compliance): (String, String, String)| {
            let version: &str = draft.trim_start_matches("draft");
            let name: String = if version.contains('-') {
                version.to_string()
            } else {
                format!("Draft {version}")
            };
            (name, tests, compliance)
        })
        .collect();
    let actual: Vec<(String, String, String)> = body
        .split("<tr><th scope=\"row\">")
        .skip(1)
        .map(|row: &str| {
            let draft: &str = row.split("</th>").next().expect("the draft");
            let cells: Vec<String> = row
                .split("<td class=\"num\">")
                .skip(1)
                .take(2)
                .map(|cell: &str| cell.split("</td>").next().expect("a cell").to_string())
                .collect();
            (draft.to_string(), cells[0].clone(), cells[1].clone())
        })
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_compliance_claims_every_test_only_when_every_draft_passes() {
    let rows: Vec<(String, String, String)> = differential_rows();
    let tests: u32 = rows
        .iter()
        .map(|(_, tests, _): &(String, String, String)| tests.parse::<u32>().expect("a count"))
        .sum();
    let all_pass: bool = rows
        .iter()
        .all(|(_, _, compliance): &(String, String, String)| compliance == "100.00%");
    let expected: bool = all_pass;
    let actual: bool = text(get("/").await)
        .await
        .contains(&format!("Passes every one of the {tests} required tests"));
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_page_loads_the_report_scrubber() {
    let expected: Vec<bool> = vec![true; HTML_PAGES.len()];
    let mut actual: Vec<bool> = Vec::new();
    for path in HTML_PAGES {
        actual.push(text(get(path).await).await.contains("/static/script/site."));
    }
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_loads_its_script() {
    let expected: bool = true;
    let actual: bool = text(get(VALIDATE_PATH).await)
        .await
        .contains("/static/script/playground.");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_names_its_hashed_worker() {
    let expected: bool = true;
    let actual: bool = text(get(VALIDATE_PATH).await)
        .await
        .contains("data-worker=\"/static/script/core-worker.");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_names_its_hashed_wasm() {
    let expected: bool = true;
    let actual: bool = text(get(VALIDATE_PATH).await)
        .await
        .contains("data-wasm=\"/static/wasm/json_schema_rs_playground_bg.");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_page_credits_the_maintainer() {
    let mut actual: Vec<bool> = Vec::new();
    for path in HTML_PAGES {
        actual.push(
            text(get(path).await)
                .await
                .contains("https://www.toddgriffin.me"),
        );
    }
    let expected: Vec<bool> = vec![true; HTML_PAGES.len()];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_page_links_the_repository() {
    let mut actual: Vec<bool> = Vec::new();
    for path in HTML_PAGES {
        actual.push(
            text(get(path).await)
                .await
                .contains("https://github.com/goddtriffin/json-schema-rs"),
        );
    }
    let expected: Vec<bool> = vec![true; HTML_PAGES.len()];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn stylesheet_resolves() {
    let expected: StatusCode = StatusCode::OK;
    let actual: StatusCode = get(&stylesheet_href().await).await.status();
    assert_eq!(expected, actual);
}

/// The hashed stylesheet's path, from the home page's link.
async fn stylesheet_href() -> String {
    let page: String = text(get("/").await).await;
    page.split("href=\"")
        .find(|rest: &&str| rest.starts_with("/static/stylesheet/main."))
        .and_then(|rest: &str| rest.split('"').next())
        .expect("the stylesheet link")
        .to_owned()
}

/// The repository's canonical logo (`assets/logo.svg`). The favicon is a byte-for-byte copy, not
/// a link: webserver-base derives the icon set from `static/image/favicon/favicon.svg`, and the
/// image's build context leaves out `assets/`.
const LOGO: &[u8] = include_bytes!("../../assets/logo.svg");

async fn bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body")
        .to_vec()
}

/// A PNG's width and height, from its IHDR chunk.
fn png_size(png: &[u8]) -> (u32, u32) {
    let be =
        |at: usize| -> u32 { u32::from_be_bytes(png[at..at + 4].try_into().expect("four bytes")) };
    assert_eq!(b"\x89PNG", &png[..4], "a PNG");
    (be(16), be(20))
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_page_links_the_icons() {
    let links: [&str; 4] = [
        "<link rel=\"icon\" href=\"/favicon.svg\" type=\"image/svg+xml\">",
        "<link rel=\"icon\" href=\"/favicon.ico\" sizes=\"32x32\">",
        "<link rel=\"apple-touch-icon\" href=\"/apple-touch-icon.png\">",
        "<link rel=\"manifest\" href=\"/site.webmanifest\">",
    ];
    let mut actual: Vec<Vec<bool>> = Vec::new();
    for path in HTML_PAGES {
        let page: String = text(get(path).await).await;
        actual.push(
            links
                .iter()
                .map(|link: &&str| page.contains(link))
                .collect(),
        );
    }
    let expected: Vec<Vec<bool>> = vec![vec![true; 4]; HTML_PAGES.len()];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn icons_are_served_with_their_content_types() {
    let icons: [(&str, &str); 6] = [
        ("/favicon.svg", "image/svg+xml"),
        ("/favicon.ico", "image/x-icon"),
        ("/apple-touch-icon.png", "image/png"),
        ("/icon-192.png", "image/png"),
        ("/icon-512.png", "image/png"),
        ("/site.webmanifest", "application/manifest+json"),
    ];
    let mut actual: Vec<(&str, StatusCode, String)> = Vec::new();
    for (path, _) in icons {
        let response: Response = get(path).await;
        let status: StatusCode = response.status();
        actual.push((path, status, header(response.headers(), &CONTENT_TYPE)));
    }
    let expected: Vec<(&str, StatusCode, String)> = icons
        .iter()
        .map(|(path, content_type): &(&str, &str)| {
            (*path, StatusCode::OK, String::from(*content_type))
        })
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn icon_pngs_have_their_sizes() {
    let mut actual: Vec<(u32, u32)> = Vec::new();
    for path in ["/apple-touch-icon.png", "/icon-192.png", "/icon-512.png"] {
        actual.push(png_size(&bytes(get(path).await).await));
    }
    let expected: Vec<(u32, u32)> = vec![(180, 180), (192, 192), (512, 512)];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn favicon_is_the_canonical_logo() {
    let expected: &[u8] = LOGO;
    let actual: Vec<u8> = bytes(get("/favicon.svg").await).await;
    assert_eq!(expected, actual.as_slice());
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn manifest_lists_the_app_icons() {
    let manifest: String = text(get("/site.webmanifest").await).await;
    let expected: Vec<bool> = vec![true; 2];
    let actual: Vec<bool> = ["\"src\": \"/icon-192.png\"", "\"src\": \"/icon-512.png\""]
        .iter()
        .map(|src: &&str| manifest.contains(src))
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn header_logo_is_the_hashed_favicon_beside_the_name() {
    let page: String = text(get("/").await).await;
    let logo: &str = page
        .split("<a class=\"bar__logo\"")
        .nth(1)
        .and_then(|rest: &str| rest.split("</a>").next())
        .expect("the header logo link");
    let src: &str = logo
        .split("src=\"")
        .nth(1)
        .and_then(|rest: &str| rest.split('"').next())
        .expect("the logo image");
    assert!(src.starts_with("/static/image/favicon/favicon."), "{src}");
    assert!(
        logo.contains("alt=\"\" width=\"26\" height=\"26\""),
        "{logo}"
    );
    assert!(
        logo.contains("<span class=\"bar__name\">json-schema-rs</span>"),
        "{logo}"
    );
    let response: Response = get(src).await;
    let expected: (StatusCode, String, &[u8]) =
        (StatusCode::OK, String::from("image/svg+xml"), LOGO);
    let status: StatusCode = response.status();
    let content_type: String = header(response.headers(), &CONTENT_TYPE);
    let body: Vec<u8> = bytes(response).await;
    assert_eq!(expected, (status, content_type, body.as_slice()));
}

/// Every open button on the validator page (`data-open="file"` or `"folder"`), whole: from the
/// `<button` that opens it to its `</button>`, in page order: the schema box's pair, then the
/// instance box's. Anything inside the tag, before or after `data-open`, is part of the slice.
fn open_buttons(body: &str, kind: &str) -> Vec<String> {
    let marker: String = format!("data-open=\"{kind}\"");
    body.match_indices(&marker)
        .map(|(at, _): (usize, &str)| {
            let start: usize = body[..at].rfind("<button").expect("the button's start");
            let end: usize =
                at + body[at..].find("</button>").expect("the button's end") + "</button>".len();
            body[start..end].to_string()
        })
        .collect()
}

/// `html` with its tags removed: the text a screen reader reads.
fn strip_tags(html: &str) -> String {
    let mut text: String = String::new();
    let mut in_tag: bool = false;
    for character in html.chars() {
        match character {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => text.push(character),
            _ => {}
        }
    }
    text
}

/// A button's visible label: the text after its icon, without its visually hidden text.
fn open_button_label(button: &str) -> String {
    let label: &str = button
        .rsplit_once("</svg>")
        .map(|(_, label): (&str, &str)| label)
        .expect("the button's icon");
    let visible: String = match label.split_once("<span class=\"visually-hidden\">") {
        Some((before, rest)) => {
            let (_, after): (&str, &str) =
                rest.split_once("</span>").expect("the hidden text's end");
            format!("{before}{after}")
        }
        None => label.to_string(),
    };
    strip_tags(&visible)
}

/// A button's accessible name from its content: all its text, visually hidden or not.
fn open_button_name(button: &str) -> String {
    strip_tags(button)
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_files_buttons_say_open_files() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let expected: Vec<String> = vec![String::from("Open files"); 2];
    let actual: Vec<String> = open_buttons(&body, "file")
        .iter()
        .map(|button: &String| open_button_label(button))
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_folder_buttons_say_open_folder() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let expected: Vec<String> = vec![String::from("Open folder"); 2];
    let actual: Vec<String> = open_buttons(&body, "folder")
        .iter()
        .map(|button: &String| open_button_label(button))
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_open_buttons_have_pane_specific_names() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let expected: Vec<String> = [
        "Open schema files",
        "Open instance files",
        "Open schema folder",
        "Open instance folder",
    ]
    .map(String::from)
    .to_vec();
    let mut buttons: Vec<String> = open_buttons(&body, "file");
    buttons.extend(open_buttons(&body, "folder"));
    let actual: Vec<String> = buttons
        .iter()
        .map(|button: &String| open_button_name(button))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn open_buttons_slice_the_whole_button() {
    let body: &str = concat!(
        "<button type=\"button\" aria-label=\"Upload\" data-open=\"file\"><svg></svg>Open files</button>",
        "<button data-open=\"file\" class=\"icon\"><svg></svg>Open files</button>",
    );
    let expected: Vec<String> = vec![
        String::from(
            "<button type=\"button\" aria-label=\"Upload\" data-open=\"file\"><svg></svg>Open files</button>",
        ),
        String::from("<button data-open=\"file\" class=\"icon\"><svg></svg>Open files</button>"),
    ];
    let actual: Vec<String> = open_buttons(body, "file");
    assert_eq!(expected, actual);
}

#[test]
fn open_button_label_drops_visually_hidden_text() {
    let button: &str = "<button data-open=\"file\"><svg></svg><span>Open <span class=\"visually-hidden\">schema </span>files</span></button>";
    let expected: (String, String) = (
        String::from("Open files"),
        String::from("Open schema files"),
    );
    let actual: (String, String) = (open_button_label(button), open_button_name(button));
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_open_buttons_name_their_pane() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let expected: Vec<bool> = vec![true; 4];
    let titles: [&str; 4] = [
        "title=\"Open schema files\"",
        "title=\"Open instance files\"",
        "title=\"Open a folder of schemas\"",
        "title=\"Open a folder of instances\"",
    ];
    let mut buttons: Vec<String> = open_buttons(&body, "file");
    buttons.extend(open_buttons(&body, "folder"));
    let actual: Vec<bool> = buttons
        .iter()
        .zip(titles)
        .map(|(button, title): (&String, &str)| button.contains(title))
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_open_button_icons_are_decorative_and_themed() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let mut buttons: Vec<String> = open_buttons(&body, "file");
    buttons.extend(open_buttons(&body, "folder"));
    let expected: Vec<(bool, bool, bool)> = vec![(true, true, false); 4];
    let actual: Vec<(bool, bool, bool)> = buttons
        .iter()
        .map(|button: &String| {
            (
                button.contains("<svg") && button.contains("aria-hidden=\"true\""),
                button.contains("stroke=\"currentColor\""),
                // The visible label is the accessible name: no aria-label overrides it.
                button.contains("aria-label="),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_open_buttons_never_say_upload() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let mut buttons: Vec<String> = open_buttons(&body, "file");
    buttons.extend(open_buttons(&body, "folder"));
    let expected: Vec<bool> = vec![false; 4];
    let actual: Vec<bool> = buttons
        .iter()
        .map(|button: &String| button.to_lowercase().contains("upload"))
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_folder_pickers_take_a_directory() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let expected: (usize, usize) = (2, 2);
    let actual: (usize, usize) = (
        body.matches("<input type=\"file\" class=\"file\" accept=\".json,application/json\" multiple hidden>")
            .count(),
        body.matches("<input type=\"file\" class=\"file file--folder\" webkitdirectory multiple hidden>")
            .count(),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_hints_that_files_and_folders_drop() {
    let expected: usize = 2;
    let actual: usize = text(get(VALIDATE_PATH).await)
        .await
        .matches("<span class=\"box__hint\">or drop files and folders</span>")
        .count();
    assert_eq!(expected, actual);
}

// ---- The codegen playground. ----

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_playground_is_served() {
    let expected: StatusCode = StatusCode::OK;
    let actual: StatusCode = get(CODEGEN_PATH).await.status();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_first_paint_shows_the_example_generated_and_highlighted() {
    let expected: bool = true;
    let actual: bool = text(get(CODEGEN_PATH).await)
        .await
        .contains("<span class=\"tok-k\">pub</span> <span class=\"tok-k\">struct</span> <span class=\"tok-t\">Person</span>");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_first_paint_shows_the_timing() {
    let expected: bool = true;
    let actual: bool = text(get(CODEGEN_PATH).await)
        .await
        .contains("Generated in ");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_first_paint_keeps_the_schema_text_byte_for_byte() {
    let request: json_schema_rs_playground::codegen::CodegenRequest =
        json_schema_rs_playground::codegen::example();
    let body: String = text(get(CODEGEN_PATH).await).await;
    let expected: (String, String) = (
        request.schemas[0].text.clone(),
        gutter(&request.schemas[0].text),
    );
    let actual: (String, String) = (
        element_text(&body, "aria-label=\"Schema JSON\">", "</textarea>"),
        element_text(&body, "<div class=\"editor__numbers\">", "</div>"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_download_names_the_example_file() {
    let expected: bool = true;
    let actual: bool = text(get(CODEGEN_PATH).await)
        .await
        .contains("id=\"download\" data-file=\"schema.rs\"");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_settings_start_at_the_library_defaults() {
    // The page reads these rendered states as a shared link's defaults (`readCodegenRequest`), so
    // they must be the library's own `CodeGenSettings::default()`.
    let library: json_schema_rs_playground::codegen::CodegenSettings =
        json_schema_rs_playground::codegen::CodegenSettings::default();
    let body: String = text(get(CODEGEN_PATH).await).await;
    let expected: [bool; 8] = [
        library.self_validating,
        library.constrained_newtypes,
        library.builders,
        library.schema_defaults,
        library.lenient_refs,
        library.lenient_booleans,
        library.lenient_draft3_keywords,
        true,
    ];
    let actual: [bool; 8] = [
        body.contains("id=\"self-validating\" checked"),
        body.contains("id=\"constrained-newtypes\" checked"),
        body.contains("id=\"builders\" checked"),
        body.contains("id=\"schema-defaults\" checked"),
        body.contains("id=\"lenient-refs\" checked"),
        body.contains("id=\"lenient-booleans\" checked"),
        body.contains("id=\"lenient-draft3-keywords\" checked"),
        body.contains("<option value=\"auto\" selected>"),
    ];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn both_playgrounds_have_the_toggles_their_errors_name() {
    let expected: Vec<[bool; 3]> = vec![[true, true, true]; 2];
    let mut actual: Vec<[bool; 3]> = Vec::new();
    for path in [VALIDATE_PATH, CODEGEN_PATH] {
        let body: String = text(get(path).await).await;
        actual.push([
            body.contains("id=\"lenient-refs\"> <span>Lenient <code>$ref</code> spelling"),
            body.contains("id=\"lenient-booleans\"> <span>Lenient booleans"),
            body.contains("id=\"lenient-draft3-keywords\"> <span>Lenient draft-3 keywords"),
        ]);
    }
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn validator_playground_has_the_repeated_key_toggle_off() {
    let body: String = text(get(VALIDATE_PATH).await).await;
    let expected: bool = true;
    let actual: bool = body.contains("id=\"reject-duplicate-keys\"> <span>Reject an instance");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_says_how_files_are_named_and_that_remote_refs_are_not_fetched() {
    let body: String = text(get(CODEGEN_PATH).await).await;
    let expected: (bool, bool) = (true, true);
    let actual: (bool, bool) = (
        body.contains("<code>file:///&lt;name&gt;</code>"),
        body.contains("remote <code>$ref</code>s are not fetched"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_loads_its_script() {
    let expected: bool = true;
    let actual: bool = text(get(CODEGEN_PATH).await)
        .await
        .contains("/static/script/codegen.");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_names_the_hashed_worker_and_wasm() {
    let body: String = text(get(CODEGEN_PATH).await).await;
    let expected: (bool, bool) = (true, true);
    let actual: (bool, bool) = (
        body.contains("data-worker=\"/static/script/core-worker."),
        body.contains("data-wasm=\"/static/wasm/json_schema_rs_playground_bg."),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_page_links_every_tool_in_the_header() {
    let mut expected: Vec<(bool, bool, bool)> = vec![(true, true, true); HTML_PAGES.len()];
    let mut actual: Vec<(bool, bool, bool)> = Vec::new();
    for path in HTML_PAGES {
        let body: String = text(get(path).await).await;
        actual.push((
            body.contains(&format!("<a class=\"bar__tab\" href=\"{VALIDATE_PATH}\"")),
            body.contains(&format!("<a class=\"bar__tab\" href=\"{CODEGEN_PATH}\"")),
            body.contains(&format!("<a class=\"bar__tab\" href=\"{REVERSE_PATH}\"")),
        ));
    }
    expected.truncate(actual.len());
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_header_tab_is_current_only_on_its_page() {
    let tab: String =
        format!("<a class=\"bar__tab\" href=\"{CODEGEN_PATH}\" aria-current=\"page\">");
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        text(get(CODEGEN_PATH).await).await.contains(&tab),
        text(get(VALIDATE_PATH).await).await.contains(&tab),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn header_links_the_diagnostics_apart_from_the_playgrounds_and_marks_them_current() {
    // The link's text after its `href`, on each page: the index is the page, a code's page is in
    // its section, and any other page is neither.
    let expected: Vec<(&str, &str)> = HTML_PAGES
        .iter()
        .map(|path: &&str| {
            let current: &str = match *path {
                "/diagnostics" => " aria-current=\"page\">Diagnostics",
                UNKNOWN_KEYWORD => " aria-current=\"true\">Diagnostics",
                _ => ">Diagnostics",
            };
            (*path, current)
        })
        .collect();
    let mut bodies: Vec<(&str, String)> = Vec::new();
    for path in HTML_PAGES {
        bodies.push((path, text(get(path).await).await));
    }
    let actual: Vec<(&str, &str)> = bodies
        .iter()
        .map(|(path, body): &(&str, String)| {
            let (_, after): (&str, &str) = body
                .split_once("<nav class=\"bar__tabs\" aria-label=\"Playgrounds\">")
                .and_then(|(_, tabs): (&str, &str)| tabs.split_once("</nav>"))
                .expect("the playgrounds' tabs");
            let (_, link): (&str, &str) = after
                .split_once("<a class=\"bar__reference\" href=\"/diagnostics\"")
                .expect("the link, after the tabs");
            (*path, link.split_once("</a>").expect("the link's end").0)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_hero_links_the_codegen_playground() {
    let expected: bool = true;
    let actual: bool = text(get("/").await).await.contains(&format!(
        "<a class=\"button\" href=\"{CODEGEN_PATH}\">Codegen playground</a>"
    ));
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_has_no_inline_styles() {
    let expected: bool = false;
    let actual: bool = text(get(CODEGEN_PATH).await).await.contains(" style=");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_header_tab_is_current_only_on_its_page() {
    let tab: String =
        format!("<a class=\"bar__tab\" href=\"{REVERSE_PATH}\" aria-current=\"page\">");
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        text(get(REVERSE_PATH).await).await.contains(&tab),
        text(get(CODEGEN_PATH).await).await.contains(&tab),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn home_and_codegen_link_the_reverse_playground() {
    let link: String = format!("href=\"{REVERSE_PATH}\"");
    let expected: (bool, bool, bool) = (true, true, true);
    let home: String = text(get("/").await).await;
    let actual: (bool, bool, bool) = (
        home.contains(&format!("<a class=\"button\" {link}>Reverse codegen</a>")),
        home.contains(&format!(
            "<a {link}>schemas it generates from Rust types</a>"
        )),
        text(get(CODEGEN_PATH).await)
            .await
            .contains(&format!("<a {link}>")),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_loads_its_script() {
    let expected: bool = true;
    let actual: bool = text(get(REVERSE_PATH).await)
        .await
        .contains("/static/script/reverse.");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_names_its_own_hashed_worker_and_wasm() {
    // The Rust reader is in its own wasm, so the validator and codegen pages never download it.
    let body: String = text(get(REVERSE_PATH).await).await;
    let expected: (bool, bool, bool) = (true, true, false);
    let actual: (bool, bool, bool) = (
        body.contains("data-worker=\"/static/script/reverse-worker."),
        body.contains("data-wasm=\"/static/wasm/json_schema_rs_playground_reverse_bg."),
        text(get(CODEGEN_PATH).await)
            .await
            .contains("json_schema_rs_playground_reverse_bg"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_has_no_inline_styles() {
    let expected: bool = false;
    let actual: bool = text(get(REVERSE_PATH).await).await.contains(" style=");
    assert_eq!(expected, actual);
}

/// The text of the page's code blocks (`<pre class="code">`), tags removed and entities decoded, in page order.
fn code_texts(body: &str) -> Vec<String> {
    body.split("<pre class=\"code\"")
        .skip(1)
        .filter_map(|part: &str| {
            part.split_once("<code>")
                .and_then(|(_, rest): (&str, &str)| rest.split_once("</code>"))
                .map(|(code, _): (&str, &str)| code)
        })
        .map(|code: &str| {
            let mut plain: String = String::new();
            let mut in_tag: bool = false;
            for character in code.chars() {
                match character {
                    '<' => in_tag = true,
                    '>' if in_tag => in_tag = false,
                    _ if !in_tag => plain.push(character),
                    _ => {}
                }
            }
            plain
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&#x27;", "'")
                .replace("&amp;", "&")
        })
        .filter(|plain: &String| !plain.is_empty())
        .collect()
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_first_paint_shows_the_first_example_generated() {
    // The page's core gives the committed schema for the unedited example, in the default dialect.
    let file: SchemaFile = serde_json::from_str(EXAMPLES[0].schemas).expect("parses");
    let expected: Vec<String> = match file.dialects.get(&DIALECTS[0].to_string()) {
        Some(Generated::Schema(schema)) => {
            vec![serde_json::to_string_pretty(schema).expect("serializes")]
        }
        other => panic!("the first example generates a schema, not {other:?}"),
    };
    let actual: Vec<String> = code_texts(&text(get(REVERSE_PATH).await).await);
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_first_paint_shows_the_timing() {
    let expected: bool = true;
    let actual: bool = text(get(REVERSE_PATH).await)
        .await
        .contains("Generated in ");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_first_paint_keeps_the_source_byte_for_byte() {
    let source: &str = EXAMPLES[0].source;
    let body: String = text(get(REVERSE_PATH).await).await;
    let expected: (String, String) = (source.to_string(), gutter(source));
    let actual: (String, String) = (
        element_text(&body, "aria-label=\"Rust source\">", "</textarea>"),
        element_text(&body, "<div class=\"editor__numbers\">", "</div>"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_example_picker_offers_every_example_with_its_source_first_selected() {
    let body: String = text(get(REVERSE_PATH).await).await;
    let expected: Vec<(String, bool, bool)> = EXAMPLES
        .iter()
        .enumerate()
        .map(|(index, example)| (example.slug.to_string(), index == 0, true))
        .collect();
    let actual: Vec<(String, bool, bool)> = EXAMPLES
        .iter()
        .map(|example| {
            let open: String = format!("<option value=\"{}\"", example.slug);
            let tag: String = body
                .split_once(&open)
                .and_then(|(_, rest): (&str, &str)| rest.split_once('>'))
                .map_or(String::new(), |(attributes, _)| attributes.to_string());
            (
                example.slug.to_string(),
                tag.starts_with(" selected"),
                tag.contains(" data-source=\"") && tag.contains(" data-instance=\""),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn reverse_settings_start_at_the_library_defaults() {
    // The page reads these rendered states as a shared link's defaults (`readReverseRequest`).
    let library: json_schema_rs_playground::reverse::ReverseSettings =
        json_schema_rs_playground::reverse::ReverseSettings::default();
    let body: String = text(get(REVERSE_PATH).await).await;
    let expected: (bool, bool) = (library.inline_subschemas, true);
    let actual: (bool, bool) = (
        body.contains("id=\"inline-subschemas\" checked"),
        body.contains(&format!(
            "<option value=\"{}\" selected>",
            library.dialect.value()
        )),
    );
    assert_eq!(expected, actual);
}

/// The compiled stylesheet, with all whitespace removed so a rule reads the same however Sass
/// formats it.
async fn stylesheet() -> String {
    text(get(&stylesheet_href().await).await)
        .await
        .chars()
        .filter(|c: &char| !c.is_whitespace())
        .collect()
}

/// The declarations of the first rule whose whole selector is `selector`, at or after the first
/// `from` (whitespace removed, as in [`stylesheet`]).
fn declarations<'a>(css: &'a str, from: &str, selector: &str) -> &'a str {
    let mut at: usize = css.find(from).expect("the start of the search");
    let open: String = format!("{selector}{{");
    loop {
        let found: usize = at + css[at..].find(&open).expect("the rule");
        // A rule's own start, not the tail of a longer selector or a list.
        if found == 0 || css[..found].ends_with(['{', '}']) {
            let body: &str = &css[found + open.len()..];
            return &body[..body.find('}').expect("the rule's end")];
        }
        at = found + open.len();
    }
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_footer_keeps_each_sentence_on_one_line() {
    // The playgrounds fill the viewport and have no footer.
    let pages: [&str; 3] = ["/", "/privacy", "/terms"];
    let expected: Vec<bool> = vec![true; pages.len()];
    let mut actual: Vec<bool> = Vec::new();
    for path in pages {
        actual.push(text(get(path).await).await.contains(
            "<span class=\"footer__group\"><a href=\"/privacy\">Privacy</a>. \
             <a href=\"/terms\">Terms</a>.</span>",
        ));
    }
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn footer_groups_never_wrap_inside() {
    let css: String = stylesheet().await;
    let expected: &str = "white-space:nowrap";
    let actual: &str = declarations(&css, "", ".footer__group");
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn hero_buttons_go_two_by_two_then_stack_on_a_phone() {
    let css: String = stylesheet().await;
    let expected: [&str; 2] = [
        "display:grid;grid-template-columns:1fr1fr",
        "grid-template-columns:1fr",
    ];
    let actual: [&str; 2] = [
        declarations(&css, "@media(max-width:599px)", ".cta"),
        declarations(&css, "@media(max-width:379px)", ".cta"),
    ];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn phone_tabs_draw_the_unselected_tab_in_full_contrast_text() {
    let css: String = stylesheet().await;
    let expected: (bool, bool, bool) = (true, false, true);
    let tab: &str = declarations(&css, "", ".phone-tabs__tab");
    let actual: (bool, bool, bool) = (
        tab.contains("color:var(--text)"),
        tab.contains("var(--muted)"),
        tab.contains("min-height:40px"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn codegen_output_shadows_the_edges_it_can_scroll_toward() {
    let css: String = stylesheet().await;
    let expected: (bool, bool) = (true, true);
    let code: &str = declarations(&css, "", ".results--code");
    let actual: (bool, bool) = (
        code.contains("background-attachment:local,local,scroll,scroll"),
        code.contains("background-repeat:repeat-y,repeat-y,no-repeat,no-repeat"),
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn the_diagnostics_index_lists_every_diagnostic() {
    let response: Response = get("/diagnostics").await;
    assert_eq!(StatusCode::OK, response.status());
    let body: String = text(response).await;
    let missing: Vec<String> = ALL
        .iter()
        .map(|d: &&Diagnostic| json_schema_rs_website::diagnostics::path(d))
        .filter(|path: &String| !body.contains(&format!("href=\"{path}\"")))
        .collect();
    assert_eq!(Vec::<String>::new(), missing);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_diagnostic_page_is_canonical_at_the_url_the_library_links() {
    let mut wrong: Vec<String> = Vec::new();
    for diagnostic in ALL {
        let path: String = json_schema_rs_website::diagnostics::path(diagnostic);
        let response: Response = get(&path).await;
        let status: StatusCode = response.status();
        let body: String = text(response).await;
        let canonical: String = format!("<link rel=\"canonical\" href=\"{}\">", diagnostic.url());
        if status != StatusCode::OK || !body.contains(&canonical) || !body.contains(diagnostic.code)
        {
            wrong.push(path);
        }
    }
    assert_eq!(Vec::<String>::new(), wrong);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn a_diagnostic_page_shows_its_fix_and_example() {
    let body: String = text(get("/diagnostics/jsrs04015-min-length").await).await;
    let expected: Vec<bool> = vec![true; 4];
    let actual: Vec<bool> = [
        "<title>JSRS04015 min-length | ",
        "How to fix it",
        "<code>minLength</code>",
        "&quot;abc&quot;",
    ]
    .iter()
    .map(|needle: &&str| body.contains(needle))
    .collect();
    assert_eq!(expected, actual);
}

/// The captions of a page's example, in order.
async fn example_captions(path: &str) -> Vec<String> {
    let body: String = text(get(path).await).await;
    body.split("<p class=\"diag-caption diag-caption--")
        .skip(1)
        .filter_map(|part: &str| part.split("</p>").next())
        .map(|caption: &str| caption.replacen("\">", ": ", 1))
        .collect()
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn a_diagnostic_page_says_what_each_text_of_its_example_is() {
    let expected: [(&str, Vec<&str>); 5] = [
        (
            "/diagnostics/jsrs02001-unknown-keyword",
            vec!["failing: A schema that reports it", "fixed: Fixed"],
        ),
        (
            "/diagnostics/jsrs04015-min-length",
            vec![
                "context: The schema",
                "failing: An instance it rejects",
                "fixed: Fixed: an instance it accepts",
            ],
        ),
        (
            "/diagnostics/jsrs05019-unknown-rust-type",
            vec!["failing: Rust source that reports it", "fixed: Fixed"],
        ),
        (
            "/diagnostics/jsrs03001-codegen-write-failed",
            vec![
                "context: <code>user.json</code>",
                "failing: A command line that reports it",
                "fixed: Fixed",
            ],
        ),
        (
            "/diagnostics/jsrs06018-ref-cycle",
            vec![
                "context: The command line",
                "context: <code>user.json</code>",
                "failing: The <code>schema.json</code> that reports it",
                "fixed: Fixed",
            ],
        ),
    ];
    let mut actual: Vec<(&str, Vec<String>)> = Vec::new();
    for (path, _) in &expected {
        actual.push((path, example_captions(path).await));
    }
    assert_eq!(
        expected
            .map(|(path, captions): (&str, Vec<&str>)| {
                (path, captions.into_iter().map(String::from).collect())
            })
            .to_vec(),
        actual
    );
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn other_spellings_of_a_diagnostic_redirect_permanently_to_its_page() {
    let paths: [&str; 6] = [
        "/diagnostics/JSRS02001",
        "/diagnostics/jsrs02001",
        "/diagnostics/unknown-keyword",
        "/diagnostics/Unknown-Keyword",
        "/diagnostics/jsrs02001-old-name",
        "/diagnostics/JSRS02001-unknown-keyword",
    ];
    let expected: Vec<(StatusCode, String)> =
        vec![(StatusCode::MOVED_PERMANENTLY, String::from(UNKNOWN_KEYWORD)); paths.len()];
    let mut actual: Vec<(StatusCode, String)> = Vec::new();
    for path in paths {
        let response: Response = get(path).await;
        actual.push((response.status(), header(response.headers(), &LOCATION)));
    }
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn an_unknown_diagnostic_is_not_found() {
    let expected: Vec<StatusCode> = vec![StatusCode::NOT_FOUND; 3];
    let mut actual: Vec<StatusCode> = Vec::new();
    for path in [
        "/diagnostics/jsrs99999",
        "/diagnostics/no-such-name",
        "/diagnostics/jsrs020011",
    ] {
        actual.push(get(path).await.status());
    }
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn the_sitemap_lists_every_diagnostic_page_and_no_redirect() {
    let mut body: String = String::new();
    let index: String = text(get("/sitemap.xml").await).await;
    for part in index.split("<loc>").skip(1) {
        let url: &str = part.split("</loc>").next().unwrap_or_default();
        let path: &str = url.trim_start_matches("https://jsonschemars.com");
        body.push_str(&text(get(path).await).await);
    }
    let mut expected: Vec<String> = ALL.iter().map(|d: &&Diagnostic| d.url()).collect();
    expected.push(String::from("https://jsonschemars.com/diagnostics"));
    expected.sort();
    let mut actual: Vec<String> = body
        .split("<loc>")
        .skip(1)
        .filter_map(|part: &str| part.split("</loc>").next())
        .filter(|url: &&str| url.contains("/diagnostics"))
        .map(String::from)
        .collect();
    actual.sort();
    assert_eq!(expected, actual);
}

/// The diagnostic codes `html` shows outside a link to their own page, each with the text around
/// it. What a reader does not see as prose is skipped: scripts, editors, a code page's own
/// heading, and code samples in `pre`.
fn unlinked_codes(html: &str) -> Vec<String> {
    const SKIPPED: [&str; 5] = ["head", "script", "textarea", "h1", "pre"];
    let mut unlinked: Vec<String> = Vec::new();
    let mut href: &str = "";
    let mut skipping: Option<&str> = None;
    // Each piece is a tag and the text after it; text before the first tag has none.
    for (index, piece) in html.split('<').enumerate() {
        let (tag, text): (&str, &str) = if index == 0 {
            ("", piece)
        } else {
            piece.split_once('>').unwrap_or((piece, ""))
        };
        let name: &str = tag.split_whitespace().next().unwrap_or_default();
        if let Some(skipped) = skipping {
            if name.strip_prefix('/') == Some(skipped) {
                skipping = None;
            } else {
                continue;
            }
        } else if let Some(skipped) = SKIPPED.iter().find(|skipped: &&&str| **skipped == name) {
            skipping = Some(skipped);
            continue;
        }
        if name == "a" {
            href = tag
                .split_once("href=\"")
                .and_then(|(_, rest): (&str, &str)| rest.split_once('"'))
                .map_or("", |(href, _): (&str, &str)| href);
        } else if name == "/a" {
            href = "";
        }
        for (at, _) in text.match_indices("JSRS") {
            let page: Option<String> = text
                .get(at..at + "JSRS00000".len())
                .and_then(find)
                .map(json_schema_rs_website::diagnostics::path);
            if page.is_none_or(|page: String| {
                href.trim_start_matches(json_schema_rs_website::BASE_URL) != page
            }) {
                unlinked.push(text.trim().to_owned());
            }
        }
    }
    unlinked
}

#[test]
fn unlinked_codes_reads_links_and_skips_samples() {
    let expected: Vec<&str> = vec!["JSRS02002 plain", "JSRS02001 wrong page", "JSRS after"];
    let actual: Vec<String> = unlinked_codes(
        "<head><title>JSRS02001</title></head><h1>JSRS02001 <i>x</i></h1><pre><b>JSRS02001</b></pre>\
         <a class=\"x\" href=\"/diagnostics/jsrs02001-unknown-keyword\"><code>JSRS02001</code></a>\
         <a href=\"https://jsonschemars.com/diagnostics/jsrs02001-unknown-keyword\">JSRS02001</a>\
         <p>JSRS02002 plain</p>\
         <a href=\"/diagnostics/jsrs02002-other-draft-keyword\">JSRS02001 wrong page</a>JSRS after",
    );
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_page_links_every_code_it_shows() {
    let mut paths: Vec<String> = HTML_PAGES.map(String::from).to_vec();
    paths.extend(
        ALL.iter()
            .map(|d: &&Diagnostic| json_schema_rs_website::diagnostics::path(d)),
    );
    let mut actual: Vec<(String, Vec<String>)> = Vec::new();
    for path in paths {
        let unlinked: Vec<String> = unlinked_codes(&text(get(&path).await).await);
        if !unlinked.is_empty() {
            actual.push((path, unlinked));
        }
    }
    assert_eq!(Vec::<(String, Vec<String>)>::new(), actual);
}

/// The playgrounds' results, on the server and in the worker alike, come from the core: every
/// registry example through the validator and codegen, and Rust with one problem of each kind
/// (an attribute, the generator, the reader, the syntax) through reverse codegen.
#[test]
fn every_playground_result_links_every_code_it_shows() {
    let mut results: Vec<String> = Vec::new();
    for diagnostic in ALL {
        let (schema, instance): (&str, &str) = match diagnostic.example() {
            Some(Example::Schema { failing, .. }) => (failing, "{}"),
            Some(
                Example::Instance {
                    schema, failing, ..
                }
                | Example::InstanceText {
                    schema, failing, ..
                },
            ) => (schema, failing),
            _ => continue,
        };
        let schemas: Vec<Document> = vec![Document::new("schema.json", schema)];
        results.push(html::render(&validate(&ValidateRequest {
            schemas: schemas.clone(),
            instances: vec![Document::new("instance.json", instance)],
            settings: ValidateSettings {
                reject_duplicate_keys: true,
                ..ValidateSettings::default()
            },
            ..ValidateRequest::default()
        })));
        results.push(html::render_codegen(&codegen::generate(&CodegenRequest {
            schemas,
            settings: CodegenSettings::default(),
        })));
    }
    for source in [
        "#[derive(ToJsonSchema)]\n#[json_schema(nope = 1)]\nstruct A { b: u8 }",
        "#[derive(ToJsonSchema)]\nstruct A { b: Unknown }",
        "struct A { b: u8 }",
        "struct A {",
    ] {
        results.push(html::render_reverse(
            &reverse::generate(&ReverseRequest {
                source: source.to_owned(),
                ..ReverseRequest::default()
            }),
            None,
        ));
    }
    results.push(html::unreadable("not a request"));
    let shown: usize = results
        .iter()
        .map(|html: &String| html.matches("class=\"error__code\"").count())
        .sum();
    assert!(shown > 50, "the inputs show problems, got {shown}");
    let actual: Vec<String> = results
        .iter()
        .flat_map(|html: &String| unlinked_codes(html))
        .collect();
    assert_eq!(Vec::<String>::new(), actual);
}
