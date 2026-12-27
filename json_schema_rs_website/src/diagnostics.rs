//! The diagnostic pages: an index at [`INDEX_PATH`] and one page per entry of
//! [`json_schema_rs::diagnostics::ALL`], at the URL [`Diagnostic::url`] gives, so the CLI and
//! the playground link a page that exists. Each is a static page built at boot from the registry,
//! so a new or retired diagnostic needs no page of its own. Other spellings of a code or name
//! redirect to its page ([`redirect`]).

use json_schema_rs::JsonSchemaSettings;
use json_schema_rs::diagnostics::{
    ALL, Area, Diagnostic, Example, ExampleFile, Lifecycle, Severity, UNKNOWN_KEYWORD,
};
use json_schema_rs::lint::{LintFinding, lint};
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
        Area::Playground => ("Playground", "playground", "09"),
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
    fn new(diagnostic: &Diagnostic) -> Self {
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
    fn new(diagnostics: &[&Diagnostic]) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        for diagnostic in diagnostics {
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
            count: diagnostics.len(),
            groups,
        }
    }
}

/// One text of an example, with its caption.
#[derive(Debug, Clone, Serialize)]
struct Snippet {
    /// HTML.
    caption: String,
    text: &'static str,
    role: Role,
}

/// What a [`Snippet`] is: `diagnostic.hbs` styles its caption by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Role {
    /// What both inputs share: a schema, a file, the command line.
    Context,
    /// The input that reports the diagnostic.
    Failing,
    /// The input that does not.
    Fixed,
}

impl Snippet {
    /// `caption` may hold code spans.
    fn new(role: Role, caption: &str, text: &'static str) -> Self {
        Self {
            caption: inline_html(caption),
            text,
            role,
        }
    }

    /// A file of a command line example.
    fn file(file: &ExampleFile) -> Self {
        Self::new(Role::Context, &format!("`{}`", file.path), file.text)
    }
}

/// The texts of `example`: what both inputs share, then the failing input and the fixed one.
fn snippets(example: Example) -> Vec<Snippet> {
    let (mut shared, reports, failing, accepts, fixed): (
        Vec<Snippet>,
        String,
        &'static str,
        &str,
        &'static str,
    ) = match example {
        Example::Schema { failing, fixed, .. } => (
            Vec::new(),
            "A schema that reports it".to_owned(),
            failing,
            "Fixed",
            fixed,
        ),
        Example::Instance {
            schema,
            failing,
            fixed,
            ..
        } => (
            vec![Snippet::new(Role::Context, "The schema", schema)],
            "An instance it rejects".to_owned(),
            failing,
            "Fixed: an instance it accepts",
            fixed,
        ),
        Example::InstanceText {
            schema,
            failing,
            fixed,
            ..
        } => (
            vec![Snippet::new(Role::Context, "The schema", schema)],
            "An instance it refuses, with `reject_duplicate_keys` on".to_owned(),
            failing,
            "Fixed: an instance it accepts",
            fixed,
        ),
        Example::Rust { failing, fixed, .. } => (
            Vec::new(),
            "Rust source that reports it".to_owned(),
            failing,
            "Fixed",
            fixed,
        ),
        Example::Command {
            files,
            failing,
            fixed,
            ..
        } => (
            files.iter().map(Snippet::file).collect(),
            "A command line that reports it".to_owned(),
            failing,
            "Fixed",
            fixed,
        ),
        Example::File {
            command,
            files,
            path,
            failing,
            fixed,
            ..
        } => {
            let mut shared: Vec<Snippet> =
                vec![Snippet::new(Role::Context, "The command line", command)];
            shared.extend(files.iter().map(Snippet::file));
            (
                shared,
                format!("The `{path}` that reports it"),
                failing,
                "Fixed",
                fixed,
            )
        }
        _ => return Vec::new(),
    };
    shared.push(Snippet::new(Role::Failing, &reports, failing));
    shared.push(Snippet::new(Role::Fixed, accepts, fixed));
    shared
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
    /// HTML.
    fix: String,
    /// The example's texts, or none.
    snippets: Vec<Snippet>,
}

impl DiagnosticPage {
    fn new(diagnostic: &Diagnostic) -> Self {
        let (area, area_anchor, _) = area_names(diagnostic.area);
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
            fix: inline_html(diagnostic.fix()),
            snippets: diagnostic.example().map_or_else(Vec::new, snippets),
        }
    }

    /// The `<title>` (before the site's name) and the meta description: the summary, cut at a
    /// word to at most [`DESCRIPTION_MAX`] characters.
    fn title_and_description(diagnostic: &Diagnostic) -> (String, String) {
        let title: String = format!("{} {}", diagnostic.code, diagnostic.name);
        (title, shorten(&plain(diagnostic.summary), DESCRIPTION_MAX))
    }
}

/// The longest meta description, in characters: about what search results show.
const DESCRIPTION_MAX: usize = 160;

/// `text` if it has at most `max` characters, else its words that fit before `max - 1` and `…`.
fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = String::new();
    for word in text.split(' ') {
        let len: usize = out.chars().count() + usize::from(!out.is_empty()) + word.chars().count();
        if len + 1 > max {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    let trimmed: &str = out.trim_end_matches([',', ';', ':', '.']);
    format!("{trimmed}…")
}

/// A lint finding in the parts `jsonschemars lint` prints
/// (`<severity>[<code>] <name>: <message>`), so a page can link the code.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Finding {
    severity: &'static str,
    code: &'static str,
    name: &'static str,
    path: String,
    /// The finding's location and message.
    message: String,
}

/// What the linter reports for the registry's example of `unknown-keyword`: run, not written
/// down, so the home page shows what the tool really says. `None` if it reports nothing.
pub(crate) fn finding() -> Option<Finding> {
    let Some(Example::Schema { failing, .. }) = UNKNOWN_KEYWORD.example() else {
        return None;
    };
    let schema: serde_json::Value = serde_json::from_str(failing).ok()?;
    let findings: Vec<LintFinding> = lint(&schema, &JsonSchemaSettings::default(), &[]).ok()?;
    let first: &LintFinding = findings.first()?;
    let diagnostic: &Diagnostic = first.rule.diagnostic();
    Some(Finding {
        severity: diagnostic.severity.as_str(),
        code: diagnostic.code,
        name: diagnostic.name,
        path: path(diagnostic),
        message: format!(
            "{}: {}",
            first.location.display_root_or_path(),
            first.message
        ),
    })
}

/// Adds the index and one page per registry entry to `pages`. Each is listed in the sitemap.
#[must_use]
pub fn pages(pages: Pages) -> Pages {
    let pages: Pages = pages.static_page(
        PageTemplateData::new("diagnostics", "Diagnostic codes", INDEX_PATH).with_description(
            "Every error and warning code json-schema-rs, the jsonschemars CLI and the \
             playgrounds report (JSRS01001 and on), by area: what each means and how to \
             fix it.",
        ),
        IndexPage::new(ALL),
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
    use super::{DiagnosticPage, IndexPage, find, inline_html, path, shorten};
    use json_schema_rs::diagnostics::{
        ALL, Area, Diagnostic, Lifecycle, PLAYGROUND_REQUEST_UNREADABLE,
    };
    use serde::Serialize;
    use webserver_base::handlebars::Handlebars;

    /// `page` (a template under `html/pages`) rendered with `app`, with the site's frame
    /// (`base`, `header`, `footer`) left out.
    fn render<T: Serialize>(page: &str, app: &T) -> String {
        let mut handlebars: Handlebars<'_> = Handlebars::new();
        for (name, template) in [("base", "{{> body}}"), ("header", ""), ("footer", "")] {
            handlebars
                .register_partial(name, template)
                .expect("a partial");
        }
        let source: String = std::fs::read_to_string(format!(
            "{}/html/pages/{page}.hbs",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("the page's template");
        handlebars
            .register_template_string(page, source)
            .expect("the page's template parses");
        handlebars
            .render(page, &serde_json::json!({ "app": app }))
            .expect("the page renders")
    }

    /// The first registry entry, in each lifecycle: the registry has no deprecated or removed
    /// entry yet, but its pages must show one.
    fn in_each_lifecycle() -> [Diagnostic; 3] {
        [Lifecycle::Active, Lifecycle::Deprecated, Lifecycle::Removed].map(
            |lifecycle: Lifecycle| {
                let mut diagnostic: Diagnostic = **ALL.first().expect("a registry entry");
                diagnostic.lifecycle = lifecycle;
                diagnostic
            },
        )
    }

    /// The pages' own problems (`static/script/lib/problems.ts`) are the registry's area 09, but for
    /// the one the core reports itself.
    #[test]
    fn the_scripts_problems_are_the_registry_s() {
        let script: String = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/static/script/lib/problems.ts"
        ))
        .expect("the script");
        let expected: Vec<String> = ALL
            .iter()
            .filter(|diagnostic: &&&Diagnostic| diagnostic.area == Area::Playground)
            .filter(|diagnostic: &&&Diagnostic| {
                diagnostic.code != PLAYGROUND_REQUEST_UNREADABLE.code
            })
            .map(|diagnostic: &&Diagnostic| {
                format!(
                    "{{ code: \"{}\", name: \"{}\" }};",
                    diagnostic.code, diagnostic.name
                )
            })
            .collect();
        let actual: Vec<String> = script
            .lines()
            .filter_map(|line: &str| line.split_once(": Problem = "))
            .map(|(_, entry): (&str, &str)| entry.to_string())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_page_shows_its_lifecycle_badge_and_banner_only_when_retired() {
        let expected: Vec<[bool; 4]> = vec![
            [false, false, false, false],
            [true, true, false, false],
            [false, false, true, true],
        ];
        let actual: Vec<[bool; 4]> = in_each_lifecycle()
            .iter()
            .map(|diagnostic: &Diagnostic| {
                let html: String = render("diagnostic", &DiagnosticPage::new(diagnostic));
                [
                    html.contains("diag-badge--deprecated\">deprecated</span>"),
                    html.contains("<p class=\"diag-banner\" role=\"note\">Deprecated:"),
                    html.contains("diag-badge--removed\">removed</span>"),
                    html.contains("<p class=\"diag-banner\" role=\"note\">Removed:"),
                ]
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_index_marks_deprecated_and_removed_entries_and_strikes_only_removed_ones() {
        let diagnostics: [Diagnostic; 3] = in_each_lifecycle();
        let refs: Vec<&Diagnostic> = diagnostics.iter().collect();
        let html: String = render("diagnostics", &IndexPage::new(&refs));
        let expected: Vec<usize> = vec![3, 1, 1, 1, 1, 0];
        let actual: Vec<usize> = [
            "<li class=\"diag-item",
            "<li class=\"diag-item diag-item--deprecated\">",
            "<span class=\"diag-badge diag-badge--deprecated\">deprecated</span>",
            "<li class=\"diag-item diag-item--removed\">",
            "<span class=\"diag-badge diag-badge--removed\">removed</span>",
            "diag-badge--active",
        ]
        .iter()
        .map(|needle: &&str| html.matches(needle).count())
        .collect();
        assert_eq!(expected, actual);
        assert!(html.contains("Each of the 3 codes"), "{html}");
    }

    #[test]
    fn shorten_cuts_at_a_word_and_keeps_short_text() {
        let expected: Vec<&str> = vec!["one two", "one…", "one two…", "one two three"];
        let actual: Vec<String> = vec![
            shorten("one two", 7),
            shorten("one two", 6),
            shorten("one two, three four", 10),
            shorten("one two three", 13),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_page_description_fits_a_search_result() {
        let too_long: Vec<&str> = ALL
            .iter()
            .filter(|d: &&&Diagnostic| {
                DiagnosticPage::title_and_description(d).1.chars().count() > super::DESCRIPTION_MAX
            })
            .map(|d: &&Diagnostic| d.code)
            .collect();
        assert_eq!(Vec::<&str>::new(), too_long);
    }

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
