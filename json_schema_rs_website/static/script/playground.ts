/**
 * The validator playground. The server renders the example already validated; this script
 * starts json-schema-rs in a module worker (the `json_schema_rs_playground` crate as wasm) and
 * validates again on every edit, file, setting or root choice, off the page's thread.
 * @module
 */

import { connect, CoreClient } from "./engine/client.ts";
import { createEditor, type Editor } from "./lib/editor.ts";
import { type Doc, readDropped, readPicked } from "./lib/files.ts";
import { type Layout, type Pane, setUpLayout } from "./lib/layout.ts";
import { decodeFragment, encodeFragment } from "./lib/share.ts";

interface Settings {
  dialect: string;
  force_dialect: boolean;
  formats: string;
}

/** What the core validates: the `json_schema_rs_playground::Request` JSON. */
interface Request {
  schemas: Doc[];
  root: string | null;
  instances: Doc[];
  settings: Settings;
}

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
  return root.querySelector<HTMLInputElement>("input[name=formats]:checked")?.value ?? "draft";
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

let client: CoreClient | null = null;
let sent: number = 0;
let seen: number = 0;
const queue: Action[] = [];

function sameSlot(a: Action, b: Action): boolean {
  if (a.type !== b.type) return false;
  if ("index" in a && "index" in b) return a.index === b.index;
  return true;
}

function pump(): void {
  if (!client || seen < sent) return;
  for (const action of queue.splice(0)) {
    client.act(action);
    sent++;
  }
}

function send(action: Action): void {
  // Before the core starts, the boot carries the page's state; nothing to send.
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
  results.innerHTML = view.html;
  summary.textContent = view.summary;
  summary.className = `summary summary--${view.status}`;
  root.dataset.status = view.status;
  timing.textContent = view.timing;
  drawRoot(view.root);
  drawDiagnostics();
  pump();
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
  const fragment: string = await encodeFragment(state);
  history.replaceState(null, "", fragment);
  let label: string = "Link copied";
  try {
    await navigator.clipboard.writeText(location.href);
  } catch {
    label = "Link in address bar";
  }
  shareButton.textContent = label;
  setTimeout((): void => {
    shareButton.textContent = "Share";
  }, 2000);
});

// ---- Start. ----

function isDocs(value: unknown): value is Doc[] {
  return Array.isArray(value) &&
    value.every((doc: unknown): boolean =>
      typeof doc === "object" && doc !== null &&
      typeof (doc as Doc).name === "string" && typeof (doc as Doc).text === "string"
    );
}

/** A shared link's state, when the URL holds one. */
async function shared(): Promise<Request | null> {
  const value: unknown = await decodeFragment(location.hash);
  if (typeof value !== "object" || value === null) return null;
  const request: Partial<Request> = value as Partial<Request>;
  if (!isDocs(request.schemas) || !isDocs(request.instances)) return null;
  const settings: Partial<Settings> = (request.settings ?? {}) as Partial<Settings>;
  return {
    schemas: request.schemas,
    root: typeof request.root === "string" ? request.root : null,
    instances: request.instances,
    settings: {
      dialect: typeof settings.dialect === "string" ? settings.dialect : "auto",
      force_dialect: settings.force_dialect === true,
      formats: typeof settings.formats === "string" ? settings.formats : "draft",
    },
  };
}

function load(request: Request): void {
  state = request;
  dialect.value = request.settings.dialect;
  force.checked = request.settings.force_dialect;
  force.disabled = dialect.value === "auto";
  const radio: HTMLInputElement | null = root.querySelector(`input[name=formats][value="${request.settings.formats}"]`);
  if (radio) radio.checked = true;
  for (const pane of PANES) show(pane, 0);
}

async function start(): Promise<void> {
  const fromLink: Request | null = await shared();
  if (fromLink) load(fromLink);

  const worker: Worker = new Worker(root.dataset.worker!, { type: "module" });
  try {
    const module: WebAssembly.Module = await WebAssembly.compileStreaming(fetch(root.dataset.wasm!));
    worker.postMessage({ t: "module", module });
  } catch (error) {
    worker.postMessage({ t: "module", error: String(error) });
  }
  try {
    await connect(worker);
  } catch (error) {
    summary.textContent = "The validator could not start in this browser";
    summary.className = "summary summary--problem";
    throw error;
  }
  queue.length = 0;
  client = new CoreClient(worker, (): object => state, (): undefined => undefined);
  client.watch<ReportView>("report", draw);
}

void start();
