use serde_json::{Value, json};

use crate::app::{Action, Playground};
use json_schema_rs::{FromRust, ReverseCodeGenError, TargetDialect};

use crate::locate::{position_of_offset, positions_of_offsets};
use crate::reverse::{
    ReverseDialect, ReverseOutcome, ReverseProblem, ReverseReport, ReverseRequest, ReverseSettings,
    generate, written,
};
use crate::{Position, html};

const PERSON: &str = "use json_schema_rs_macro::ToJsonSchema;

/// A person.
#[derive(ToJsonSchema)]
pub struct Person {
    pub name: String,
    pub address: Address,
}

#[derive(ToJsonSchema)]
pub struct Address {
    pub city: String,
}
";

fn request(source: &str) -> ReverseRequest {
    ReverseRequest {
        source: source.to_string(),
        ..ReverseRequest::default()
    }
}

/// The schema as JSON, or the problems' messages as the failure.
fn schema(report: &ReverseReport) -> Result<Value, Vec<String>> {
    match &report.outcome {
        ReverseOutcome::Schema { json, .. } => Ok(serde_json::from_str(json).expect("is JSON")),
        ReverseOutcome::Problems { problems } => Err(problems
            .iter()
            .map(|problem: &ReverseProblem| problem.message.clone())
            .collect()),
        ReverseOutcome::Empty => Err(vec!["empty".to_string()]),
    }
}

fn problems(report: &ReverseReport) -> Vec<ReverseProblem> {
    match &report.outcome {
        ReverseOutcome::Problems { problems } => problems.clone(),
        _ => Vec::new(),
    }
}

fn reverse_boot(source: &str) -> Playground {
    Playground::from_boot(&json!({ "tool": "reverse", "source": source }))
}

#[test]
fn the_first_derived_type_is_the_root_and_every_type_can_be_chosen() {
    let report: ReverseReport = generate(&request(PERSON));
    let value: Value = schema(&report).expect("generates");
    let expected: (Value, Value, Vec<String>) = (
        json!("A person."),
        json!({ "$ref": "#/$defs/Address" }),
        vec!["Person".to_string(), "Address".to_string()],
    );
    let actual: (Value, Value, Vec<String>) = (
        value["description"].clone(),
        value["properties"]["address"].clone(),
        report.roots,
    );
    assert_eq!(expected, actual);
}

#[test]
fn the_schema_is_pretty_printed_as_the_committed_examples_are() {
    let report: ReverseReport = generate(&request(PERSON));
    let ReverseOutcome::Schema { json: text, root } = report.outcome else {
        panic!("generates");
    };
    let value: Value = serde_json::from_str(&text).expect("is JSON");
    let expected: (String, String) = (
        serde_json::to_string_pretty(&value).expect("prints"),
        "Person".to_string(),
    );
    let actual: (String, String) = (text, root);
    assert_eq!(expected, actual);
}

#[test]
fn an_empty_source_asks_for_rust() {
    let report: ReverseReport = generate(&request("  \n"));
    let expected: (ReverseOutcome, String, &str) = (
        ReverseOutcome::Empty,
        "Paste Rust types".to_string(),
        "empty",
    );
    let actual: (ReverseOutcome, String, &str) = (
        report.outcome.clone(),
        html::reverse_summary(&report),
        html::reverse_status(&report),
    );
    assert_eq!(expected, actual);
}

#[test]
fn an_unknown_type_says_what_and_where_in_utf16_columns() {
    // "é" is one UTF-16 unit and two bytes: the span's columns count it once.
    let source: &str = "#[derive(ToJsonSchema)]\npub struct Café { pub when: Instant }\n";
    let report: ReverseReport = generate(&request(source));
    let found: Vec<ReverseProblem> = problems(&report);
    let first: &ReverseProblem = found.first().expect("a problem");
    let expected: (bool, Option<Position>, Option<Position>) = (
        true,
        Some(Position {
            line: 2,
            column: 29,
        }),
        Some(Position {
            line: 2,
            column: 36,
        }),
    );
    let actual: (bool, Option<Position>, Option<Position>) =
        (first.message.contains("Instant"), first.at, first.end);
    assert_eq!(expected, actual, "{found:?}");
}

#[test]
fn a_syntax_error_is_one_problem_with_a_span_and_help() {
    let source: &str = "#[derive(ToJsonSchema)]\npub struct A { pub a: String,, }\n";
    let found: Vec<ReverseProblem> = problems(&generate(&request(source)));
    let expected: (usize, bool, u32) = (1, true, 2);
    let actual: (usize, bool, u32) = (
        found.len(),
        found
            .iter()
            .all(|problem: &ReverseProblem| problem.help.is_some()),
        found
            .first()
            .and_then(|problem| problem.at)
            .map_or(0, |at| at.line),
    );
    assert_eq!(expected, actual, "{found:?}");
}

#[test]
fn a_macro_is_refused_with_why() {
    let source: &str = "#[derive(ToJsonSchema)]\npub struct A { pub a: my_type!() }\n";
    let found: Vec<ReverseProblem> = problems(&generate(&request(source)));
    let first: &ReverseProblem = found.first().expect("a problem");
    let expected: (bool, bool) = (true, true);
    let actual: (bool, bool) = (first.message.contains("macro"), first.at.is_some());
    assert_eq!(expected, actual, "{found:?}");
}

#[test]
fn a_chosen_root_is_generated() {
    let report: ReverseReport = generate(&ReverseRequest {
        root: Some("Address".to_string()),
        ..request(PERSON)
    });
    let value: Value = schema(&report).expect("generates");
    let expected: Value = json!({ "city": { "type": "string" } });
    let actual: Value = value["properties"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn a_chosen_root_that_is_gone_falls_back_to_the_files_own() {
    let report: ReverseReport = generate(&ReverseRequest {
        root: Some("Gone".to_string()),
        ..request(PERSON)
    });
    let ReverseOutcome::Schema { root, .. } = report.outcome else {
        panic!("generates: {report:?}");
    };
    assert_eq!("Person", root);
}

#[test]
fn inline_definitions_drop_the_defs() {
    let report: ReverseReport = generate(&ReverseRequest {
        settings: ReverseSettings {
            inline_subschemas: true,
            ..ReverseSettings::default()
        },
        ..request(PERSON)
    });
    let value: Value = schema(&report).expect("generates");
    let expected: (bool, Value) = (false, json!("object"));
    let actual: (bool, Value) = (
        value.get("$defs").is_some(),
        value["properties"]["address"]["type"].clone(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_generates_and_says_whether_it_validates() {
    let actual: Vec<(&str, bool, bool)> = ReverseDialect::ALL
        .iter()
        .map(|dialect: &ReverseDialect| {
            let report: ReverseReport = generate(&ReverseRequest {
                settings: ReverseSettings {
                    dialect: *dialect,
                    inline_subschemas: false,
                },
                ..request(PERSON)
            });
            (
                dialect.value(),
                schema(&report).is_ok(),
                dialect.validates(),
            )
        })
        .collect();
    let expected: Vec<(&str, bool, bool)> = vec![
        ("2020-12", true, true),
        ("2019-09", true, true),
        ("draft-07", true, true),
        ("draft-06", true, true),
        ("draft-05", true, true),
        ("draft-04", true, true),
        ("draft-03", true, true),
        ("draft-02", true, true),
        ("draft-01", true, true),
        ("draft-00", true, true),
        ("openapi-3.1", true, false),
        ("openapi-3.0", true, false),
    ];
    assert_eq!(expected, actual);
}

/// The two pickers name a draft the same way, and offer the same ones: all ten.
#[test]
fn the_drafts_are_named_as_the_validator_names_them() {
    let expected: Vec<(&str, &str)> = crate::Dialect::ALL
        .iter()
        .filter(|dialect: &&crate::Dialect| dialect.spec_version().is_some())
        .map(|dialect: &crate::Dialect| (dialect.value(), dialect.label()))
        .chain([
            ("openapi-3.1", "OpenAPI 3.1"),
            ("openapi-3.0", "OpenAPI 3.0"),
        ])
        .collect();
    let actual: Vec<(&str, &str)> = ReverseDialect::ALL
        .iter()
        .map(|dialect: &ReverseDialect| (dialect.value(), dialect.label()))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn the_dialect_values_are_what_the_page_sends() {
    let actual: Vec<Value> = ReverseDialect::ALL
        .iter()
        .map(|dialect: &ReverseDialect| serde_json::to_value(dialect).expect("serializes"))
        .collect();
    let expected: Vec<Value> = ReverseDialect::ALL
        .iter()
        .map(|dialect: &ReverseDialect| json!(dialect.value()))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn the_report_view_carries_the_schema_roots_and_file() {
    let view: Value = reverse_boot(PERSON).report_view();
    let expected: (Value, Value, Value, Value, Value, bool) = (
        json!("valid"),
        json!("schema.json"),
        json!(["Person", "Address"]),
        json!("Person"),
        json!(true),
        true,
    );
    let actual: (Value, Value, Value, Value, Value, bool) = (
        view["status"].clone(),
        view["file"].clone(),
        view["roots"].clone(),
        view["reverse_root"].clone(),
        view["validates"].clone(),
        view["timing"]
            .as_str()
            .is_some_and(|timing: &str| timing.starts_with("Generated in ")),
    );
    assert_eq!(expected, actual);
}

#[test]
fn while_there_are_problems_the_last_schema_stays_dimmed_and_nothing_is_copied() {
    let mut playground: Playground = reverse_boot(PERSON);
    playground.apply(Action::EditSource {
        text: format!("{PERSON}\n#[derive(ToJsonSchema)] pub struct B {{ pub b: Nope }}\n"),
    });
    playground.apply(Action::EditSource {
        text: PERSON.replace("pub city: String", "pub city: Nope"),
    });
    let view: Value = playground.report_view();
    let rendered: &str = view["html"].as_str().unwrap_or_default();
    let expected: (Value, Value, bool, bool, bool) =
        (json!("problem"), Value::Null, true, true, true);
    let actual: (Value, Value, bool, bool, bool) = (
        view["status"].clone(),
        view["file"].clone(),
        rendered.contains("Out of date"),
        rendered.contains("data-end-line=\""),
        rendered.contains("&quot;Person&quot;") || rendered.contains("A person."),
    );
    assert_eq!(expected, actual, "{rendered}");
}

#[test]
fn types_that_replace_others_never_show_the_schema_of_the_others() {
    let broken: String = PERSON.replace("pub city: String", "pub city: Nope");
    let mut playground: Playground = reverse_boot(PERSON);
    playground.apply(Action::EditSource {
        text: broken.clone(),
    });
    let edited: Value = playground.report_view()["html"].clone();
    playground.apply(Action::SetSource { text: broken });
    let replaced: Value = playground.report_view()["html"].clone();
    let expected: [bool; 2] = [true, false];
    let actual: [bool; 2] = [edited, replaced].map(|rendered: Value| {
        rendered
            .as_str()
            .unwrap_or_default()
            .contains("Out of date")
    });
    assert_eq!(expected, actual);
}

#[test]
fn choosing_a_root_then_picking_an_example_takes_the_examples_own_root() {
    let mut playground: Playground = reverse_boot(PERSON);
    playground.apply(Action::ChooseRoot {
        name: "Address".to_string(),
    });
    let chosen: Value = playground.report_view()["reverse_root"].clone();
    playground.apply(Action::SetSource {
        text: PERSON.to_string(),
    });
    let expected: (Value, Value, u64) = (json!("Address"), json!("Person"), 2);
    let actual: (Value, Value, u64) = (
        chosen,
        playground.report_view()["reverse_root"].clone(),
        playground.report_view()["revision"]
            .as_u64()
            .unwrap_or_default(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn settings_change_the_dialect_and_openapi_does_not_open_in_the_validator() {
    let mut playground: Playground = reverse_boot(PERSON);
    playground.apply(Action::SetReverseSettings {
        settings: ReverseSettings {
            dialect: ReverseDialect::OpenApi30,
            inline_subschemas: false,
        },
    });
    let view: Value = playground.report_view();
    let rendered: &str = view["html"].as_str().unwrap_or_default();
    let expected: (Value, Value, bool) = (json!(false), json!("schema.json"), false);
    let actual: (Value, Value, bool) = (
        view["validates"].clone(),
        view["file"].clone(),
        rendered.contains("$schema"),
    );
    assert_eq!(expected, actual, "{rendered}");
}

#[test]
fn a_boot_with_unreadable_settings_says_so() {
    let playground: Playground = Playground::from_boot(&json!({
        "tool": "reverse",
        "source": PERSON,
        "settings": { "dialect": "draft-99" },
    }));
    let view: Value = playground.report_view();
    let expected: (Value, Value) = (json!("problem"), json!("Could not read the documents"));
    let actual: (Value, Value) = (view["status"].clone(), view["summary"].clone());
    assert_eq!(expected, actual);
}

#[test]
fn the_reverse_actions_change_nothing_in_the_other_playgrounds() {
    let mut validator: Playground = Playground::new(crate::example());
    let before: Value = validator.report_view()["html"].clone();
    validator.apply(Action::EditSource {
        text: PERSON.to_string(),
    });
    let expected: (Value, &str) = (before, "validate");
    let actual: (Value, &str) = (
        validator.report_view()["html"].clone(),
        if validator.reverse_report().is_none() {
            "validate"
        } else {
            "reverse"
        },
    );
    assert_eq!(expected, actual);
}

#[test]
fn a_keyword_the_dialect_cannot_write_says_so_and_how_to_go_on() {
    let from_rust: FromRust = FromRust {
        roots: Vec::new(),
        root: "A".to_string(),
        result: Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft04,
            keyword: "$dynamicRef".to_string(),
            pointer: "/properties/a".to_string(),
        }]),
        warnings: Vec::new(),
    };
    let expected: ReverseOutcome = ReverseOutcome::Problems {
        problems: vec![ReverseProblem {
            code: "JSRS05005".to_string(),
            name: "unrepresentable-keyword".to_string(),
            message: "the schema of `A` cannot be written: `$dynamicRef` at \"/properties/a\" \
                      cannot be written exactly in draft-04"
                .to_string(),
            help: Some(
                "choose a newer target dialect, or change the type so it does not need \
                 `$dynamicRef`"
                    .to_string(),
            ),
            at: None,
            end: None,
        }],
    };
    let actual: ReverseOutcome = written("", from_rust);
    assert_eq!(expected, actual);
}

#[test]
fn a_problem_without_a_span_has_no_jump() {
    let report: ReverseReport = ReverseReport {
        outcome: ReverseOutcome::Problems {
            problems: vec![ReverseProblem {
                code: "JSRS05017".to_string(),
                name: "rust-syntax".to_string(),
                message: "m".to_string(),
                help: Some("h".to_string()),
                at: None,
                end: None,
            }],
        },
        warnings: Vec::new(),
        roots: Vec::new(),
        generate_ms: 0.0,
    };
    let rendered: String = html::render_reverse(&report, None);
    let expected: (bool, bool, bool) = (true, false, false);
    let actual: (bool, bool, bool) = (
        rendered.contains("<p class=\"error__help\">h</p>"),
        rendered.contains("class=\"jump\""),
        rendered.contains("stale"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn many_positions_are_the_ones_found_one_at_a_time() {
    let text: &str = "a\r\n\u{1F600}b\n\n// \u{e9}\u{4e2d}\nlast";
    // Every offset, inside characters and past the end too, the last one first, and some twice.
    let offsets: Vec<usize> = (0..text.len() + 3).rev().chain([3, 3, 0]).collect();
    let expected: Vec<Position> = offsets
        .iter()
        .map(|offset: &usize| position_of_offset(text, *offset))
        .collect();
    let actual: Vec<Position> = positions_of_offsets(text, &offsets);
    assert_eq!(expected, actual);
}

#[test]
fn problems_past_the_most_the_pane_lists_are_counted_not_drawn() {
    let problem: ReverseProblem = ReverseProblem {
        code: "JSRS05017".to_string(),
        name: "rust-syntax".to_string(),
        message: "m".to_string(),
        help: None,
        at: None,
        end: None,
    };
    let report: ReverseReport = ReverseReport {
        outcome: ReverseOutcome::Problems {
            problems: vec![problem; html::MAX_RENDERED + 2],
        },
        warnings: Vec::new(),
        roots: Vec::new(),
        generate_ms: 0.0,
    };
    let rendered: String = html::render_reverse(&report, None);
    let expected: (usize, bool, String) = (
        html::MAX_RENDERED,
        true,
        format!("{} problems", html::MAX_RENDERED + 2),
    );
    let actual: (usize, bool, String) = (
        rendered.matches("<li class=\"error\">").count(),
        rendered.contains("2 more problems not listed; the summary counts every one."),
        html::reverse_summary(&report),
    );
    assert_eq!(expected, actual);
}

#[test]
fn warnings_come_before_the_schema_and_jump_to_their_span() {
    let report: ReverseReport = ReverseReport {
        outcome: ReverseOutcome::Schema {
            json: "{}".to_string(),
            root: "A".to_string(),
        },
        warnings: vec![ReverseProblem {
            code: "JSRS05017".to_string(),
            name: "rust-syntax".to_string(),
            message: "not read".to_string(),
            help: None,
            at: Some(Position { line: 2, column: 3 }),
            end: Some(Position { line: 2, column: 9 }),
        }],
        roots: vec!["A".to_string()],
        generate_ms: 0.0,
    };
    let rendered: String = html::render_reverse(&report, None);
    let (warning, schema): (&str, &str) = rendered.split_once("</section>").expect("a section");
    let expected: (String, &str, bool, bool, bool) =
        ("A, 1 warning".to_string(), "warning", true, true, true);
    let actual: (String, &str, bool, bool, bool) = (
        html::reverse_summary(&report),
        html::reverse_status(&report),
        warning.contains("result--warning"),
        warning.contains("data-line=\"2\" data-col=\"3\" data-end-line=\"2\" data-end-col=\"9\""),
        schema.starts_with("<pre class=\"code\""),
    );
    assert_eq!(expected, actual, "{rendered}");
}

#[test]
fn a_syntax_error_hides_only_the_names_it_may_have_hidden_itself() {
    let source: &str = "#[derive(ToJsonSchema)]\nstruct A {\n    b: B,\n    c: C,\n}\n\
        #[derive(ToJsonSchema)]\nstruct B { c u8 }\n\
        #[derive(ToJsonSchema)]\nstruct C {\n    #[json_schema(minimun = 1)]\n    a: u8,\n}\n";
    let actual: Vec<Option<Position>> = problems(&generate(&request(source)))
        .into_iter()
        .map(|problem: ReverseProblem| problem.at)
        .collect();
    let expected: Vec<Option<Position>> = vec![
        Some(Position {
            line: 7,
            column: 14,
        }),
        Some(Position {
            line: 10,
            column: 19,
        }),
    ];
    assert_eq!(expected, actual);
}
