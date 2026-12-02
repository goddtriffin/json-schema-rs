//! The engine app the page's worker runs: it holds the documents and settings, and validates
//! again after every change.
//!
//! The page boots it with the [`Request`] its editors hold, sends an [`Action`] per change, and
//! watches the `report` view. Every action bumps the view's revision, so the page always hears
//! back, even when the results did not change.

use serde::Deserialize;
use serde_json::{Value, json};
use toddstack_frontend_engine::{ActionSpec, App, Ctx, FieldType, NoEffect};

use crate::{Document, Report, Request, Settings, html, validate};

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
}

/// The worker's state.
#[derive(Debug)]
pub struct Playground {
    request: Request,
    report: Report,
    revision: u64,
}

impl Playground {
    #[must_use]
    pub fn new(request: Request) -> Self {
        let report: Report = validate(&request);
        Self {
            request,
            report,
            revision: 0,
        }
    }

    #[must_use]
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Applies `action` and validates again.
    pub fn apply(&mut self, action: Action) {
        match action {
            Action::EditSchema { index, text } => {
                if let Some(document) = self.request.schemas.get_mut(index) {
                    document.text = text;
                }
            }
            Action::EditInstance { index, text } => {
                if let Some(document) = self.request.instances.get_mut(index) {
                    document.text = text;
                }
            }
            Action::SetSchemas { documents } => {
                self.request.schemas = documents;
                self.request.root = None;
            }
            Action::SetInstances { documents } => self.request.instances = documents,
            Action::ChooseRoot { name } => self.request.root = Some(name),
            Action::SetSettings { settings } => self.request.settings = settings,
            Action::Load { request } => self.request = request,
        }
        self.report = validate(&self.request);
        self.revision += 1;
    }

    /// The `report` view: the results' HTML and summary, the root choice and the timings.
    #[must_use]
    pub fn report_view(&self) -> Value {
        json!({
            "revision": self.revision,
            "html": html::render(&self.report),
            "summary": html::summary(&self.report),
            "status": html::status(&self.report),
            "root": self.report.root,
            "timing": html::timing(&self.report),
        })
    }
}

impl App for Playground {
    type Action = Action;
    type Effect = NoEffect;

    fn boot(boot: &Value, _ctx: &mut Ctx<Self::Effect>) -> Self {
        Self::new(serde_json::from_value(boot.clone()).unwrap_or_else(|_| crate::example()))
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
        "validate".to_string()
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
        ]
    }
}
