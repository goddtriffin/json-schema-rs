//! The site, driven through the router `main` serves, without a socket. It serves the built
//! `bin/` (`make website`, which `make test` runs first), so the hashed assets are real.

use json_schema_rs_website::{Settings, VALIDATE_PATH, web_server};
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
const HTML_PAGES: [&str; 4] = ["/", VALIDATE_PATH, "/privacy", "/terms"];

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
    let expected: Vec<Vec<bool>> = vec![vec![true; 4]; 4];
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
