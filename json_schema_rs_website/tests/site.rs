//! The site, driven through the router `main` serves, without a socket. It serves the built
//! `bin/` (`make website`, which `make test` runs first), so the hashed assets are real.

use json_schema_rs_website::{Settings, VALIDATE_PATH, web_server};
use tower::ServiceExt;
use webserver_base::analytics::AnalyticsConfig;
use webserver_base::axum::Router;
use webserver_base::axum::body::{Body, to_bytes};
use webserver_base::axum::http::header::{CONTENT_SECURITY_POLICY, LOCATION};
use webserver_base::axum::http::{HeaderMap, Request, StatusCode};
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

/// Every value of the header `name`, joined: HTML responses carry two Content-Security-Policy
/// headers (webserver-base's `frame-ancestors` one and the site's).
fn header(headers: &HeaderMap, name: &webserver_base::axum::http::HeaderName) -> String {
    headers
        .get_all(name)
        .iter()
        .map(|value| value.to_str().expect("ASCII"))
        .collect::<Vec<&str>>()
        .join(", ")
}

async fn csp() -> String {
    header(get(VALIDATE_PATH).await.headers(), &CONTENT_SECURITY_POLICY)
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
async fn home_code_sample_keeps_its_line_break() {
    let expected: bool = true;
    let actual: bool = text(get("/").await).await.contains(
        "<pre class=\"code\"><code>let schema: Schema = Schema::try_from(&amp;schema_json)?;\njson_schema_rs::validate(&amp;schema, &amp;instance)?;</code></pre>",
    );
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
    for path in ["/", VALIDATE_PATH, "/privacy", "/terms"] {
        actual.push(
            text(get(path).await)
                .await
                .contains("https://www.toddgriffin.me"),
        );
    }
    let expected: Vec<bool> = vec![true; 4];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn every_page_links_the_repository() {
    let mut actual: Vec<bool> = Vec::new();
    for path in ["/", VALIDATE_PATH, "/privacy", "/terms"] {
        actual.push(
            text(get(path).await)
                .await
                .contains("https://github.com/goddtriffin/json-schema-rs"),
        );
    }
    let expected: Vec<bool> = vec![true; 4];
    assert_eq!(expected, actual);
}

#[webserver_base::tokio::test(crate = "webserver_base::tokio")]
async fn stylesheet_resolves() {
    let page: String = text(get("/").await).await;
    let href: &str = page
        .split("href=\"")
        .find(|rest: &&str| rest.starts_with("/static/stylesheet/main."))
        .and_then(|rest: &str| rest.split('"').next())
        .expect("the stylesheet link");
    let expected: StatusCode = StatusCode::OK;
    let actual: StatusCode = get(href).await.status();
    assert_eq!(expected, actual);
}
