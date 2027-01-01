use crate::app::{Action, Playground};
use crate::{
    ChosenBy, Dialect, Document, Error, Formats, Outcome, Position, Problem, Report, Request,
    SchemaOutcome, Settings, choose_root, example, html, validate,
};

fn request(schemas: &[(&str, &str)], instances: &[&str], settings: Settings) -> Request {
    Request {
        schemas: schemas
            .iter()
            .map(|(name, text): &(&str, &str)| Document::new(*name, *text))
            .collect(),
        root: None,
        instances: instances
            .iter()
            .enumerate()
            .map(|(index, text): (usize, &&str)| {
                Document::new(format!("instance-{index}.json"), *text)
            })
            .collect(),
        settings,
        demo: false,
    }
}

fn outcome(report: &Report, index: usize) -> &Outcome {
    &report.instances[index].outcome
}

fn is_valid(report: &Report, index: usize) -> bool {
    matches!(outcome(report, index), Outcome::Valid)
}

fn errors(report: &Report, index: usize) -> Vec<Error> {
    match outcome(report, index) {
        Outcome::Invalid { errors, .. } => errors.clone(),
        _ => Vec::new(),
    }
}

fn problems(report: &Report) -> Vec<Problem> {
    match &report.schema {
        SchemaOutcome::Problems { problems } => problems.clone(),
        SchemaOutcome::Ready => Vec::new(),
    }
}

fn forced(dialect: Dialect) -> Settings {
    Settings {
        dialect,
        force_dialect: true,
        formats: Formats::Draft,
        ..Settings::default()
    }
}

const DRAFT_URIS: [(Dialect, &str); 9] = [
    (Dialect::Draft00, "http://json-schema.org/draft-00/schema#"),
    (Dialect::Draft01, "http://json-schema.org/draft-01/schema#"),
    (Dialect::Draft02, "http://json-schema.org/draft-02/schema#"),
    (Dialect::Draft03, "http://json-schema.org/draft-03/schema#"),
    (Dialect::Draft04, "http://json-schema.org/draft-04/schema#"),
    (Dialect::Draft06, "http://json-schema.org/draft-06/schema#"),
    (Dialect::Draft07, "http://json-schema.org/draft-07/schema#"),
    (
        Dialect::Draft201909,
        "https://json-schema.org/draft/2019-09/schema",
    ),
    (
        Dialect::Draft202012,
        "https://json-schema.org/draft/2020-12/schema",
    ),
];

fn minimum_schema(uri: &str) -> String {
    format!(r#"{{"$schema": "{uri}", "type": "object", "properties": {{"n": {{"minimum": 3}}}}}}"#)
}

#[test]
fn every_draft_accepts_a_valid_instance() {
    let expected: Vec<bool> = vec![true; DRAFT_URIS.len()];
    let actual: Vec<bool> = DRAFT_URIS
        .iter()
        .map(|(_, uri): &(Dialect, &str)| {
            is_valid(
                &validate(&request(
                    &[("s.json", &minimum_schema(uri))],
                    &[r#"{"n": 3}"#],
                    Settings::default(),
                )),
                0,
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn every_draft_rejects_an_invalid_instance_at_its_location() {
    let expected: Vec<Vec<String>> = vec![vec!["/n".to_string()]; DRAFT_URIS.len()];
    let actual: Vec<Vec<String>> = DRAFT_URIS
        .iter()
        .map(|(_, uri): &(Dialect, &str)| {
            errors(
                &validate(&request(
                    &[("s.json", &minimum_schema(uri))],
                    &[r#"{"n": 2}"#],
                    Settings::default(),
                )),
                0,
            )
            .into_iter()
            .map(|error: Error| error.instance_location)
            .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn forced_dialect_rejects_a_float_integer_up_to_draft_4_and_accepts_it_later() {
    let expected: Vec<(Dialect, bool)> = vec![
        (Dialect::Draft00, false),
        (Dialect::Draft01, false),
        (Dialect::Draft02, false),
        (Dialect::Draft03, false),
        (Dialect::Draft04, false),
        (Dialect::Draft06, true),
        (Dialect::Draft07, true),
        (Dialect::Draft201909, true),
        (Dialect::Draft202012, true),
    ];
    let actual: Vec<(Dialect, bool)> = DRAFT_URIS
        .iter()
        .map(|(dialect, _): &(Dialect, &str)| {
            let report: Report = validate(&request(
                &[("s.json", r#"{"type": "integer"}"#)],
                &["1.0"],
                forced(*dialect),
            ));
            (*dialect, is_valid(&report, 0))
        })
        .collect();
    assert_eq!(expected, actual);
}

/// The instances `{}`, `{"a": "x"}` and `{"a": "x", "b": 1}` of a schema that says `optional`
/// and `requires`, which only drafts 0 to 2 define.
#[test]
fn forced_drafts_0_to_2_apply_optional_and_requires() {
    let schema: &str = r#"{"properties": {
        "a": {"type": "string", "requires": "b"},
        "b": {"type": "integer", "optional": true}
    }}"#;
    let expected: Vec<(Dialect, [bool; 3])> = DRAFT_URIS
        .iter()
        .map(|(dialect, _): &(Dialect, &str)| {
            let old: bool = matches!(
                dialect,
                Dialect::Draft00 | Dialect::Draft01 | Dialect::Draft02
            );
            (*dialect, [!old, !old, true])
        })
        .collect();
    let actual: Vec<(Dialect, [bool; 3])> = DRAFT_URIS
        .iter()
        .map(|(dialect, _): &(Dialect, &str)| {
            let report: Report = validate(&request(
                &[("s.json", schema)],
                &["{}", r#"{"a": "x"}"#, r#"{"a": "x", "b": 1}"#],
                forced(*dialect),
            ));
            (
                *dialect,
                [0, 1, 2].map(|index: usize| is_valid(&report, index)),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

/// The fragment names a definition with the draft's own delimiter; the error is placed on the
/// definition's line.
#[test]
fn error_through_a_delimited_fragment_of_drafts_0_to_2_is_placed_in_the_schema() {
    let expected: Vec<Vec<Option<u32>>> = vec![vec![Some(3)]; 3];
    let actual: Vec<Vec<Option<u32>>> = [("00", '.'), ("01", '.'), ("02", '/')]
        .iter()
        .map(|(draft, delimiter): &(&str, char)| {
            let schema: String = format!(
                "{{\"$schema\": \"http://json-schema.org/draft-{draft}/schema#\",\n\
                 \"definitions\": {{\"A\": {{\n\
                 \"type\": \"string\"}}}},\n\
                 \"properties\": {{\"a\": {{\"$ref\": \"#definitions{delimiter}A\"}}}}}}"
            );
            errors(
                &validate(&request(
                    &[("s.json", &schema)],
                    &[r#"{"a": 1}"#],
                    Settings::default(),
                )),
                0,
            )
            .into_iter()
            .map(|error: Error| error.schema_at.map(|at: Position| at.line))
            .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn default_dialect_applies_only_without_schema_keyword() {
    let settings: Settings = Settings {
        dialect: Dialect::Draft04,
        force_dialect: false,
        formats: Formats::Draft,
        ..Settings::default()
    };
    let schema: &str =
        r#"{"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "integer"}"#;
    let expected: bool = true;
    let actual: bool = is_valid(
        &validate(&request(&[("s.json", schema)], &["1.0"], settings)),
        0,
    );
    assert_eq!(expected, actual);
}

#[test]
fn format_assertion_setting_rejects_a_bad_email_in_2020_12() {
    let settings: Settings = Settings {
        formats: Formats::Assert,
        ..Settings::default()
    };
    let expected: bool = false;
    let actual: bool = is_valid(
        &validate(&request(
            &[("s.json", r#"{"format": "email"}"#)],
            &[r#""nope""#],
            settings,
        )),
        0,
    );
    assert_eq!(expected, actual);
}

#[test]
fn format_defaults_to_an_annotation_in_2020_12() {
    let expected: bool = true;
    let actual: bool = is_valid(
        &validate(&request(
            &[("s.json", r#"{"format": "email"}"#)],
            &[r#""nope""#],
            Settings::default(),
        )),
        0,
    );
    assert_eq!(expected, actual);
}

const ROOT: &str = r#"{"type": "object", "properties": {"home": {"$ref": "defs/address.json"}, "id": {"$ref": "https://example.com/id.json"}}}"#;
const ADDRESS: &str = r#"{
  "type": "object",
  "required": ["city"]
}"#;
const ID: &str = r#"{"$id": "https://example.com/id.json", "type": "integer"}"#;

fn multi(instances: &[&str]) -> Request {
    request(
        &[
            ("defs/address.json", ADDRESS),
            ("root.json", ROOT),
            ("id.json", ID),
        ],
        instances,
        Settings::default(),
    )
}

#[test]
fn reference_by_relative_file_name_reaches_the_other_document() {
    let expected: Vec<String> = vec!["/home".to_string()];
    let actual: Vec<String> = errors(&validate(&multi(&[r#"{"home": {}}"#])), 0)
        .into_iter()
        .map(|error: Error| error.instance_location)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn reference_by_id_reaches_the_other_document() {
    let expected: Vec<String> = vec!["/id".to_string()];
    let actual: Vec<String> = errors(&validate(&multi(&[r#"{"id": "x"}"#])), 0)
        .into_iter()
        .map(|error: Error| error.instance_location)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn error_through_a_file_reference_points_into_that_file() {
    let expected: Vec<(Option<String>, Option<Position>)> = vec![(
        Some("defs/address.json".to_string()),
        Some(Position { line: 3, column: 3 }),
    )];
    let actual: Vec<(Option<String>, Option<Position>)> =
        errors(&validate(&multi(&[r#"{"home": {}}"#])), 0)
            .into_iter()
            .map(|error: Error| (error.schema_document, error.schema_at))
            .collect();
    assert_eq!(expected, actual);
}

#[test]
fn error_through_an_id_reference_points_into_that_file() {
    let expected: Vec<Option<String>> = vec![Some("id.json".to_string())];
    let actual: Vec<Option<String>> = errors(&validate(&multi(&[r#"{"id": "x"}"#])), 0)
        .into_iter()
        .map(|error: Error| error.schema_document)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn several_instances_get_one_verdict_each() {
    let expected: Vec<bool> = vec![true, false, true];
    let report: Report = validate(&multi(&["{}", r#"{"home": {}}"#, r#"{"id": 1}"#]));
    let actual: Vec<bool> = (0..3)
        .map(|index: usize| is_valid(&report, index))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn root_is_the_one_document_nothing_references() {
    let expected: (Option<String>, ChosenBy) =
        (Some("root.json".to_string()), ChosenBy::Unreferenced);
    let choice = choose_root(&multi(&[]));
    let actual: (Option<String>, ChosenBy) = (choice.name, choice.by);
    assert_eq!(expected, actual);
}

#[test]
fn root_is_a_guess_when_two_documents_are_unreferenced() {
    let expected: (Option<String>, ChosenBy) = (Some("a.json".to_string()), ChosenBy::Guess);
    let choice = choose_root(&request(
        &[("a.json", "{}"), ("b.json", "{}")],
        &[],
        Settings::default(),
    ));
    let actual: (Option<String>, ChosenBy) = (choice.name, choice.by);
    assert_eq!(expected, actual);
}

#[test]
fn root_chosen_by_the_user_wins() {
    let mut chosen: Request = multi(&[]);
    chosen.root = Some("id.json".to_string());
    let expected: (Option<String>, ChosenBy) = (Some("id.json".to_string()), ChosenBy::User);
    let choice = choose_root(&chosen);
    let actual: (Option<String>, ChosenBy) = (choice.name, choice.by);
    assert_eq!(expected, actual);
}

#[test]
fn root_chosen_by_the_user_that_names_no_document_is_ignored() {
    let mut chosen: Request = multi(&[]);
    chosen.root = Some("gone.json".to_string());
    let expected: ChosenBy = ChosenBy::Unreferenced;
    let actual: ChosenBy = choose_root(&chosen).by;
    assert_eq!(expected, actual);
}

#[test]
fn unresolved_reference_is_a_schema_problem_naming_the_reference() {
    let report: Report = validate(&request(
        &[("s.json", r#"{"$ref": "missing.json"}"#)],
        &["1"],
        Settings::default(),
    ));
    let expected: bool = true;
    let actual: bool = problems(&report)
        .iter()
        .any(|problem: &Problem| problem.message.contains("missing.json"));
    assert_eq!(expected, actual);
}

#[test]
fn unresolved_reference_skips_the_instances() {
    let report: Report = validate(&request(
        &[("s.json", r#"{"$ref": "missing.json"}"#)],
        &["1"],
        Settings::default(),
    ));
    let expected: bool = true;
    let actual: bool = matches!(outcome(&report, 0), Outcome::Skipped);
    assert_eq!(expected, actual);
}

#[test]
fn malformed_instance_is_located() {
    let report: Report = validate(&request(
        &[("s.json", "{}")],
        &["{\n  \"a\": tru\n}"],
        Settings::default(),
    ));
    let expected: Option<Position> = Some(Position {
        line: 2,
        column: 11,
    });
    let actual: Option<Position> = match outcome(&report, 0) {
        Outcome::Malformed { problem } => problem.at,
        _ => None,
    };
    assert_eq!(expected, actual);
}

#[test]
fn malformed_instance_message_leaves_the_position_out() {
    let report: Report = validate(&request(&[("s.json", "{}")], &["[1,"], Settings::default()));
    let expected: Option<String> = Some("EOF while parsing a value".to_string());
    let actual: Option<String> = match outcome(&report, 0) {
        Outcome::Malformed { problem } => Some(problem.message.clone()),
        _ => None,
    };
    assert_eq!(expected, actual);
}

#[test]
fn malformed_schema_is_a_located_problem_in_its_document() {
    let report: Report = validate(&request(
        &[("s.json", "{\"type\": }")],
        &["1"],
        Settings::default(),
    ));
    let expected: Vec<(Option<String>, Option<Position>)> = vec![(
        Some("s.json".to_string()),
        Some(Position {
            line: 1,
            column: 10,
        }),
    )];
    let actual: Vec<(Option<String>, Option<Position>)> = problems(&report)
        .into_iter()
        .map(|problem: Problem| (problem.document, problem.at))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn no_schema_is_a_problem() {
    let report: Report = validate(&request(&[], &["1"], Settings::default()));
    let expected: usize = 1;
    let actual: usize = problems(&report).len();
    assert_eq!(expected, actual);
}

#[test]
fn example_breaks_two_rules() {
    let expected: Vec<String> = vec!["/age".to_string(), "/tags".to_string()];
    let mut actual: Vec<String> = errors(&validate(&example()), 0)
        .into_iter()
        .map(|error: Error| error.instance_location)
        .collect();
    actual.sort();
    assert_eq!(expected, actual);
}

#[test]
fn example_errors_point_into_the_schema_through_its_id() {
    let expected: bool = true;
    let actual: bool = errors(&validate(&example()), 0)
        .iter()
        .all(|error: &Error| {
            error.schema_document.as_deref() == Some("schema.json") && error.schema_at.is_some()
        });
    assert_eq!(expected, actual);
}

#[test]
fn errors_are_capped() {
    let schema: &str = r#"{"items": {"type": "string"}}"#;
    let instance: String = format!("[{}]", vec!["1"; crate::MAX_ERRORS + 5].join(","));
    let report: Report = validate(&request(
        &[("s.json", schema)],
        &[&instance],
        Settings::default(),
    ));
    let expected: (usize, bool) = (crate::MAX_ERRORS, true);
    let actual: (usize, bool) = match outcome(&report, 0) {
        Outcome::Invalid { errors, limited } => (errors.len(), *limited),
        _ => (0, false),
    };
    assert_eq!(expected, actual);
}

#[test]
fn rendered_results_escape_document_names() {
    let mut named: Request = request(&[("s.json", "false")], &["1"], Settings::default());
    named.instances[0].name = "<b>.json".to_string();
    let rendered: String = html::render(&validate(&named));
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        rendered.contains("&lt;b&gt;.json"),
        rendered.contains("<b>"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn rendered_error_jumps_to_its_instance_position() {
    let rendered: String = html::render(&validate(&example()));
    let expected: bool = true;
    let actual: bool =
        rendered.contains(r#"data-pane="instance" data-doc="instance.json" data-line="3""#);
    assert_eq!(expected, actual);
}

#[test]
fn summary_counts_errors() {
    let expected: String = "Invalid: 2 errors".to_string();
    let actual: String = html::summary(&validate(&example()));
    assert_eq!(expected, actual);
}

#[test]
fn summary_counts_several_instances() {
    let expected: String = "3 instances: 1 valid, 1 invalid, 1 not JSON".to_string();
    let actual: String = html::summary(&validate(&multi(&["{}", r#"{"home": {}}"#, "{"])));
    assert_eq!(expected, actual);
}

#[test]
fn editing_the_instance_validates_again() {
    let mut playground: Playground = Playground::new(example());
    playground.apply(Action::EditInstance {
        index: 0,
        text: r#"{"name": "Ada", "age": 36}"#.to_string(),
    });
    let expected: bool = true;
    let actual: bool = is_valid(playground.report().expect("the validator"), 0);
    assert_eq!(expected, actual);
}

#[test]
fn every_action_bumps_the_revision() {
    let mut playground: Playground = Playground::new(example());
    playground.apply(Action::ChooseRoot {
        name: "schema.json".to_string(),
    });
    playground.apply(Action::ChooseRoot {
        name: "schema.json".to_string(),
    });
    let expected: serde_json::Value = serde_json::json!(2);
    let actual: serde_json::Value = playground.report_view()["revision"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn actions_are_read_from_their_tagged_json() {
    let expected: Action = Action::SetSettings {
        settings: forced(Dialect::Draft07),
    };
    let actual: Action = serde_json::from_str(
        r#"{"type": "set_settings", "settings": {"dialect": "draft-07", "force_dialect": true, "formats": "draft"}}"#,
    )
    .expect("an action");
    assert_eq!(expected, actual);
}

#[test]
fn timing_shows_one_decimal_under_ten_milliseconds_and_none_above() {
    let mut report: Report = validate(&example());
    report.timing = crate::Timing {
        compile_ms: 0.44,
        validate_ms: 12.6,
    };
    let expected: String = "Compiled in 0.4 ms, validated in 13 ms".to_string();
    let actual: String = html::timing(&report);
    assert_eq!(expected, actual);
}

#[test]
fn exactly_max_errors_is_not_limited() {
    let schema: &str = r#"{"items": {"type": "string"}}"#;
    let instance: String = format!("[{}]", vec!["1"; crate::MAX_ERRORS].join(","));
    let report: Report = validate(&request(
        &[("s.json", schema)],
        &[&instance],
        Settings::default(),
    ));
    let expected: (usize, bool) = (crate::MAX_ERRORS, false);
    let actual: (usize, bool) = match outcome(&report, 0) {
        Outcome::Invalid { errors, limited } => (errors.len(), *limited),
        _ => (0, true),
    };
    assert_eq!(expected, actual);
}

#[test]
fn one_more_than_max_errors_is_limited() {
    let schema: &str = r#"{"items": {"type": "string"}}"#;
    let instance: String = format!("[{}]", vec!["1"; crate::MAX_ERRORS + 1].join(","));
    let report: Report = validate(&request(
        &[("s.json", schema)],
        &[&instance],
        Settings::default(),
    ));
    let expected: (usize, bool) = (crate::MAX_ERRORS, true);
    let actual: (usize, bool) = match outcome(&report, 0) {
        Outcome::Invalid { errors, limited } => (errors.len(), *limited),
        _ => (0, false),
    };
    assert_eq!(expected, actual);
}

/// Definitions whose `oneOf`s refer to each other: a number has two errors, the second with more
/// causes than any machine holds.
#[test]
fn errors_past_the_error_limit_are_limited() {
    let definitions: Vec<String> = (0..20)
        .map(|i: usize| {
            let others: Vec<String> = (0..20)
                .filter(|j: &usize| *j != i)
                .map(|j: usize| format!(r##"{{"$ref": "#/$defs/d{j}"}}"##))
                .collect();
            let others: String = others.join(",");
            format!(r#""d{i}": {{"allOf": [{{"type": "string"}}, {{"oneOf": [{others}]}}]}}"#)
        })
        .collect();
    let schema: String = format!(
        r##"{{"$ref": "#/$defs/d0", "$defs": {{{}}}}}"##,
        definitions.join(",")
    );
    let report: Report = validate(&request(
        &[("s.json", &schema)],
        &["1"],
        Settings::default(),
    ));
    let expected: (Vec<&str>, bool) = (vec!["type", "one-of", "error-limit"], true);
    let actual: (Vec<&str>, bool) = match outcome(&report, 0) {
        Outcome::Invalid { errors, limited } => (
            errors.iter().map(|e: &Error| e.name.as_str()).collect(),
            *limited,
        ),
        _ => (Vec::new(), false),
    };
    assert_eq!(expected, actual);
}

/// `main.json` references `other.json` by an absolute URI that `other.json` declares with
/// `keyword` (`id` or `$id`), under `$schema` `declared` (none when empty).
fn id_keyword_request(keyword: &str, declared: &str, settings: Settings) -> Request {
    let schema: String = if declared.is_empty() {
        String::new()
    } else {
        format!(r#""$schema": "{declared}", "#)
    };
    let other: String = format!(r#"{{{schema}"{keyword}": "http://example.com/other.json"}}"#);
    let main: String = format!(r#"{{{schema}"$ref": "http://example.com/other.json"}}"#);
    request(
        &[("other.json", &other), ("main.json", &main)],
        &["1"],
        settings,
    )
}

#[test]
fn draft4_id_is_an_id_only_in_draft4() {
    let draft4: &str = "http://json-schema.org/draft-04/schema#";
    let expected: Vec<ChosenBy> = vec![
        ChosenBy::Unreferenced,
        ChosenBy::Guess,
        ChosenBy::Guess,
        ChosenBy::Guess,
        ChosenBy::Unreferenced,
    ];
    let actual: Vec<ChosenBy> = [
        id_keyword_request("id", draft4, Settings::default()),
        id_keyword_request("id", "", Settings::default()),
        id_keyword_request(
            "id",
            "http://json-schema.org/draft-06/schema#",
            Settings::default(),
        ),
        id_keyword_request(
            "id",
            "https://json-schema.org/draft/2020-12/schema",
            Settings::default(),
        ),
        id_keyword_request("id", "", forced(Dialect::Draft04)),
    ]
    .iter()
    .map(|request: &Request| choose_root(request).by)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn dollar_id_is_an_id_only_from_draft_6_on() {
    let expected: Vec<ChosenBy> = vec![
        ChosenBy::Guess,
        ChosenBy::Guess,
        ChosenBy::Guess,
        ChosenBy::Guess,
        ChosenBy::Guess,
        ChosenBy::Unreferenced,
        ChosenBy::Unreferenced,
        ChosenBy::Unreferenced,
        ChosenBy::Unreferenced,
        ChosenBy::Guess,
        ChosenBy::Unreferenced,
    ];
    let actual: Vec<ChosenBy> = DRAFT_URIS
        .iter()
        .map(|(_, uri): &(Dialect, &str)| id_keyword_request("$id", uri, Settings::default()))
        .chain([
            id_keyword_request("$id", "", forced(Dialect::Draft04)),
            id_keyword_request(
                "$id",
                "http://json-schema.org/draft-04/schema#",
                forced(Dialect::Draft07),
            ),
        ])
        .map(|request: Request| choose_root(&request).by)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_uri_is_mentioned_only_as_a_whole_uri() {
    let uri: &str = "file:///playground/a.json";
    let expected: Vec<bool> = vec![true, true, true, true, false, false, false, false];
    let actual: Vec<bool> = [
        "file:///playground/a.json",
        "can't resolve file:///playground/a.json#/x",
        "in 'file:///playground/a.json'",
        "missing from file:///playground/a.json.",
        "file:///playground/a.json5",
        "file:///playground/a.json/b",
        "file:///playground/a.json.bak",
        "file:///playground/a.jsonx and more",
    ]
    .iter()
    .map(|message: &&str| crate::mentions(message, uri))
    .collect();
    assert_eq!(expected, actual);
}

fn invalid_instances(count: usize, errors_each: usize) -> Request {
    let instance: String = format!("[{}]", vec!["1"; errors_each].join(","));
    let instances: Vec<&str> = vec![instance.as_str(); count];
    request(
        &[("s.json", r#"{"items": {"type": "string"}}"#)],
        &instances,
        Settings::default(),
    )
}

#[test]
fn rendered_errors_are_capped_across_instances() {
    let rendered: String = html::render(&validate(&invalid_instances(12, crate::MAX_ERRORS)));
    let expected: (usize, bool) = (html::MAX_RENDERED, true);
    let actual: (usize, bool) = (
        rendered
            .matches("<li class=\"error\"><p class=\"error__message\">")
            .count(),
        rendered.contains("2 more instances not listed"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn rendered_errors_cut_mid_instance_say_how_many_are_left() {
    let rendered: String = html::render(&validate(&invalid_instances(11, 95)));
    let expected: (usize, bool, bool) = (html::MAX_RENDERED, true, false);
    let actual: (usize, bool, bool) = (
        rendered
            .matches("<li class=\"error\"><p class=\"error__message\">")
            .count(),
        rendered.contains("45 more errors not listed"),
        rendered.contains("not listed; the summary"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn rendered_errors_under_the_cap_are_all_listed() {
    let rendered: String = html::render(&validate(&invalid_instances(3, 5)));
    let expected: (usize, bool) = (15, false);
    let actual: (usize, bool) = (
        rendered
            .matches("<li class=\"error\"><p class=\"error__message\">")
            .count(),
        rendered.contains("not listed"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn unreadable_boot_says_so_instead_of_showing_the_example() {
    let playground: Playground = Playground::from_boot(&serde_json::json!({"schemas": 1}));
    let view: serde_json::Value = playground.report_view();
    let expected: (String, String, bool, bool) = (
        "Could not read the documents".to_string(),
        "problem".to_string(),
        true,
        false,
    );
    let actual: (String, String, bool, bool) = (
        view["summary"].as_str().unwrap_or_default().to_string(),
        view["status"].as_str().unwrap_or_default().to_string(),
        view["html"]
            .as_str()
            .unwrap_or_default()
            .contains(">[JSRS09005] playground-request-unreadable</a>: "),
        view["html"]
            .as_str()
            .unwrap_or_default()
            .contains("instance.json"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn readable_boot_validates_its_request() {
    let boot: serde_json::Value = serde_json::to_value(example()).expect("a request");
    let expected: String = "Invalid: 2 errors".to_string();
    let actual: String = Playground::from_boot(&boot).report_view()["summary"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(expected, actual);
}

#[test]
fn loading_after_an_unreadable_boot_shows_results() {
    let mut playground: Playground = Playground::from_boot(&serde_json::json!(null));
    playground.apply(Action::Load { request: example() });
    let expected: String = "Invalid: 2 errors".to_string();
    let actual: String = playground.report_view()["summary"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(expected, actual);
}

#[test]
fn unknown_dialect_is_not_a_settings_action() {
    let expected: bool = true;
    let actual: bool = serde_json::from_str::<Action>(
        r#"{"type": "set_settings", "settings": {"dialect": "draft-99", "formats": "draft"}}"#,
    )
    .is_err();
    assert_eq!(expected, actual);
}

#[test]
fn rendered_error_separates_its_instance_and_schema_places() {
    let rendered: String = html::render(&validate(&example()));
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        rendered.contains("</button> <button") || rendered.contains("</button> <span"),
        rendered.contains("</button><button") || rendered.contains("</button><span"),
    );
    assert_eq!(expected, actual);
}

const BOM: &str = "\u{FEFF}";

fn with_bom(text: &str) -> String {
    format!("{BOM}{text}")
}

/// Each error's instance location, instance position and schema position.
type Places = Vec<(String, Option<Position>, Option<Position>)>;

/// Each instance's error places, or the malformed problem's position.
fn verdicts(report: &Report) -> Vec<Result<Places, Option<Position>>> {
    (0..report.instances.len())
        .map(|index: usize| match outcome(report, index) {
            Outcome::Malformed { problem } => Err(problem.at),
            _ => Ok(errors(report, index)
                .into_iter()
                .map(|error: Error| (error.instance_location, error.at, error.schema_at))
                .collect()),
        })
        .collect()
}

/// A position as the editor counts it in the text with a leading BOM: one more UTF-16 column on
/// the first line, the BOM's.
fn after_bom(position: Option<Position>) -> Option<Position> {
    position.map(|position: Position| Position {
        line: position.line,
        column: if position.line == 1 {
            position.column + 1
        } else {
            position.column
        },
    })
}

#[test]
fn schema_and_instance_with_a_bom_validate_like_the_documents_without_it() {
    let schema: &str = "{\"properties\": {\"n\": {\"minimum\": 3}}}";
    let instances: [&str; 3] = ["{\"n\": 1}", "{\n  \"n\": 1\n}", "{\"n\": 5}"];
    for (index, instance) in instances.iter().enumerate() {
        let plain: Report = validate(&request(
            &[("s.json", schema)],
            &[instance],
            Settings::default(),
        ));
        let bom: Report = validate(&request(
            &[("s.json", &with_bom(schema))],
            &[&with_bom(instance)],
            Settings::default(),
        ));
        let expected: Vec<(bool, Places)> = vec![(
            is_valid(&plain, 0),
            errors(&plain, 0)
                .into_iter()
                .map(|error: Error| {
                    (
                        error.instance_location,
                        after_bom(error.at),
                        after_bom(error.schema_at),
                    )
                })
                .collect(),
        )];
        let actual: Vec<(bool, Places)> = vec![(
            is_valid(&bom, 0),
            errors(&bom, 0)
                .into_iter()
                .map(|error: Error| (error.instance_location, error.at, error.schema_at))
                .collect(),
        )];
        assert_eq!(expected, actual, "instance {index}");
        assert_eq!(index == 2, is_valid(&bom, 0), "instance {index}");
        assert_eq!(0, problems(&bom).len(), "instance {index}");
    }
}

#[test]
fn bom_in_one_pane_only_is_skipped_in_either() {
    let schema: &str = "{\"type\": \"string\"}";
    let expected: Vec<bool> = vec![true, false, true, false];
    let actual: Vec<bool> = [
        (with_bom(schema), "\"a\"".to_string()),
        (with_bom(schema), "1".to_string()),
        (schema.to_string(), with_bom("\"a\"")),
        (schema.to_string(), with_bom("1")),
    ]
    .iter()
    .map(|(schema, instance): &(String, String)| {
        let report: Report = validate(&request(
            &[("s.json", schema)],
            &[instance],
            Settings::default(),
        ));
        assert_eq!(0, problems(&report).len());
        assert!(!matches!(outcome(&report, 0), Outcome::Malformed { .. }));
        is_valid(&report, 0)
    })
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn malformed_instance_with_a_bom_is_located_where_the_editor_shows_it() {
    let cases: [&str; 3] = ["{\"a\": tru}", "{\n  \"a\": tru\n}", "[1,"];
    for text in cases {
        let plain: Report = validate(&request(&[("s.json", "{}")], &[text], Settings::default()));
        let bom: Report = validate(&request(
            &[("s.json", "{}")],
            &[&with_bom(text)],
            Settings::default(),
        ));
        let expected = verdicts(&plain)
            .into_iter()
            .map(|verdict| verdict.map_err(after_bom))
            .collect::<Vec<_>>();
        let actual = verdicts(&bom);
        assert_eq!(expected, actual, "{text}");
        assert!(
            matches!(outcome(&bom, 0), Outcome::Malformed { .. }),
            "{text}"
        );
    }
}

#[test]
fn malformed_schema_with_a_bom_is_located_where_the_editor_shows_it() {
    let report: Report = validate(&request(
        &[("s.json", &with_bom("{\"type\": }"))],
        &["1"],
        Settings::default(),
    ));
    let expected: Vec<(Option<String>, Option<Position>)> = vec![(
        Some("s.json".to_string()),
        Some(Position {
            line: 1,
            column: 11,
        }),
    )];
    let actual: Vec<(Option<String>, Option<Position>)> = problems(&report)
        .into_iter()
        .map(|problem: Problem| (problem.document, problem.at))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn only_one_leading_bom_is_skipped() {
    let texts: [String; 4] = [
        with_bom(&with_bom("{}")),
        format!(" {BOM}{{}}"),
        BOM.to_string(),
        format!("{{}}{BOM}"),
    ];
    for text in &texts {
        let report: Report = validate(&request(&[("s.json", "{}")], &[text], Settings::default()));
        assert!(
            matches!(outcome(&report, 0), Outcome::Malformed { .. }),
            "{text:?}"
        );
        let report: Report = validate(&request(&[("s.json", text)], &["1"], Settings::default()));
        assert_eq!(1, problems(&report).len(), "{text:?}");
    }
}

#[test]
fn referenced_document_with_a_bom_is_not_the_root() {
    let expected: (Option<String>, ChosenBy) =
        (Some("root.json".to_string()), ChosenBy::Unreferenced);
    let choice = choose_root(&request(
        &[
            ("defs/address.json", &with_bom(ADDRESS)),
            ("root.json", &with_bom(ROOT)),
            ("id.json", &with_bom(ID)),
        ],
        &[],
        Settings::default(),
    ));
    let actual: (Option<String>, ChosenBy) = (choice.name, choice.by);
    assert_eq!(expected, actual);
}

#[test]
fn error_through_a_reference_into_a_document_with_a_bom_points_into_it() {
    let report: Report = validate(&request(
        &[
            ("defs/address.json", &with_bom(ADDRESS)),
            ("root.json", &with_bom(ROOT)),
            ("id.json", &with_bom(ID)),
        ],
        &[&with_bom(r#"{"home": {}}"#), &with_bom(r#"{"id": "x"}"#)],
        Settings::default(),
    ));
    let expected: Vec<Vec<(Option<String>, Option<Position>)>> = vec![
        vec![(
            Some("defs/address.json".to_string()),
            Some(Position { line: 3, column: 3 }),
        )],
        vec![(
            Some("id.json".to_string()),
            Some(Position {
                line: 1,
                column: 41,
            }),
        )],
    ];
    let actual: Vec<Vec<(Option<String>, Option<Position>)>> = (0..2)
        .map(|index: usize| {
            errors(&report, index)
                .into_iter()
                .map(|error: Error| (error.schema_document, error.schema_at))
                .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn ref_with_angle_brackets_names_the_lenient_refs_toggle() {
    let expected: Vec<String> = vec![
        "$ref \"#/$defs/A<B>\" at root is not a valid URI reference (unexpected character at index 9): it holds characters a URI may not hold; turn on Settings > Lenient $ref spelling to read it as \"#/$defs/A%3CB%3E\"".to_string(),
    ];
    let actual: Vec<String> = problems(&validate(&request(
        &[(
            "s.json",
            r##"{"$defs": {"A<B>": {"type": "string"}}, "$ref": "#/$defs/A<B>"}"##,
        )],
        &[r#""a""#],
        Settings::default(),
    )))
    .into_iter()
    .map(|problem: Problem| problem.message)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn lenient_refs_toggle_resolves_ref_with_angle_brackets() {
    let settings: Settings = Settings {
        lenient_refs: true,
        ..Settings::default()
    };
    let expected: bool = false;
    let actual: bool = is_valid(
        &validate(&request(
            &[(
                "s.json",
                r##"{"$defs": {"A<B>": {"type": "string"}}, "$ref": "#/$defs/A<B>"}"##,
            )],
            &["1"],
            settings,
        )),
        0,
    );
    assert_eq!(expected, actual);
}

#[test]
fn draft4_boolean_subschema_names_the_lenient_booleans_toggle() {
    let expected: Vec<String> = vec![
        "invalid \"properties\" value {\"a\":false} at root: expected an object whose values are schemas (objects); boolean schemas came in draft 6: turn on Settings > Lenient booleans to read true as {} and false as {\"not\": {}}".to_string(),
    ];
    let actual: Vec<String> = problems(&validate(&request(
        &[(
            "s.json",
            r#"{"$schema": "http://json-schema.org/draft-04/schema#", "properties": {"a": false}}"#,
        )],
        &[r#"{"a": 1}"#],
        Settings::default(),
    )))
    .into_iter()
    .map(|problem: Problem| problem.message)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn draft3_keyword_with_a_wrong_value_is_a_problem() {
    let expected: Vec<(String, String)> = vec![(
        "JSRS01003".to_string(),
        "invalid \"divisibleBy\" value -1 at root: expected a number strictly greater than 0"
            .to_string(),
    )];
    let actual: Vec<(String, String)> = problems(&validate(&request(
        &[(
            "s.json",
            r#"{"$schema": "http://json-schema.org/draft-03/schema#", "divisibleBy": -1}"#,
        )],
        &["1"],
        Settings::default(),
    )))
    .into_iter()
    .map(|problem: Problem| (problem.code, problem.message))
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn lenient_booleans_toggle_reads_false_as_a_schema() {
    let settings: Settings = Settings {
        lenient_booleans: true,
        ..Settings::default()
    };
    let expected: bool = false;
    let actual: bool = is_valid(
        &validate(&request(
            &[(
                "s.json",
                r#"{"$schema": "http://json-schema.org/draft-04/schema#", "properties": {"a": false}}"#,
            )],
            &[r#"{"a": 1}"#],
            settings,
        )),
        0,
    );
    assert_eq!(expected, actual);
}

#[test]
fn lenient_draft3_keywords_toggle_applies_a_draft_4_keyword() {
    let expected: [bool; 2] = [true, false];
    let actual: [bool; 2] = [false, true].map(|lenient_draft3_keywords: bool| {
        is_valid(
            &validate(&request(
                &[(
                    "s.json",
                    r#"{"$schema": "http://json-schema.org/draft-03/schema#", "allOf": [{"type": "string"}]}"#,
                )],
                &["5"],
                Settings {
                    lenient_draft3_keywords,
                    ..Settings::default()
                },
            )),
            0,
        )
    });
    assert_eq!(expected, actual);
}

#[test]
fn demo_problems_send_the_reader_to_the_full_playground() {
    let message = |schema: &str| -> Vec<String> {
        let request: Request = Request {
            demo: true,
            ..request(&[("s.json", schema)], &["1"], Settings::default())
        };
        problems(&validate(&request))
            .into_iter()
            .map(|problem: Problem| problem.message)
            .collect()
    };
    let expected: [Vec<String>; 2] = [
        vec!["$ref \"#/$defs/A<B>\" at root is not a valid URI reference (unexpected character at index 9): it holds characters a URI may not hold; open the full playground and turn on Settings > Lenient $ref spelling to read it as \"#/$defs/A%3CB%3E\"".to_string()],
        vec!["invalid \"not\" value true at root: expected a schema (an object); boolean schemas came in draft 6: open the full playground and turn on Settings > Lenient booleans to read true as {} and false as {\"not\": {}}".to_string()],
    ];
    let actual: [Vec<String>; 2] = [
        message(r##"{"$defs": {"A<B>": {}}, "$ref": "#/$defs/A<B>"}"##),
        message(r#"{"$schema": "http://json-schema.org/draft-04/schema#", "not": true}"#),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_file_referenced_by_its_unencoded_name_is_not_the_root() {
    let request: Request = request(
        &[
            ("my defs.json", r#"{"type": "string"}"#),
            ("s.json", r#"{"$ref": "my defs.json"}"#),
        ],
        &["1"],
        Settings {
            lenient_refs: true,
            ..Settings::default()
        },
    );
    let expected: (Option<String>, ChosenBy, bool) =
        (Some("s.json".to_string()), ChosenBy::Unreferenced, false);
    let root = choose_root(&request);
    let actual: (Option<String>, ChosenBy, bool) =
        (root.name, root.by, is_valid(&validate(&request), 0));
    assert_eq!(expected, actual);
}

#[test]
fn schema_with_a_key_given_twice_is_a_problem_at_the_second() {
    let texts: [&str; 4] = [
        "{\"type\": \"string\",\n \"type\": \"number\"}",
        "{\"properties\": {\"a\": {},\n \"a\": {}}}",
        "{\"x-a\": {\"a\": 1,\n \"a\": 2}}",
        "{\"$defs\": {\"a\": {},\n \"\\u0061\": {}}}",
    ];
    let expected: Vec<(String, Option<Position>)> = [("type", 7), ("a", 4), ("a", 4), ("a", 9)]
        .map(|(key, column): (&str, u32)| {
            (
                format!("duplicate field `{key}`"),
                Some(Position { line: 2, column }),
            )
        })
        .to_vec();
    let actual: Vec<(String, Option<Position>)> = texts
        .iter()
        .flat_map(|text: &&str| {
            problems(&validate(&request(
                &[("s.json", text)],
                &["1"],
                Settings::default(),
            )))
        })
        .map(|problem: Problem| (problem.message, problem.at))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn instance_with_a_key_given_twice_keeps_the_last_value() {
    let report: Report = validate(&request(
        &[("s.json", r#"{"properties": {"a": {"type": "string"}}}"#)],
        &[r#"{"a": 1, "a": "x"}"#, r#"{"a": "x", "a": 1}"#],
        Settings::default(),
    ));
    let expected: [bool; 2] = [true, false];
    let actual: [bool; 2] = [is_valid(&report, 0), is_valid(&report, 1)];
    assert_eq!(expected, actual);
}

/// The summary, and the first instance's problem as code, message and position.
fn refused(texts: &[&str]) -> (String, Option<(String, String, Option<Position>)>) {
    let report: Report = validate(&request(
        &[("s.json", r#"{"properties": {"a": {"type": "integer"}}}"#)],
        texts,
        Settings {
            reject_duplicate_keys: true,
            ..Settings::default()
        },
    ));
    let problem: Option<(String, String, Option<Position>)> = match outcome(&report, 0) {
        Outcome::Malformed { problem } => {
            Some((problem.code.clone(), problem.message.clone(), problem.at))
        }
        _ => None,
    };
    (html::summary(&report), problem)
}

#[test]
fn reject_duplicate_keys_toggle_places_the_problem_at_the_second_key() {
    let expected: (String, Option<(String, String, Option<Position>)>) = (
        "Instance repeats a key".to_string(),
        Some((
            "JSRS04045".to_string(),
            "duplicate field `a`".to_string(),
            Some(Position { line: 2, column: 4 }),
        )),
    );
    let actual: (String, Option<(String, String, Option<Position>)>) =
        refused(&["{\"a\": \"x\",\n \"a\": 5}"]);
    assert_eq!(expected, actual);
}

#[test]
fn whitespace_after_a_repeated_key_does_not_move_the_problem() {
    let expected: [Option<Position>; 4] = [
        Some(Position { line: 2, column: 4 }),
        Some(Position {
            line: 1,
            column: 12,
        }),
        Some(Position { line: 2, column: 4 }),
        Some(Position {
            line: 1,
            column: 22,
        }),
    ];
    let instance = |text: &str| -> Option<Position> { refused(&[text]).1?.2 };
    let schema = |text: &str| -> Option<Position> {
        let report: Report = validate(&request(&[("s.json", text)], &["1"], Settings::default()));
        problems(&report).first()?.at
    };
    let actual: [Option<Position>; 4] = [
        instance("{\"a\": 1,\n \"a\"\n: 2}"),
        instance(r#"{"a": 1, "a"   : 2}"#),
        schema("{\"a\": 1,\n \"a\"\n: 2}"),
        schema(r#"{"$defs": {"a": 1, "a"  : 2}}"#),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn text_that_is_not_json_keeps_its_code_with_reject_duplicate_keys_on() {
    let expected: Option<String> = Some("JSRS01001".to_string());
    let actual: Option<String> = refused(&["[1,"]).1.map(|(code, _, _)| code);
    assert_eq!(expected, actual);
}

#[test]
fn summary_counts_repeated_keys_apart_from_text_that_is_not_json() {
    let expected: String =
        "5 instances: 1 valid, 1 invalid, 1 not JSON, 2 with a repeated key".to_string();
    let actual: String = refused(&[
        r#"{"a": 1, "a": 2}"#,
        r#"{"b": [{"c": 1, "c": 2}]}"#,
        "[1,",
        r#"{"a": 1}"#,
        r#"{"a": "x"}"#,
    ])
    .0;
    assert_eq!(expected, actual);
}
