//! The diagnostic pages: an index at [`INDEX_PATH`] and one page per entry of
//! [`json_schema_rs::diagnostics::ALL`], at the URL [`Diagnostic::url`] gives, so the CLI and
//! the playground link a page that exists. Each is a static page built at boot from the registry,
//! so a new or retired diagnostic needs no page of its own. Other spellings of a code or name
//! redirect to its page ([`redirect`]).

use json_schema_rs::diagnostics::{ALL, Area, Diagnostic, Example, Lifecycle, Severity};
use serde::Serialize;
use webserver_base::axum::extract::{Path, State};
use webserver_base::axum::http::StatusCode;
use webserver_base::axum::http::header::LOCATION;
use webserver_base::axum::response::{IntoResponse, Response};
use webserver_base::templates::PageTemplateData;
use webserver_base::webserver::{Pages, WebServerState};

/// The index of every diagnostic.
pub const INDEX_PATH: &str = "/diagnostics";

/// The route [`redirect`] answers: every other path under [`INDEX_PATH`]. A page's own path is a
/// route of its own, which wins over this pattern.
pub const REDIRECT_ROUTE: &str = "/diagnostics/{slug}";

/// `diagnostic`'s page, the path of [`Diagnostic::url`]: `/diagnostics/jsrs02001-unknown-keyword`.
#[must_use]
pub fn path(diagnostic: &Diagnostic) -> String {
    format!(
        "{INDEX_PATH}/{}-{}",
        diagnostic.code.to_ascii_lowercase(),
        diagnostic.name
    )
}

/// The entry a path segment under [`INDEX_PATH`] names: a code in any case, alone or followed by
/// `-` and anything (the code decides, the name is only for people), or a name in any case.
#[must_use]
pub fn find(slug: &str) -> Option<&'static Diagnostic> {
    let code: Option<&str> = slug.get(..CODE_LENGTH);
    let rest: Option<&str> = slug.get(CODE_LENGTH..);
    ALL.iter().copied().find(|diagnostic: &&Diagnostic| {
        let by_code: bool = code
            .is_some_and(|code: &str| code.eq_ignore_ascii_case(diagnostic.code))
            && rest.is_some_and(|rest: &str| rest.is_empty() || rest.starts_with('-'));
        by_code || slug.eq_ignore_ascii_case(diagnostic.name)
    })
}

/// `JSRS` and five digits.
const CODE_LENGTH: usize = 9;

/// [`REDIRECT_ROUTE`]: a permanent redirect (301) to the page of the entry [`find`] reads from
/// the path, else the site's 404.
pub async fn redirect(State(state): State<WebServerState>, Path(slug): Path<String>) -> Response {
    match find(&slug) {
        Some(diagnostic) => (
            StatusCode::MOVED_PERMANENTLY,
            [(LOCATION, path(diagnostic))],
        )
            .into_response(),
        None => state.not_found(()),
    }
}

/// An area's heading, its anchor on the index, and its two digits.
fn area_names(area: Area) -> (&'static str, &'static str, &'static str) {
    match area {
        Area::Parsing => ("Parsing", "parsing", "01"),
        Area::Lint => ("Lint", "lint", "02"),
        Area::Codegen => ("Codegen", "codegen", "03"),
        Area::Validation => ("Validation", "validation", "04"),
        Area::ReverseCodegen => ("Reverse codegen", "reverse-codegen", "05"),
        Area::Ref => ("$ref, $id and anchors", "ref", "06"),
        Area::Formats => ("Formats", "formats", "07"),
        Area::Cli => ("Command line", "cli", "08"),
    }
}

/// A lifecycle's name.
fn lifecycle_name(lifecycle: Lifecycle) -> &'static str {
    match lifecycle {
        Lifecycle::Active => "active",
        Lifecycle::Deprecated => "deprecated",
        Lifecycle::Removed => "removed",
    }
}

/// `text` as HTML: escaped, with each `` `code` `` span in `<code>`, as the registry writes them.
fn inline_html(text: &str) -> String {
    let mut out: String = String::with_capacity(text.len() + 16);
    for (index, part) in text.split('`').enumerate() {
        let escaped: String = escape(part);
        if index % 2 == 1 {
            out.push_str("<code>");
            out.push_str(&escaped);
            out.push_str("</code>");
        } else {
            out.push_str(&escaped);
        }
    }
    out
}

/// `text` with its HTML special characters escaped.
fn escape(text: &str) -> String {
    let mut out: String = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// `text` without the backticks of its code spans: for the meta description.
fn plain(text: &str) -> String {
    text.replace('`', "")
}

/// One entry, as the index and its page show it.
#[derive(Debug, Clone, Serialize)]
struct Entry {
    code: &'static str,
    name: &'static str,
    path: String,
    severity: &'static str,
    lifecycle: &'static str,
    retired: bool,
    /// HTML: the registry's code spans in `<code>`.
    summary: String,
}

impl Entry {
    fn new(diagnostic: &'static Diagnostic) -> Self {
        Self {
            code: diagnostic.code,
            name: diagnostic.name,
            path: path(diagnostic),
            severity: diagnostic.severity.as_str(),
            lifecycle: lifecycle_name(diagnostic.lifecycle),
            retired: diagnostic.lifecycle != Lifecycle::Active,
            summary: inline_html(diagnostic.summary),
        }
    }
}

/// One area of the index.
#[derive(Debug, Clone, Serialize)]
struct Group {
    title: &'static str,
    anchor: &'static str,
    digits: &'static str,
    entries: Vec<Entry>,
}

/// The index's data: every entry, by area, in code order.
#[derive(Debug, Clone, Serialize)]
struct IndexPage {
    count: usize,
    groups: Vec<Group>,
}

impl IndexPage {
    fn new() -> Self {
        let mut groups: Vec<Group> = Vec::new();
        for diagnostic in ALL {
            let (title, anchor, digits) = area_names(diagnostic.area);
            if groups
                .last()
                .is_none_or(|group: &Group| group.anchor != anchor)
            {
                groups.push(Group {
                    title,
                    anchor,
                    digits,
                    entries: Vec::new(),
                });
            }
            if let Some(group) = groups.last_mut() {
                group.entries.push(Entry::new(diagnostic));
            }
        }
        Self {
            count: ALL.len(),
            groups,
        }
    }
}

/// One text of an example, with its caption.
#[derive(Debug, Clone, Serialize)]
struct Snippet {
    caption: &'static str,
    text: &'static str,
    /// Whether this is the input that reports the diagnostic (else the input it accepts).
    failing: bool,
}

/// One entry's page data.
#[derive(Debug, Clone, Serialize)]
struct DiagnosticPage {
    #[serde(flatten)]
    entry: Entry,
    error: bool,
    area: &'static str,
    area_anchor: &'static str,
    deprecated: bool,
    removed: bool,
    /// How the CLI and the playground print it, before the message.
    label: String,
    /// HTML, or empty.
    fix: String,
    /// The schema an instance example validates against (empty for a schema example).
    example_schema: &'static str,
    snippets: Vec<Snippet>,
}

impl DiagnosticPage {
    fn new(diagnostic: &'static Diagnostic) -> Self {
        let (area, area_anchor, _) = area_names(diagnostic.area);
        let (example_schema, snippets): (&'static str, Vec<Snippet>) = match diagnostic.example {
            Some(Example::Schema { failing, fixed }) => (
                "",
                vec![
                    Snippet {
                        caption: "A schema that reports it",
                        text: failing,
                        failing: true,
                    },
                    Snippet {
                        caption: "Fixed",
                        text: fixed,
                        failing: false,
                    },
                ],
            ),
            Some(Example::Instance {
                schema,
                failing,
                fixed,
            }) => (
                schema,
                vec![
                    Snippet {
                        caption: "An instance it rejects",
                        text: failing,
                        failing: true,
                    },
                    Snippet {
                        caption: "Fixed: an instance it accepts",
                        text: fixed,
                        failing: false,
                    },
                ],
            ),
            _ => ("", Vec::new()),
        };
        Self {
            entry: Entry::new(diagnostic),
            error: diagnostic.severity == Severity::Error,
            area,
            area_anchor,
            deprecated: diagnostic.lifecycle == Lifecycle::Deprecated,
            removed: diagnostic.lifecycle == Lifecycle::Removed,
            label: format!(
                "{}[{}] {}:",
                diagnostic.severity, diagnostic.code, diagnostic.name
            ),
            fix: diagnostic.fix.map_or_else(String::new, inline_html),
            example_schema,
            snippets,
        }
    }

    /// The `<title>` (before the site's name) and the meta description.
    fn title_and_description(diagnostic: &Diagnostic) -> (String, String) {
        let title: String = format!("{} {}", diagnostic.code, diagnostic.name);
        let (area, _, _) = area_names(diagnostic.area);
        let mut description: String = format!(
            "{} {} ({} {}) in json-schema-rs and the jsonschemars CLI: {}",
            diagnostic.code,
            diagnostic.name,
            area.to_lowercase(),
            diagnostic.severity,
            plain(diagnostic.summary),
        );
        if let Some(fix) = diagnostic.fix {
            description.push_str(" Fix: ");
            description.push_str(&plain(fix));
        }
        (title, description)
    }
}

/// Adds the index and one page per registry entry to `pages`. Each is listed in the sitemap.
#[must_use]
pub fn pages(pages: Pages) -> Pages {
    let pages: Pages = pages.static_page(
        PageTemplateData::new("diagnostics", "Diagnostic codes", INDEX_PATH).with_description(
            "Every error and warning code json-schema-rs, the jsonschemars CLI and the \
             playgrounds report (JSRS01001 and on), by area: what each means, an example that \
             triggers it, and how to fix it.",
        ),
        IndexPage::new(),
    );
    ALL.iter()
        .fold(pages, |pages: Pages, diagnostic: &&'static Diagnostic| {
            let (title, description) = DiagnosticPage::title_and_description(diagnostic);
            pages.static_page(
                PageTemplateData::new("diagnostic", title, path(diagnostic))
                    .with_description(description),
                DiagnosticPage::new(diagnostic),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{find, inline_html, path};
    use json_schema_rs::diagnostics::{ALL, Diagnostic};

    #[test]
    fn each_page_is_at_the_url_the_library_links() {
        let expected: Vec<String> = ALL.iter().map(|d: &&Diagnostic| d.url()).collect();
        let actual: Vec<String> = ALL
            .iter()
            .map(|d: &&Diagnostic| format!("{}{}", crate::BASE_URL, path(d)))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn find_reads_a_code_a_code_and_any_name_or_a_name() {
        let expected: Vec<Option<&str>> = vec![
            Some("JSRS02001"),
            Some("JSRS02001"),
            Some("JSRS02001"),
            Some("JSRS02001"),
            Some("JSRS02001"),
            Some("JSRS04015"),
            None,
            None,
            None,
            None,
        ];
        let actual: Vec<Option<&str>> = [
            "JSRS02001",
            "jsrs02001",
            "jsrs02001-unknown-keyword",
            "JsRs02001-whatever",
            "unknown-keyword",
            "min-length",
            "jsrs02001x",
            "jsrs99999",
            "jsrs0200",
            "",
        ]
        .iter()
        .map(|slug: &&str| find(slug).map(|d: &Diagnostic| d.code))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_html_escapes_and_marks_code_spans() {
        let expected: &str = "<code>&lt;a&gt;</code> &amp; <code>b</code>";
        let actual: String = inline_html("`<a>` & `b`");
        assert_eq!(expected, actual);
    }
}
