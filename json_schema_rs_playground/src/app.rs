//! The engine app the page's worker runs: it holds the documents and settings, and validates
//! (or generates Rust) again after every change.
//!
//! The page boots it with what its editors hold: the validator's [`Request`], or, with
//! `"tool": "codegen"`, the codegen playground's [`CodegenRequest`]. One wasm serves both pages.
//! The page sends an [`Action`] per change and watches the `report` view. Every action bumps the
//! view's revision, so the page always hears back, even when the results did not change; an
//! action the other page's tool would take changes nothing. A boot the core cannot read shows
//! that error in the `report` view until a load or an opened file replaces the documents.

use serde::Deserialize;
use serde_json::{Value, json};
use toddstack_frontend_engine::{ActionSpec, App, Ctx, FieldType, NoEffect};

use crate::codegen::{CodegenReport, CodegenRequest, CodegenSettings, generate};
use crate::{Document, Report, Request, Settings, html, validate};

/// The boot's `tool` that starts the codegen playground; any other boot is the validator's.
pub const CODEGEN_TOOL: &str = "codegen";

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
}

/// What the worker runs: the validator or the codegen playground.
#[derive(Debug)]
enum Tool {
    Validate {
        request: Request,
        report: Report,
    },
    Codegen {
        request: CodegenRequest,
        report: CodegenReport,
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
    #[must_use]
    pub fn codegen(request: CodegenRequest) -> Self {
        let report: CodegenReport = generate(&request);
        Self {
            tool: Tool::Codegen { request, report },
            revision: 0,
            unreadable: None,
        }
    }

    /// A playground whose boot could not be read: it holds no documents and says why.
    #[must_use]
    pub fn unreadable(error: impl Into<String>) -> Self {
        Self {
            unreadable: Some(error.into()),
            ..Self::new(Request::default())
        }
    }

    /// The playground the boot facts describe, or one saying why they could not be read.
    #[must_use]
    pub fn from_boot(boot: &Value) -> Self {
        if boot.get("tool").and_then(Value::as_str) == Some(CODEGEN_TOOL) {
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

    /// The validator's report, `None` in the codegen playground.
    #[must_use]
    pub fn report(&self) -> Option<&Report> {
        match &self.tool {
            Tool::Validate { report, .. } => Some(report),
            Tool::Codegen { .. } => None,
        }
    }

    /// The codegen playground's report, `None` in the validator.
    #[must_use]
    pub fn codegen_report(&self) -> Option<&CodegenReport> {
        match &self.tool {
            Tool::Codegen { report, .. } => Some(report),
            Tool::Validate { .. } => None,
        }
    }

    /// Applies `action` and validates (or generates) again.
    pub fn apply(&mut self, action: Action) {
        match &mut self.tool {
            Tool::Validate { request, report } => {
                if self.unreadable.is_some() && Self::replaces_documents(&action) {
                    self.unreadable = None;
                }
                Self::apply_validate(request, action);
                *report = validate(request);
            }
            Tool::Codegen { request, report } => {
                if self.unreadable.is_some() && matches!(action, Action::SetSchemas { .. }) {
                    self.unreadable = None;
                }
                Self::apply_codegen(request, action);
                *report = generate(request);
            }
        }
        self.revision += 1;
    }

    /// Whether `action` replaces documents an unreadable boot left out.
    const fn replaces_documents(action: &Action) -> bool {
        matches!(
            action,
            Action::SetSchemas { .. } | Action::SetInstances { .. } | Action::Load { .. }
        )
    }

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
        }
    }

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
            Tool::Validate { report, .. } => json!({
                "revision": self.revision,
                "html": html::render(report),
                "summary": html::summary(report),
                "status": html::status(report),
                "root": report.root,
                "timing": html::timing(report),
            }),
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
            Tool::Validate { .. } => "validate",
            Tool::Codegen { .. } => CODEGEN_TOOL,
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
        ]
    }
}
