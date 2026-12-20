/**
 * The reverse codegen playground: Rust types in, the JSON Schema `#[derive(ToJsonSchema)]` writes
 * for them out. The server renders the first example already generated; this script starts the
 * playground's core built with the Rust reader (`reverse-worker.ts`, booted with
 * `tool: "reverse"`) in a module worker and generates again on every keystroke, example or setting,
 * off the page's thread. A problem names what the reader could not read and why, and underlines
 * it in the editor. A `#slug` fragment opens that example; a share link's `#v1=` holds the Rust.
 * @module
 */

import { createEditor, type Editor, type Span } from "./lib/editor.ts";
import { type Layout, setUpLayout } from "./lib/layout.ts";
import { readReverseRequest, type Request, type ReverseRequest, type ReverseSettings } from "./lib/request.ts";
import { type Decoded, decodeFragment, encodeFragment, flash, setUpShare } from "./lib/share.ts";
import { type Action, problemSection, type ReportView, startValidator, type Validator } from "./lib/validator.ts";

const root: HTMLElement = document.querySelector("#playground")!;
const results: HTMLElement = root.querySelector("#results")!;
const summary: HTMLButtonElement = root.querySelector("#summary")!;
const timing: HTMLElement = root.querySelector("#timing")!;
const exampleSelect: HTMLSelectElement = root.querySelector("#example")!;
const dialect: HTMLSelectElement = root.querySelector("#dialect")!;
const rootSelect: HTMLSelectElement = root.querySelector("#root")!;
const rootPick: HTMLElement = rootSelect.closest("label")!;
const inline: HTMLInputElement = root.querySelector("#inline-subschemas")!;
const copyButton: HTMLButtonElement = root.querySelector("#copy")!;
const downloadButton: HTMLButtonElement = root.querySelector("#download")!;
const validateLink: HTMLAnchorElement = root.querySelector("#validate")!;
const layout: Layout = setUpLayout(root);
const editor: Editor = createEditor(root.querySelector("#source-editor")!);

const VALIDATE_PATH: string = validateLink.pathname;

function settings(): ReverseSettings {
  return { dialect: dialect.value, inline_subschemas: inline.checked };
}

/**
 * The settings as the server rendered them (the library's defaults): what a shared link's missing
 * or unreadable settings get. Read from the markup's `checked` and `selected` attributes, not the
 * controls' live state, which a browser may restore from an earlier visit.
 */
function renderedSettings(): ReverseSettings {
  const selected: HTMLOptionElement | undefined = [...dialect.options].find((option: HTMLOptionElement): boolean =>
    option.defaultSelected
  );
  return { dialect: selected?.value ?? dialect.value, inline_subschemas: inline.defaultChecked };
}

function exampleOption(slug: string): HTMLOptionElement | undefined {
  return [...exampleSelect.options].find((option: HTMLOptionElement): boolean => option.value === slug && slug !== "");
}

/** The page's own copy of what the core holds, to boot it and to share. */
let state: ReverseRequest = { tool: "reverse", source: editor.getText(), root: null, settings: settings() };

/** The generated schema; null while there is none. */
let output: string | null = results.querySelector("pre.code")?.textContent ?? null;

/** Shown above the output until the first change (why a shared link did not open). */
let notice: string | null = null;

const core: Validator = startValidator({
  worker: root.dataset.worker!,
  wasm: root.dataset.wasm!,
  state: (): ReverseRequest => state,
  draw,
  problem: showProblem,
  startFailed(): void {
    summary.textContent = "Reverse codegen could not start in this browser";
    summary.className = "summary summary--problem";
  },
  words: {
    slow: "Generating took more than 10 seconds and was stopped (the Rust may be too large to read " +
      "here). Edit to try again.",
    stopped: "Generating stopped",
    failed: "Reverse codegen failed",
    refused: "Reverse codegen could not apply that change",
  },
});

function send(action: Action): void {
  notice = null;
  core.send(action);
}

// ---- Drawing. ----

function setOutput(next: string | null, validates: boolean): void {
  output = next;
  copyButton.disabled = next === null;
  downloadButton.disabled = next === null;
  void link(validates && next !== null);
}

/** Point "Validate" at a share link holding the schema (and the example's instance while unedited). */
let linking: number = 0;
async function link(shown: boolean): Promise<void> {
  const ticket: number = ++linking;
  validateLink.hidden = !shown;
  validateLink.href = VALIDATE_PATH;
  if (!shown || output === null) return;
  const example: HTMLOptionElement | undefined = exampleOption(exampleSelect.value);
  const instance: string = example !== undefined && example.dataset.source === state.source
    ? example.dataset.instance ?? "{}"
    : "{}";
  const request: Request = {
    schemas: [{ name: "schema.json", text: output }],
    root: null,
    instances: [{ name: "instance.json", text: instance }],
    settings: { dialect: "auto", force_dialect: false, formats: "draft" },
  };
  const fragment: string | null = await encodeFragment(request);
  if (ticket === linking && fragment !== null) validateLink.href = VALIDATE_PATH + fragment;
}

/** The types the visitor can pick as the root; the menu shows only when there is a choice. */
function drawRoots(roots: readonly string[], chosen: string | null): void {
  rootPick.hidden = roots.length < 2;
  const same: boolean = roots.length === rootSelect.options.length &&
    roots.every((name: string, index: number): boolean => rootSelect.options[index].value === name);
  if (!same) {
    rootSelect.replaceChildren(...roots.map((name: string): HTMLOptionElement => {
      const option: HTMLOptionElement = document.createElement("option");
      option.value = name;
      option.textContent = name;
      return option;
    }));
  }
  if (chosen !== null && roots.includes(chosen)) rootSelect.value = chosen;
}

/** Underline in the editor, and mark in its gutter, what each problem points at. */
function drawSpans(): void {
  const spans: Span[] = [];
  for (const jump of results.querySelectorAll<HTMLElement>(".jump[data-pane=source]")) {
    const line: number = Number(jump.dataset.line);
    const column: number = Number(jump.dataset.col);
    spans.push({
      line,
      column,
      endLine: Number(jump.dataset.endLine ?? line),
      endColumn: Number(jump.dataset.endCol ?? column),
    });
  }
  editor.setDiagnostics(spans.map((span: Span): number => span.line));
  editor.setSpans(spans);
}

function draw(view: ReportView): void {
  results.innerHTML = view.html;
  if (notice) {
    const note: HTMLParagraphElement = document.createElement("p");
    note.className = "note";
    note.textContent = notice;
    results.prepend(note);
  }
  summary.textContent = view.summary;
  summary.className = `summary summary--${view.status}`;
  root.dataset.status = view.status;
  timing.textContent = view.timing;
  drawRoots(view.roots ?? [], view.reverse_root ?? null);
  setOutput(view.code ?? null, view.validates === true);
  drawSpans();
}

/** Output replaced by one problem: why the core could not answer. */
function showProblem(line: string, title: string, detail: string): void {
  results.replaceChildren(problemSection(title, detail));
  summary.textContent = line;
  summary.className = "summary summary--problem";
  root.dataset.status = "problem";
  timing.textContent = "";
  setOutput(null, false);
  drawSpans();
}

// ---- Input. ----

editor.onChange((text: string): void => {
  state.source = text;
  // Edited away from the example: the picker says so, and a `#slug` link no longer matches.
  const example: HTMLOptionElement | undefined = exampleOption(exampleSelect.value);
  if (example && example.dataset.source !== text) {
    exampleSelect.value = "";
    if (location.hash !== "") history.replaceState(null, "", location.pathname + location.search);
  }
  send({ type: "edit_source", text });
});

/** Load the example `slug` names into the editor. */
function pick(slug: string, started: boolean = true): void {
  const example: HTMLOptionElement | undefined = exampleOption(slug);
  if (!example) return;
  exampleSelect.value = slug;
  state.source = example.dataset.source ?? "";
  state.root = null;
  editor.setText(state.source);
  if (started) send({ type: "set_source", text: state.source });
}

exampleSelect.addEventListener("change", (): void => {
  history.replaceState(null, "", `#${exampleSelect.value}`);
  pick(exampleSelect.value);
});

rootSelect.addEventListener("change", (): void => {
  state.root = rootSelect.value;
  send({ type: "choose_root", name: rootSelect.value });
});

function settingsChanged(): void {
  state.settings = settings();
  send({ type: "set_reverse_settings", settings: state.settings });
}
dialect.addEventListener("change", settingsChanged);
inline.addEventListener("change", settingsChanged);

// A problem's location button selects what it points at.
results.addEventListener("click", (event: MouseEvent): void => {
  const jump: HTMLElement | null = (event.target as HTMLElement).closest(".jump");
  if (!jump) return;
  layout.show("schema");
  const line: number = Number(jump.dataset.line);
  const column: number = Number(jump.dataset.col);
  editor.reveal(line, column, {
    line: Number(jump.dataset.endLine ?? line),
    column: Number(jump.dataset.endCol ?? column),
  });
});

const copyLabel: HTMLElement = copyButton.querySelector(".output-action__label")!;

/** Show `label` in the Copy button for two seconds (visible on a phone too, where it is an icon). */
function report(label: string): void {
  copyButton.classList.add("is-flashing");
  flash(copyLabel, label);
  setTimeout((): void => copyButton.classList.remove("is-flashing"), 2000);
}

copyButton.addEventListener("click", async (): Promise<void> => {
  if (output === null) return;
  try {
    await navigator.clipboard.writeText(output);
    report("Copied");
  } catch {
    report("Copy blocked");
  }
});

downloadButton.addEventListener("click", (): void => {
  if (output === null) return;
  const url: string = URL.createObjectURL(new Blob([output], { type: "application/json;charset=utf-8" }));
  const anchor: HTMLAnchorElement = document.createElement("a");
  anchor.href = url;
  anchor.download = downloadButton.dataset.file ?? "schema.json";
  anchor.click();
  setTimeout((): void => URL.revokeObjectURL(url), 1000);
});

setUpShare(root.querySelector("#share")!, (): ReverseRequest => state);

// ---- Start. ----

/** Load what the fragment holds: a share link's Rust, or the example a `#slug` names. */
async function fromHash(started: boolean): Promise<void> {
  const decoded: Decoded = await decodeFragment(location.hash);
  if (decoded.kind === "none") {
    const slug: string = decodeURIComponent(location.hash.slice(1));
    if (exampleOption(slug) && slug !== exampleSelect.value) pick(slug, started);
    return;
  }
  const dialects: string[] = [...dialect.options].map((option: HTMLOptionElement): string => option.value);
  const request: ReverseRequest | null = decoded.kind === "state"
    ? readReverseRequest(decoded.state, dialects, renderedSettings())
    : null;
  if (request) return load(request);
  notice = decoded.kind === "too-large"
    ? "This share link is too large to open (over 10 MB unpacked); showing the example instead."
    : "This share link is damaged; showing the example instead.";
}

function load(request: ReverseRequest): void {
  state = request;
  dialect.value = request.settings.dialect;
  inline.checked = request.settings.inline_subschemas;
  const match: HTMLOptionElement | undefined = [...exampleSelect.options].find((option: HTMLOptionElement): boolean =>
    option.value !== "" && option.dataset.source === request.source
  );
  exampleSelect.value = match?.value ?? "";
  editor.setText(request.source);
}

async function start(): Promise<void> {
  // A browser may restore the controls from an earlier visit: boot the core with the page as rendered.
  exampleSelect.value =
    [...exampleSelect.options].find((option: HTMLOptionElement): boolean => option.defaultSelected)?.value ?? "";
  const rendered: ReverseSettings = renderedSettings();
  dialect.value = rendered.dialect;
  inline.checked = rendered.inline_subschemas;
  state = { tool: "reverse", source: editor.getText(), root: null, settings: settings() };
  await fromHash(false);
  await core.start();
}

addEventListener("hashchange", (): void => {
  void fromHash(true).then((): void => {
    // A shared link opened after the page started: the core needs it too.
    if (!location.hash.startsWith("#v1=")) return;
    send({ type: "set_source", text: state.source });
    send({ type: "set_reverse_settings", settings: state.settings });
    if (state.root !== null) send({ type: "choose_root", name: state.root });
  });
});

setOutput(output, !validateLink.hidden);
void start();
