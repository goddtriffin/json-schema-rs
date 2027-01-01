//! The engine app the page's worker runs: it holds the documents and settings, and validates
//! (or generates Rust) again after every change.
//!
//! The page boots it with what its editors hold: the validator's [`Request`], with
//! `"tool": "codegen"` the codegen playground's [`CodegenRequest`], or, with `"tool": "reverse"`
//! (the `reverse` feature), the reverse codegen playground's `ReverseRequest`. One wasm serves the
//! validator and codegen pages (the default `schema` feature); the reverse page loads its own, built
//! with `reverse` alone, so no page downloads another's engine.
//! The page sends an [`Action`] per change and watches the `report` view. Every action bumps the
//! view's revision, so the page always hears back, even when the results did not change; an
//! action the other page's tool would take changes nothing. A boot the core cannot read shows
//! that error in the `report` view until a load or an opened file replaces the documents.

use serde::Deserialize;
use serde_json::{Value, json};
use toddstack_frontend_engine::{ActionSpec, App, Ctx, FieldType, NoEffect};

use crate::codegen::CodegenSettings;
#[cfg(feature = "schema")]
use crate::codegen::{CodegenReport, CodegenRequest, generate};
#[cfg(feature = "reverse")]
use crate::reverse::{self, ReverseOutcome, ReverseReport, ReverseRequest, ReverseSettings};
use crate::{Document, Request, Settings, html};
#[cfg(feature = "schema")]
use crate::{Report, validate};

#[cfg(not(any(feature = "schema", feature = "reverse")))]
compile_error!("the playground needs a tool: the `schema` or the `reverse` feature");

/// The boot's `tool` that starts the codegen playground; any other boot is the validator's.
pub const CODEGEN_TOOL: &str = "codegen";

/// The boot's `tool` that starts the reverse codegen playground.
#[cfg(feature = "reverse")]
pub const REVERSE_TOOL: &str = "reverse";

/// What the page can ask.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// The text of schema document `index` changed.
    EditSchema {
        index: usize,
        text: String,
    },
    /// The text of instance `index` changed.
    EditInstance {
        index: usize,
        text: String,
    },
    /// Replace every schema document (a file or folder was opened).
    SetSchemas {
        documents: Vec<Document>,
    },
    /// Replace every instance.
    SetInstances {
        documents: Vec<Document>,
    },
    /// Make the named schema document the root.
    ChooseRoot {
        name: String,
    },
    SetSettings {
        settings: Settings,
    },
    /// Replace everything (a shared link was opened).
    Load {
        request: Request,
    },
    /// The codegen playground's settings changed.
    SetCodegenSettings {
        settings: CodegenSettings,
    },
    /// The reverse playground's Rust source changed; the chosen root stays.
    #[cfg(feature = "reverse")]
    EditSource {
        text: String,
    },
    /// The reverse playground's Rust source was replaced (an example was picked): the file's own
    /// root again.
    #[cfg(feature = "reverse")]
    SetSource {
        text: String,
    },
    /// The reverse playground's settings changed.
    #[cfg(feature = "reverse")]
    SetReverseSettings {
        settings: ReverseSettings,
    },
}

/// What the worker runs: the validator or the codegen playground.
#[derive(Debug)]
enum Tool {
    #[cfg(feature = "schema")]
    Validate { request: Request, report: Report },
    #[cfg(feature = "schema")]
    Codegen {
        request: CodegenRequest,
        report: CodegenReport,
    },
    #[cfg(feature = "reverse")]
    Reverse {
        request: ReverseRequest,
        report: ReverseReport,
        /// The last schema generated, shown dimmed while the source has problems.
        last: Option<String>,
    },
}

/// The worker's state.
#[derive(Debug)]
pub struct Playground {
    tool: Tool,
    revision: u64,
    /// Why the boot's request could not be read; the report view shows it instead of results.
    unreadable: Option<String>,
}

impl Playground {
    /// The validator, holding `request`.
    #[cfg(feature = "schema")]
    #[must_use]
    pub fn new(request: Request) -> Self {
        let report: Report = validate(&request);
        Self {
            tool: Tool::Validate { request, report },
            revision: 0,
            unreadable: None,
        }
    }

    /// The codegen playground, holding `request`.
    #[cfg(feature = "schema")]
    #[must_use]
    pub fn codegen(request: CodegenRequest) -> Self {
        let report: CodegenReport = generate(&request);
        Self {
            tool: Tool::Codegen { request, report },
            revision: 0,
            unreadable: None,
        }
    }

    /// The reverse codegen playground, holding `request`.
    #[cfg(feature = "reverse")]
    #[must_use]
    pub fn reverse(request: ReverseRequest) -> Self {
        let report: ReverseReport = reverse::generate(&request);
        let last: Option<String> = Self::schema_of(&report);
        Self {
            tool: Tool::Reverse {
                request,
                report,
                last,
            },
            revision: 0,
            unreadable: None,
        }
    }

    #[cfg(feature = "reverse")]
    fn schema_of(report: &ReverseReport) -> Option<String> {
        match &report.outcome {
            ReverseOutcome::Schema { json, .. } => Some(json.clone()),
            _ => None,
        }
    }

    /// The tool an unreadable boot falls back to, holding nothing.
    #[cfg(feature = "schema")]
    fn empty() -> Self {
        Self::new(Request::default())
    }

    /// The tool an unreadable boot falls back to, holding nothing.
    #[cfg(not(feature = "schema"))]
    fn empty() -> Self {
        Self::reverse(ReverseRequest::default())
    }

    /// A playground whose boot could not be read: it holds no documents and says why.
    #[must_use]
    pub fn unreadable(error: impl Into<String>) -> Self {
        Self {
            unreadable: Some(error.into()),
            ..Self::empty()
        }
    }

    /// The playground the boot facts describe, or one saying why they could not be read.
    #[must_use]
    pub fn from_boot(boot: &Value) -> Self {
        let tool: Option<&str> = boot.get("tool").and_then(Value::as_str);
        #[cfg(feature = "reverse")]
        if tool == Some(REVERSE_TOOL) {
            return ReverseRequest::from_boot(boot).map_or_else(
                |error: serde_json::Error| Self {
                    unreadable: Some(error.to_string()),
                    ..Self::reverse(ReverseRequest::default())
                },
                Self::reverse,
            );
        }
        #[cfg(feature = "schema")]
        {
            if tool == Some(CODEGEN_TOOL) {
                return CodegenRequest::from_boot(boot).map_or_else(
                    |error: serde_json::Error| Self {
                        unreadable: Some(error.to_string()),
                        ..Self::codegen(CodegenRequest::default())
                    },
                    Self::codegen,
                );
            }
            Request::deserialize(boot).map_or_else(
                |error: serde_json::Error| Self::unreadable(error.to_string()),
                Self::new,
            )
        }
        #[cfg(not(feature = "schema"))]
        Self::unreadable(format!("this build has no tool {tool:?}"))
    }

    /// The validator's report, `None` in the codegen playground.
    #[cfg(feature = "schema")]
    #[must_use]
    pub fn report(&self) -> Option<&Report> {
        if let Tool::Validate { report, .. } = &self.tool {
            Some(report)
        } else {
            None
        }
    }

    /// The codegen playground's report, `None` in the validator.
    #[cfg(feature = "schema")]
    #[must_use]
    pub fn codegen_report(&self) -> Option<&CodegenReport> {
        if let Tool::Codegen { report, .. } = &self.tool {
            Some(report)
        } else {
            None
        }
    }

    /// The reverse playground's report, `None` in the others.
    #[cfg(feature = "reverse")]
    #[must_use]
    pub const fn reverse_report(&self) -> Option<&ReverseReport> {
        match &self.tool {
            Tool::Reverse { report, .. } => Some(report),
            #[cfg(feature = "schema")]
            _ => None,
        }
    }

    /// Applies `action` and validates (or generates) again.
    pub fn apply(&mut self, action: Action) {
        match &mut self.tool {
            #[cfg(feature = "schema")]
            Tool::Validate { request, report } => {
                if self.unreadable.is_some() && Self::replaces_documents(&action) {
                    self.unreadable = None;
                }
                Self::apply_validate(request, action);
                *report = validate(request);
            }
            #[cfg(feature = "schema")]
            Tool::Codegen { request, report } => {
                if self.unreadable.is_some() && matches!(action, Action::SetSchemas { .. }) {
                    self.unreadable = None;
                }
                Self::apply_codegen(request, action);
                *report = generate(request);
            }
            #[cfg(feature = "reverse")]
            Tool::Reverse {
                request,
                report,
                last,
            } => {
                if matches!(action, Action::SetSource { .. }) {
                    self.unreadable = None;
                    // It was the schema of other types.
                    *last = None;
                }
                Self::apply_reverse(request, action);
                *report = reverse::generate(request);
                if let Some(schema) = Self::schema_of(report) {
                    *last = Some(schema);
                }
            }
        }
        self.revision += 1;
    }

    /// Whether `action` replaces documents an unreadable boot left out.
    #[cfg(feature = "schema")]
    const fn replaces_documents(action: &Action) -> bool {
        matches!(
            action,
            Action::SetSchemas { .. } | Action::SetInstances { .. } | Action::Load { .. }
        )
    }

    #[cfg(feature = "schema")]
    fn apply_codegen(request: &mut CodegenRequest, action: Action) {
        match action {
            Action::EditSchema { index, text } => {
                if let Some(document) = request.schemas.get_mut(index) {
                    document.text = text;
                }
            }
            Action::SetSchemas { documents } => request.schemas = documents,
            Action::SetCodegenSettings { settings } => request.settings = settings,
            Action::EditInstance { .. }
            | Action::SetInstances { .. }
            | Action::ChooseRoot { .. }
            | Action::SetSettings { .. }
            | Action::Load { .. } => {}
            #[cfg(feature = "reverse")]
            Action::EditSource { .. }
            | Action::SetSource { .. }
            | Action::SetReverseSettings { .. } => {}
        }
    }

    #[cfg(feature = "reverse")]
    fn apply_reverse(request: &mut ReverseRequest, action: Action) {
        match action {
            Action::EditSource { text } => request.source = text,
            Action::SetSource { text } => {
                request.source = text;
                request.root = None;
            }
            Action::ChooseRoot { name } => request.root = Some(name),
            Action::SetReverseSettings { settings } => request.settings = settings,
            Action::EditSchema { .. }
            | Action::EditInstance { .. }
            | Action::SetSchemas { .. }
            | Action::SetInstances { .. }
            | Action::SetSettings { .. }
            | Action::Load { .. }
            | Action::SetCodegenSettings { .. } => {}
        }
    }

    #[cfg(feature = "schema")]
    fn apply_validate(request: &mut Request, action: Action) {
        match action {
            Action::EditSchema { index, text } => {
                if let Some(document) = request.schemas.get_mut(index) {
                    document.text = text;
                }
            }
            Action::EditInstance { index, text } => {
                if let Some(document) = request.instances.get_mut(index) {
                    document.text = text;
                }
            }
            Action::SetSchemas { documents } => {
                request.schemas = documents;
                request.root = None;
            }
            Action::SetInstances { documents } => request.instances = documents,
            Action::ChooseRoot { name } => request.root = Some(name),
            Action::SetSettings { settings } => request.settings = settings,
            Action::Load { request: loaded } => *request = loaded,
            Action::SetCodegenSettings { .. } => {}
            #[cfg(feature = "reverse")]
            Action::EditSource { .. }
            | Action::SetSource { .. }
            | Action::SetReverseSettings { .. } => {}
        }
    }

    /// The `report` view: the results' HTML and summary, the root choice and the timings. The
    /// codegen playground's has no root; it adds the generated `code` (to copy) and the `file`
    /// name to download it under.
    #[must_use]
    pub fn report_view(&self) -> Value {
        if let Some(error) = &self.unreadable {
            return json!({
                "revision": self.revision,
                "html": html::unreadable(error),
                "summary": "Could not read the documents",
                "status": "problem",
                "root": null,
                "timing": "",
            });
        }
        match &self.tool {
            #[cfg(feature = "schema")]
            Tool::Validate { report, .. } => json!({
                "revision": self.revision,
                "html": html::render(report),
                "summary": html::summary(report),
                "status": html::status(report),
                "root": report.root,
                "timing": html::timing(report),
            }),
            #[cfg(feature = "schema")]
            Tool::Codegen { report, .. } => {
                let (code, file): (Option<&str>, Option<&str>) = match &report.outcome {
                    crate::codegen::CodegenOutcome::Code { code, file, .. } => {
                        (Some(code.as_str()), Some(file.as_str()))
                    }
                    _ => (None, None),
                };
                json!({
                    "revision": self.revision,
                    "html": html::render_codegen(report),
                    "summary": html::codegen_summary(report),
                    "status": html::codegen_status(report),
                    "root": null,
                    "timing": html::codegen_timing(report),
                    "code": code,
                    "file": file,
                })
            }
            #[cfg(feature = "reverse")]
            Tool::Reverse {
                request,
                report,
                last,
            } => {
                let root: Option<&str> = match &report.outcome {
                    ReverseOutcome::Schema { root, .. } => Some(root.as_str()),
                    _ => None,
                };
                // The schema is in `html` alone, not a second time as text: the page reads it back
                // from there when the visitor copies or downloads it, so every keystroke sends less.
                json!({
                    "revision": self.revision,
                    "html": html::render_reverse(report, last.as_deref()),
                    "summary": html::reverse_summary(report),
                    "status": html::reverse_status(report),
                    "root": null,
                    "timing": html::reverse_timing(report),
                    "file": root.map(|_| reverse::SCHEMA_FILE),
                    "warnings": report.warnings.len(),
                    "roots": report.roots,
                    "reverse_root": root.or(request.root.as_deref()),
                    "validates": root.is_some() && request.settings.dialect.validates(),
                })
            }
        }
    }
}

impl App for Playground {
    type Action = Action;
    type Effect = NoEffect;

    fn boot(boot: &Value, _ctx: &mut Ctx<Self::Effect>) -> Self {
        Self::from_boot(boot)
    }

    fn update(&mut self, action: Self::Action, ctx: &mut Ctx<Self::Effect>) {
        self.apply(action);
        ctx.dirty("report");
    }

    fn resolve(&mut self, _id: u64, _result: Result<Value, String>, _ctx: &mut Ctx<Self::Effect>) {}

    fn view(&self, key: &str) -> Option<Value> {
        (key == "report").then(|| self.report_view())
    }

    fn screen(&self) -> String {
        match self.tool {
            #[cfg(feature = "schema")]
            Tool::Validate { .. } => "validate",
            #[cfg(feature = "schema")]
            Tool::Codegen { .. } => CODEGEN_TOOL,
            #[cfg(feature = "reverse")]
            Tool::Reverse { .. } => REVERSE_TOOL,
        }
        .to_string()
    }

    fn actions(&self) -> Vec<ActionSpec> {
        vec![
            ActionSpec::new("edit_schema")
                .field("index", FieldType::Integer)
                .field("text", FieldType::String),
            ActionSpec::new("edit_instance")
                .field("index", FieldType::Integer)
                .field("text", FieldType::String),
            ActionSpec::new("set_schemas"),
            ActionSpec::new("set_instances"),
            ActionSpec::new("choose_root").field("name", FieldType::String),
            ActionSpec::new("set_settings"),
            ActionSpec::new("load"),
            ActionSpec::new("set_codegen_settings"),
            #[cfg(feature = "reverse")]
            ActionSpec::new("edit_source").field("text", FieldType::String),
            #[cfg(feature = "reverse")]
            ActionSpec::new("set_source").field("text", FieldType::String),
            #[cfg(feature = "reverse")]
            ActionSpec::new("set_reverse_settings"),
        ]
    }
}
