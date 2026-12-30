/**
 * The validator playground. The server renders the example already validated; this script
 * starts json-schema-rs in a module worker (the `json_schema_rs_playground` crate as wasm) and
 * validates again on every edit, file, setting or root choice, off the page's thread.
 * @module
 */

import { createEditor, type Editor } from "./lib/editor.ts";
import type { Doc } from "./lib/files.ts";
import { type Layout, type Pane, setUpLayout } from "./lib/layout.ts";
import { setUpOpening } from "./lib/opening.ts";
import { type Choices, readRequest, type Request } from "./lib/request.ts";
import { linkNotice, type Notice, type Problem, problemSection, showNotice } from "./lib/problems.ts";
import { type Decoded, decodeFragment, setUpShare } from "./lib/share.ts";
import { type Action, type ReportView, type RootChoice, startValidator, type Validator } from "./lib/validator.ts";

const PANES: readonly Pane[] = ["schema", "instance"];

const root: HTMLElement = document.querySelector("#playground")!;
const results: HTMLElement = root.querySelector("#results")!;
const summary: HTMLButtonElement = root.querySelector("#summary")!;
const timing: HTMLElement = root.querySelector("#timing")!;
const dialect: HTMLSelectElement = root.querySelector("#dialect")!;
const force: HTMLInputElement = root.querySelector("#force-dialect")!;
const lenientRefs: HTMLInputElement = root.querySelector("#lenient-refs")!;
const lenientBooleans: HTMLInputElement = root.querySelector("#lenient-booleans")!;
const lenientDraft3Keywords: HTMLInputElement = root.querySelector("#lenient-draft3-keywords")!;
const rejectDuplicateKeys: HTMLInputElement = root.querySelector("#reject-duplicate-keys")!;
const rootField: HTMLElement = root.querySelector("#root-field")!;
const rootSelect: HTMLSelectElement = root.querySelector("#root")!;
const shareButton: HTMLButtonElement = root.querySelector("#share")!;
const formatRadios: HTMLInputElement[] = [...root.querySelectorAll<HTMLInputElement>("input[name=formats]")];
const layout: Layout = setUpLayout(root);

const editors: Record<Pane, Editor> = {
  schema: createEditor(root.querySelector("#schema-editor")!),
  instance: createEditor(root.querySelector("#instance-editor")!),
};
const docSelects: Record<Pane, HTMLSelectElement> = {
  schema: root.querySelector("#schema-doc")!,
  instance: root.querySelector("#instance-doc")!,
};
/** Which document each editor shows. */
const current: Record<Pane, number> = { schema: 0, instance: 0 };

function formats(): string {
  return formatRadios.find((radio: HTMLInputElement): boolean => radio.checked)?.value ?? "draft";
}

/** The settings the page offers, which a shared link's must be among. */
function choices(): Choices {
  return {
    dialects: [...dialect.options].map((option: HTMLOptionElement): string => option.value),
    formats: formatRadios.map((radio: HTMLInputElement): string => radio.value),
  };
}

/** The page's own copy of what the core holds, to boot it and to share. */
let state: Request = {
  schemas: [{ name: root.querySelector<HTMLElement>("#schema-editor")!.dataset.name!, text: editors.schema.getText() }],
  root: null,
  instances: [{
    name: root.querySelector<HTMLElement>("#instance-editor")!.dataset.name!,
    text: editors.instance.getText(),
  }],
  settings: {
    dialect: dialect.value,
    force_dialect: force.checked,
    formats: formats(),
    lenient_refs: lenientRefs.checked,
    lenient_booleans: lenientBooleans.checked,
    lenient_draft3_keywords: lenientDraft3Keywords.checked,
    reject_duplicate_keys: rejectDuplicateKeys.checked,
  },
};

function docs(pane: Pane): Doc[] {
  return pane === "schema" ? state.schemas : state.instances;
}

/** Shown over the results until the first change (why a share link could not be opened or made). */
let notice: Notice | null = null;

const validator: Validator = startValidator({
  worker: root.dataset.worker!,
  wasm: root.dataset.wasm!,
  state: (): Request => state,
  draw,
  problem: showProblem,
});

/** Say why the state could not become a share link. */
function refuseShare(why: Notice): void {
  notice = why;
  showNotice(results, why);
}

function send(action: Action): void {
  notice = null;
  validator.send(action);
}

// ---- Drawing. ----

function fillSelect(select: HTMLSelectElement, names: string[], selected: string | null): void {
  select.replaceChildren(...names.map((name: string): HTMLOptionElement => {
    const option: HTMLOptionElement = document.createElement("option");
    option.value = name;
    option.textContent = name;
    option.selected = name === selected;
    return option;
  }));
}

function drawDocSelect(pane: Pane): void {
  const select: HTMLSelectElement = docSelects[pane];
  const all: Doc[] = docs(pane);
  select.hidden = all.length < 2;
  if (!select.hidden) {
    fillSelect(select, all.map((doc: Doc): string => doc.name), all[current[pane]]?.name ?? null);
  }
}

function drawRoot(choice: RootChoice | null): void {
  rootField.hidden = !choice || choice.candidates.length < 2;
  if (rootField.hidden || !choice) return;
  fillSelect(rootSelect, choice.candidates, choice.name);
  rootField.classList.toggle("is-guess", choice.by === "guess");
  rootField.title = choice.by === "guess"
    ? "More than one schema could be the root: choose it here"
    : choice.by === "user"
    ? "The root you chose"
    : "The one schema no other schema references";
}

/** Mark the lines the results point to in the documents the editors show. */
function drawDiagnostics(): void {
  for (const pane of PANES) {
    const name: string | undefined = docs(pane)[current[pane]]?.name;
    const lines: number[] = [];
    for (const jump of results.querySelectorAll<HTMLElement>(`.jump[data-pane="${pane}"]`)) {
      if (jump.dataset.doc === name) lines.push(Number(jump.dataset.line));
    }
    editors[pane].setDiagnostics(lines);
  }
}

function draw(view: ReportView): void {
  results.innerHTML = view.html;
  if (notice) showNotice(results, notice);
  summary.textContent = view.summary;
  summary.className = `summary summary--${view.status}`;
  root.dataset.status = view.status;
  timing.textContent = view.timing;
  drawRoot(view.root);
  drawDiagnostics();
}

/** Results replaced by one problem: why the core could not answer. */
function showProblem(problem: Problem, line: string, title: string, detail: string): void {
  results.replaceChildren(problemSection(problem, title, detail));
  summary.textContent = line;
  summary.className = "summary summary--problem";
  root.dataset.status = "problem";
  timing.textContent = "";
  drawDiagnostics();
}

function show(pane: Pane, index: number): void {
  current[pane] = index;
  editors[pane].setText(docs(pane)[index]?.text ?? "");
  drawDocSelect(pane);
  drawDiagnostics();
}

// ---- Input. ----

for (const pane of PANES) {
  editors[pane].onChange((text: string): void => {
    const all: Doc[] = docs(pane);
    const index: number = current[pane];
    if (!all[index]) all[index] = { name: `${pane}.json`, text };
    all[index].text = text;
    send({ type: pane === "schema" ? "edit_schema" : "edit_instance", index, text });
  });
  docSelects[pane].addEventListener("change", (): void => {
    show(pane, Math.max(0, docs(pane).findIndex((doc: Doc): boolean => doc.name === docSelects[pane].value)));
  });
}

/** Open `opened` in `pane`, replacing what it held. */
function open(pane: Pane, opened: Doc[]): void {
  if (opened.length === 0) return;
  if (pane === "schema") {
    state.schemas = opened;
    state.root = null;
    send({ type: "set_schemas", documents: opened });
  } else {
    state.instances = opened;
    send({ type: "set_instances", documents: opened });
  }
  show(pane, 0);
}

for (const box of root.querySelectorAll<HTMLElement>(".box[data-pane]")) {
  setUpOpening(box, (opened: Doc[]): void => open(box.dataset.pane as Pane, opened));
}

rootSelect.addEventListener("change", (): void => {
  state.root = rootSelect.value;
  send({ type: "choose_root", name: rootSelect.value });
});

function settingsChanged(): void {
  force.disabled = dialect.value === "auto";
  state.settings = {
    dialect: dialect.value,
    force_dialect: force.checked && !force.disabled,
    formats: formats(),
    lenient_refs: lenientRefs.checked,
    lenient_booleans: lenientBooleans.checked,
    lenient_draft3_keywords: lenientDraft3Keywords.checked,
    reject_duplicate_keys: rejectDuplicateKeys.checked,
  };
  send({ type: "set_settings", settings: state.settings });
}
dialect.addEventListener("change", settingsChanged);
force.addEventListener("change", settingsChanged);
lenientRefs.addEventListener("change", settingsChanged);
lenientBooleans.addEventListener("change", settingsChanged);
lenientDraft3Keywords.addEventListener("change", settingsChanged);
rejectDuplicateKeys.addEventListener("change", settingsChanged);
for (const radio of root.querySelectorAll("input[name=formats]")) radio.addEventListener("change", settingsChanged);
force.disabled = dialect.value === "auto";

// A result's location button moves the caret to what it points at.
results.addEventListener("click", (event: MouseEvent): void => {
  const jump: HTMLElement | null = (event.target as HTMLElement).closest(".jump");
  if (!jump) return;
  const pane: Pane = jump.dataset.pane as Pane;
  const index: number = docs(pane).findIndex((doc: Doc): boolean => doc.name === jump.dataset.doc);
  if (index !== -1 && index !== current[pane]) show(pane, index);
  layout.show(pane);
  editors[pane].reveal(Number(jump.dataset.line), Number(jump.dataset.col));
});

setUpShare(shareButton, (): Request => state, refuseShare);

// ---- Start. ----

/** Load a shared link's state into the page, or say why it could not be. */
async function shared(): Promise<void> {
  const decoded: Decoded = await decodeFragment(location.hash);
  if (decoded.kind === "none") return;
  const request: Request | null = decoded.kind === "state" ? readRequest(decoded.state, choices()) : null;
  if (request) return load(request);
  notice = linkNotice(decoded.kind === "too-large" ? "too-large" : "damaged");
}

function load(request: Request): void {
  state = request;
  dialect.value = request.settings.dialect;
  force.checked = request.settings.force_dialect;
  lenientRefs.checked = request.settings.lenient_refs;
  lenientBooleans.checked = request.settings.lenient_booleans;
  lenientDraft3Keywords.checked = request.settings.lenient_draft3_keywords;
  rejectDuplicateKeys.checked = request.settings.reject_duplicate_keys;
  force.disabled = dialect.value === "auto";
  for (const radio of formatRadios) radio.checked = radio.value === request.settings.formats;
  for (const pane of PANES) show(pane, 0);
}

async function start(): Promise<void> {
  await shared();
  await validator.start();
}

void start();
