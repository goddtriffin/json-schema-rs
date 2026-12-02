/**
 * The validator playground. The server renders the example already validated; this script
 * starts json-schema-rs in a module worker (the `json_schema_rs_playground` crate as wasm) and
 * validates again on every edit, file, setting or root choice, off the page's thread.
 * @module
 */

import { connect, CoreClient } from "./engine/client.ts";
import type { FromWorker } from "./engine/protocol.ts";
import { createEditor, type Editor } from "./lib/editor.ts";
import { type Doc, readDropped, readPicked } from "./lib/files.ts";
import { type Layout, type Pane, setUpLayout } from "./lib/layout.ts";
import { type Choices, readRequest, type Request, type Settings } from "./lib/request.ts";
import { type Decoded, decodeFragment, encodeFragment } from "./lib/share.ts";

/** How long the core may take to answer before its worker is stopped (a pathological pattern). */
const TIMEOUT_MS: number = 10_000;

interface RootChoice {
  name: string | null;
  by: "only" | "unreferenced" | "guess" | "user";
  candidates: string[];
}

/** The core's `report` view. */
interface ReportView {
  revision: number;
  html: string;
  summary: string;
  status: string;
  root: RootChoice | null;
  timing: string;
}

type Action =
  | { type: "edit_schema"; index: number; text: string }
  | { type: "edit_instance"; index: number; text: string }
  | { type: "set_schemas"; documents: Doc[] }
  | { type: "set_instances"; documents: Doc[] }
  | { type: "choose_root"; name: string }
  | { type: "set_settings"; settings: Settings };

const PANES: readonly Pane[] = ["schema", "instance"];

const root: HTMLElement = document.querySelector("#playground")!;
const results: HTMLElement = root.querySelector("#results")!;
const summary: HTMLButtonElement = root.querySelector("#summary")!;
const timing: HTMLElement = root.querySelector("#timing")!;
const dialect: HTMLSelectElement = root.querySelector("#dialect")!;
const force: HTMLInputElement = root.querySelector("#force-dialect")!;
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
  settings: { dialect: dialect.value, force_dialect: force.checked, formats: formats() },
};

function docs(pane: Pane): Doc[] {
  return pane === "schema" ? state.schemas : state.instances;
}

// ---- Talking to the core: one batch in flight, later edits to the same document merged. ----
// A core that does not answer within TIMEOUT_MS, or whose worker fails, is stopped; the next
// change starts a new worker, booted from the page's state.

let worker: Worker | null = null;
let client: CoreClient | null = null;
/** The compiled core, kept for a restarted worker. */
let wasm: Promise<WebAssembly.Module> | null = null;
/** The worker was stopped: the next change starts a new one. */
let stopped: boolean = false;
/** A boot was sent and its first report has not come. */
let booting: boolean = false;
/** The revision the core reaches once it has applied every action sent, and the last drawn. */
let sent: number = 0;
let seen: number = 0;
let watchdog: ReturnType<typeof setTimeout> | null = null;
const queue: Action[] = [];
/** Shown above the results until the first change (why a shared link did not open). */
let notice: string | null = null;

function waiting(): boolean {
  return booting || seen < sent;
}

/** Start (or restart) the countdown while an answer is due; stop it when none is. */
function arm(): void {
  if (watchdog !== null) clearTimeout(watchdog);
  watchdog = waiting()
    ? setTimeout((): void => {
      stop(
        "Took too long",
        `Validation took more than ${TIMEOUT_MS / 1000} seconds and was stopped (a pattern or a schema may be ` +
          "too slow to evaluate). Edit to try again.",
      );
    }, TIMEOUT_MS)
    : null;
}

function sameSlot(a: Action, b: Action): boolean {
  if (a.type !== b.type) return false;
  if ("index" in a && "index" in b) return a.index === b.index;
  return true;
}

function pump(): void {
  if (!client || waiting()) return;
  for (const action of queue.splice(0)) {
    client.act(action);
    sent++;
  }
  arm();
}

function send(action: Action): void {
  notice = null;
  // A new worker's boot carries the page's state, as does the first boot: nothing to send.
  if (stopped) return void launch();
  if (!client) return;
  const at: number = queue.findIndex((queued: Action): boolean => sameSlot(queued, action));
  if (at === -1) queue.push(action);
  else queue[at] = action;
  pump();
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
  seen = view.revision;
  booting = false;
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
  drawRoot(view.root);
  drawDiagnostics();
  arm();
  pump();
}

/** Results replaced by one problem: why the core could not answer. */
function showProblem(line: string, title: string, detail: string): void {
  const section: HTMLElement = document.createElement("section");
  section.className = "result result--problem";
  const head: HTMLHeadingElement = document.createElement("h2");
  head.className = "result__head";
  const badge: HTMLSpanElement = document.createElement("span");
  badge.className = "badge badge--problem";
  badge.textContent = "Error";
  const name: HTMLSpanElement = document.createElement("span");
  name.className = "result__name";
  name.textContent = title;
  head.append(badge, name);
  const list: HTMLOListElement = document.createElement("ol");
  list.className = "errors";
  const item: HTMLLIElement = document.createElement("li");
  item.className = "error";
  const message: HTMLParagraphElement = document.createElement("p");
  message.className = "error__message";
  message.textContent = detail;
  item.append(message);
  list.append(item);
  section.append(head, list);
  results.replaceChildren(section);
  summary.textContent = line;
  summary.className = "summary summary--problem";
  root.dataset.status = "problem";
  timing.textContent = "";
  drawDiagnostics();
}

/** The core refused an action (it applied nothing, so its revision did not move): show why. */
function refused(error: string): void {
  sent--;
  showProblem("Change not applied", "The validator could not apply that change", error);
  arm();
  pump();
}

/** Stop the worker (it hung or failed) and say why; the next change starts a new one. */
function stop(line: string, detail: string): void {
  if (watchdog !== null) clearTimeout(watchdog);
  watchdog = null;
  worker?.terminate();
  worker = null;
  client = null;
  stopped = true;
  booting = false;
  sent = 0;
  seen = 0;
  queue.length = 0;
  showProblem(line, "Validation stopped", detail);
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
  const pane: Pane = box.dataset.pane as Pane;
  const pickFiles: HTMLInputElement = box.querySelector("input.file:not(.file--folder)")!;
  const pickFolder: HTMLInputElement = box.querySelector("input.file--folder")!;
  box.querySelector("[data-open=file]")!.addEventListener("click", (): void => pickFiles.click());
  box.querySelector("[data-open=folder]")!.addEventListener("click", (): void => pickFolder.click());
  for (const [picker, folder] of [[pickFiles, false], [pickFolder, true]] as const) {
    picker.addEventListener("change", async (): Promise<void> => {
      if (picker.files) open(pane, await readPicked(picker.files, folder));
      picker.value = "";
    });
  }

  // Dropping files or a folder onto a box opens them there.
  let depth: number = 0;
  const hasFiles = (event: DragEvent): boolean => event.dataTransfer?.types.includes("Files") ?? false;
  box.addEventListener("dragenter", (event: DragEvent): void => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    depth++;
    box.classList.add("is-dropping");
  });
  box.addEventListener("dragover", (event: DragEvent): void => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    event.dataTransfer!.dropEffect = "copy";
  });
  box.addEventListener("dragleave", (): void => {
    depth = Math.max(0, depth - 1);
    if (depth === 0) box.classList.remove("is-dropping");
  });
  box.addEventListener("drop", async (event: DragEvent): Promise<void> => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    depth = 0;
    box.classList.remove("is-dropping");
    open(pane, await readDropped(event.dataTransfer!));
  });
}

rootSelect.addEventListener("change", (): void => {
  state.root = rootSelect.value;
  send({ type: "choose_root", name: rootSelect.value });
});

function settingsChanged(): void {
  force.disabled = dialect.value === "auto";
  state.settings = { dialect: dialect.value, force_dialect: force.checked && !force.disabled, formats: formats() };
  send({ type: "set_settings", settings: state.settings });
}
dialect.addEventListener("change", settingsChanged);
force.addEventListener("change", settingsChanged);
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

shareButton.addEventListener("click", async (): Promise<void> => {
  const fragment: string | null = await encodeFragment(state);
  let label: string = "Link copied";
  if (fragment === null) {
    label = "Too large to share";
  } else {
    history.replaceState(null, "", fragment);
    try {
      await navigator.clipboard.writeText(location.href);
    } catch {
      label = "Link in address bar";
    }
  }
  shareButton.textContent = label;
  setTimeout((): void => {
    shareButton.textContent = "Share";
  }, 2000);
});

// ---- Start. ----

/** Load a shared link's state into the page, or say why it could not be. */
async function shared(): Promise<void> {
  const decoded: Decoded = await decodeFragment(location.hash);
  if (decoded.kind === "none") return;
  const request: Request | null = decoded.kind === "state" ? readRequest(decoded.state, choices()) : null;
  if (request) return load(request);
  notice = decoded.kind === "too-large"
    ? "This share link is too large to open (over 10 MB unpacked); showing the example instead."
    : "This share link is damaged; showing the example instead.";
}

function load(request: Request): void {
  state = request;
  dialect.value = request.settings.dialect;
  force.checked = request.settings.force_dialect;
  force.disabled = dialect.value === "auto";
  for (const radio of formatRadios) radio.checked = radio.value === request.settings.formats;
  for (const pane of PANES) show(pane, 0);
}

/** Start a worker running the core and boot it from the page's state. */
async function launch(): Promise<void> {
  stopped = false;
  const started: Worker = new Worker(root.dataset.worker!, { type: "module" });
  worker = started;
  wasm ??= WebAssembly.compileStreaming(fetch(root.dataset.wasm!));
  try {
    started.postMessage({ t: "module", module: await wasm });
  } catch (error) {
    wasm = null;
    started.postMessage({ t: "module", error: String(error) });
  }
  try {
    await connect(started);
  } catch (error) {
    if (worker !== started) return;
    started.terminate();
    worker = null;
    // A failed start (a flaky wasm fetch) is retried by the next change.
    stopped = true;
    summary.textContent = "The validator could not start in this browser";
    summary.className = "summary summary--problem";
    throw error;
  }
  if (worker !== started) return;
  started.addEventListener("message", (event: MessageEvent<FromWorker>): void => {
    if (worker !== started) return;
    // Every error reply answers an act this page sent: the page never calls the client's
    // restart or start, which could also produce one.
    if (event.data.t === "fail") stop("Validator failed", event.data.error);
    else if (event.data.t === "out" && event.data.error) refused(event.data.error);
  });
  started.addEventListener("error", (event: ErrorEvent): void => {
    if (worker === started) stop("Validator failed", event.message || "The validator's worker failed.");
  });
  queue.length = 0;
  sent = 0;
  seen = 0;
  booting = true;
  client = new CoreClient(started, (): object => state, (): undefined => undefined);
  client.watch<ReportView>("report", draw);
  arm();
}

async function start(): Promise<void> {
  await shared();
  await launch();
}

void start();
