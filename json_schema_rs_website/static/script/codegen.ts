/**
 * The codegen playground: a schema in, the Rust json-schema-rs generates for it out. The server
 * renders the example already generated; this script starts the same core as the validator (the
 * `json_schema_rs_playground` crate as wasm, booted with `tool: "codegen"`) in a module worker
 * and generates again on every edit, file or setting, off the page's thread.
 * @module
 */

import { createEditor, type Editor } from "./lib/editor.ts";
import type { Doc } from "./lib/files.ts";
import { type Layout, setUpLayout } from "./lib/layout.ts";
import { setUpOpening } from "./lib/opening.ts";
import { type CodegenRequest, type CodegenSettings, readCodegenRequest } from "./lib/request.ts";
import { linkNotice, type Notice, type Problem, problemSection, showNotice } from "./lib/problems.ts";
import { type Decoded, decodeFragment, flash, setUpShare } from "./lib/share.ts";
import { type Action, type ReportView, startValidator, type Validator } from "./lib/validator.ts";

/** The settings' checkboxes, by the setting each one sets. */
const FLAGS: readonly (keyof Omit<CodegenSettings, "dialect">)[] = [
  "self_validating",
  "constrained_newtypes",
  "builders",
  "schema_defaults",
  "lenient_refs",
  "lenient_booleans",
  "lenient_draft3_keywords",
];

const root: HTMLElement = document.querySelector("#playground")!;
const results: HTMLElement = root.querySelector("#results")!;
const summary: HTMLButtonElement = root.querySelector("#summary")!;
const timing: HTMLElement = root.querySelector("#timing")!;
const dialect: HTMLSelectElement = root.querySelector("#dialect")!;
const docSelect: HTMLSelectElement = root.querySelector("#schema-doc")!;
const copyButton: HTMLButtonElement = root.querySelector("#copy")!;
const downloadButton: HTMLButtonElement = root.querySelector("#download")!;
const checks: Record<string, HTMLInputElement> = Object.fromEntries(
  FLAGS.map((flag: string): [string, HTMLInputElement] => [flag, root.querySelector(`#${flag.replaceAll("_", "-")}`)!]),
);
const layout: Layout = setUpLayout(root);
const editorHost: HTMLElement = root.querySelector("#schema-editor")!;
const editor: Editor = createEditor(editorHost);

function settings(): CodegenSettings {
  return {
    dialect: dialect.value,
    self_validating: checks.self_validating.checked,
    constrained_newtypes: checks.constrained_newtypes.checked,
    builders: checks.builders.checked,
    schema_defaults: checks.schema_defaults.checked,
    lenient_refs: checks.lenient_refs.checked,
    lenient_booleans: checks.lenient_booleans.checked,
    lenient_draft3_keywords: checks.lenient_draft3_keywords.checked,
  };
}

/**
 * The settings as the server rendered them (the library's defaults): what a shared link's missing
 * or unreadable settings get. Read from the markup's `checked` and `selected` attributes, not the
 * controls' live state, which a browser may restore from an earlier visit.
 */
function renderedSettings(): CodegenSettings {
  const selected: HTMLOptionElement | undefined = [...dialect.options].find((option: HTMLOptionElement): boolean =>
    option.defaultSelected
  );
  return {
    dialect: selected?.value ?? dialect.value,
    self_validating: checks.self_validating.defaultChecked,
    constrained_newtypes: checks.constrained_newtypes.defaultChecked,
    builders: checks.builders.defaultChecked,
    schema_defaults: checks.schema_defaults.defaultChecked,
    lenient_refs: checks.lenient_refs.defaultChecked,
    lenient_booleans: checks.lenient_booleans.defaultChecked,
    lenient_draft3_keywords: checks.lenient_draft3_keywords.defaultChecked,
  };
}

/** The page's own copy of what the core holds, to boot it and to share. */
let state: CodegenRequest = {
  tool: "codegen",
  schemas: [{ name: editorHost.dataset.name!, text: editor.getText() }],
  settings: settings(),
};

/** Which schema the editor shows. */
let current: number = 0;

/** The latest generated Rust and its file name; none while there is none. */
let output: { code: string; file: string } | null = null;
{
  const code: string | undefined = results.querySelector("pre.code")?.textContent ?? undefined;
  if (code !== undefined && downloadButton.dataset.file) output = { code, file: downloadButton.dataset.file };
}

/** Shown over the output until the first change (why a share link could not be opened or made). */
let notice: Notice | null = null;

const core: Validator = startValidator({
  worker: root.dataset.worker!,
  wasm: root.dataset.wasm!,
  state: (): CodegenRequest => state,
  draw,
  problem: showProblem,
  words: {
    slow: "Generating took more than 10 seconds and was stopped (the schema may be too large to generate " +
      "here). Edit to try again.",
    stopped: "Generating stopped",
    failed: "Codegen failed",
    refused: "Codegen could not apply that change",
    unstarted: "Codegen could not start in this browser",
  },
});

/** Say why the state could not become a share link. */
function refuseShare(why: Notice): void {
  notice = why;
  showNotice(results, why);
}

function send(action: Action): void {
  notice = null;
  core.send(action);
}

// ---- Drawing. ----

function setOutput(next: { code: string; file: string } | null): void {
  output = next;
  copyButton.disabled = next === null;
  downloadButton.disabled = next === null;
}

function drawDocSelect(): void {
  docSelect.hidden = state.schemas.length < 2;
  if (docSelect.hidden) return;
  docSelect.replaceChildren(...state.schemas.map((doc: Doc, index: number): HTMLOptionElement => {
    const option: HTMLOptionElement = document.createElement("option");
    option.value = String(index);
    option.textContent = doc.name;
    option.selected = index === current;
    return option;
  }));
}

/** Mark the lines the problems point to in the schema the editor shows. */
function drawDiagnostics(): void {
  const name: string | undefined = state.schemas[current]?.name;
  const lines: number[] = [];
  for (const jump of results.querySelectorAll<HTMLElement>(".jump[data-pane=schema]")) {
    if (jump.dataset.doc === name) lines.push(Number(jump.dataset.line));
  }
  editor.setDiagnostics(lines);
}

function draw(view: ReportView): void {
  results.innerHTML = view.html;
  if (notice) showNotice(results, notice);
  summary.textContent = view.summary;
  summary.className = `summary summary--${view.status}`;
  root.dataset.status = view.status;
  timing.textContent = view.timing;
  setOutput(view.code && view.file ? { code: view.code, file: view.file } : null);
  drawDiagnostics();
}

/** Output replaced by one problem: why the core could not answer. */
function showProblem(problem: Problem, line: string, title: string, detail: string): void {
  results.replaceChildren(problemSection(problem, title, detail));
  summary.textContent = line;
  summary.className = "summary summary--problem";
  root.dataset.status = "problem";
  timing.textContent = "";
  setOutput(null);
  drawDiagnostics();
}

function show(index: number): void {
  current = index;
  editor.setText(state.schemas[index]?.text ?? "");
  drawDocSelect();
  drawDiagnostics();
}

// ---- Input. ----

editor.onChange((text: string): void => {
  if (!state.schemas[current]) state.schemas[current] = { name: "schema.json", text };
  state.schemas[current].text = text;
  send({ type: "edit_schema", index: current, text });
});

docSelect.addEventListener("change", (): void => show(Number(docSelect.value)));

setUpOpening(root.querySelector("#schema-box")!, (opened: Doc[]): void => {
  if (opened.length === 0) return;
  state.schemas = opened;
  send({ type: "set_schemas", documents: opened });
  show(0);
});

function settingsChanged(): void {
  state.settings = settings();
  send({ type: "set_codegen_settings", settings: state.settings });
}
dialect.addEventListener("change", settingsChanged);
for (const check of Object.values(checks)) check.addEventListener("change", settingsChanged);

// A problem's location button moves the caret to what it points at.
results.addEventListener("click", (event: MouseEvent): void => {
  const jump: HTMLElement | null = (event.target as HTMLElement).closest(".jump");
  if (!jump) return;
  const index: number = state.schemas.findIndex((doc: Doc): boolean => doc.name === jump.dataset.doc);
  if (index !== -1 && index !== current) show(index);
  layout.show("schema");
  editor.reveal(Number(jump.dataset.line), Number(jump.dataset.col));
});

const copyLabel: HTMLElement = copyButton.querySelector(".output-action__label")!;

/** Show `label` in the Copy button for two seconds (visible on a phone too, where it is an icon). */
function report(label: string): void {
  copyButton.classList.add("is-flashing");
  flash(copyLabel, label);
  setTimeout((): void => copyButton.classList.remove("is-flashing"), 2000);
}

copyButton.addEventListener("click", async (): Promise<void> => {
  if (!output) return;
  try {
    await navigator.clipboard.writeText(output.code);
    report("Copied");
  } catch {
    report("Copy blocked");
  }
});

downloadButton.addEventListener("click", (): void => {
  if (!output) return;
  const url: string = URL.createObjectURL(new Blob([output.code], { type: "text/x-rust;charset=utf-8" }));
  const link: HTMLAnchorElement = document.createElement("a");
  link.href = url;
  link.download = output.file;
  link.click();
  setTimeout((): void => URL.revokeObjectURL(url), 1000);
});

setUpShare(root.querySelector("#share")!, (): CodegenRequest => state, refuseShare);

// ---- Start. ----

/** Load a shared link's state into the page, or say why it could not be. */
async function shared(): Promise<void> {
  const decoded: Decoded = await decodeFragment(location.hash);
  if (decoded.kind === "none") return;
  const dialects: string[] = [...dialect.options].map((option: HTMLOptionElement): string => option.value);
  const request: CodegenRequest | null = decoded.kind === "state"
    ? readCodegenRequest(decoded.state, dialects, renderedSettings())
    : null;
  if (request) return load(request);
  notice = linkNotice(decoded.kind === "too-large" ? "too-large" : "damaged");
}

function load(request: CodegenRequest): void {
  state = request;
  dialect.value = request.settings.dialect;
  for (const flag of FLAGS) checks[flag].checked = request.settings[flag];
  show(0);
}

async function start(): Promise<void> {
  await shared();
  await core.start();
}

setOutput(output);
void start();
