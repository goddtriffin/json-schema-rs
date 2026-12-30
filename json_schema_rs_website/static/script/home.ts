/**
 * The home page's small validator: one schema and one instance, the full playground's core
 * ({@link startValidator}) behind them. The server renders the example already validated; the
 * worker starts once the playground nears the viewport or takes focus, and validates again on
 * every edit. Its "Open in the full playground" link carries the documents over in a share link.
 * @module
 */

import { createEditor, type Editor } from "./lib/editor.ts";
import { DEFAULT_DIALECT, DEFAULT_FORMATS, type Request } from "./lib/request.ts";
import { encodeFragment } from "./lib/share.ts";
import { type Problem, problemSection } from "./lib/problems.ts";
import { type ReportView, startValidator, type Validator } from "./lib/validator.ts";

type Pane = "schema" | "instance";

const root: HTMLElement = document.querySelector("#mini")!;
const results: HTMLElement = root.querySelector("#mini-results")!;
const summary: HTMLElement = root.querySelector("#mini-summary")!;
const openLink: HTMLAnchorElement = document.querySelector("#mini-open")!;
const fullPath: string = openLink.pathname;

const hosts: Record<Pane, HTMLElement> = {
  schema: root.querySelector("#mini-schema")!,
  instance: root.querySelector("#mini-instance")!,
};
const editors: Record<Pane, Editor> = {
  schema: createEditor(hosts.schema),
  instance: createEditor(hosts.instance),
};

/** The page's copy of what the core holds, to boot it and to carry to the full playground. */
const state: Request = {
  schemas: [{ name: hosts.schema.dataset.name!, text: editors.schema.getText() }],
  root: null,
  instances: [{ name: hosts.instance.dataset.name!, text: editors.instance.getText() }],
  settings: {
    dialect: DEFAULT_DIALECT,
    force_dialect: false,
    formats: DEFAULT_FORMATS,
    lenient_refs: false,
    lenient_booleans: false,
    lenient_draft3_keywords: false,
    reject_duplicate_keys: false,
  },
  demo: true,
};

/** Mark the lines the results point to. */
function drawDiagnostics(): void {
  for (const pane of ["schema", "instance"] as const) {
    const lines: number[] = [];
    for (const jump of results.querySelectorAll<HTMLElement>(`.jump[data-pane="${pane}"]`)) {
      lines.push(Number(jump.dataset.line));
    }
    editors[pane].setDiagnostics(lines);
  }
}

function setSummary(text: string, status: string): void {
  summary.textContent = text;
  summary.className = `summary summary--${status}`;
  root.dataset.status = status;
}

const validator: Validator = startValidator({
  worker: root.dataset.worker!,
  wasm: root.dataset.wasm!,
  state: (): Request => state,
  draw(view: ReportView): void {
    results.innerHTML = view.html;
    setSummary(view.summary, view.status);
    drawDiagnostics();
  },
  problem(problem: Problem, line: string, title: string, detail: string): void {
    results.replaceChildren(problemSection(problem, title, detail));
    setSummary(line, "problem");
    drawDiagnostics();
  },
});

let started: boolean = false;
function start(): void {
  if (started) return;
  started = true;
  observer.disconnect();
  void validator.start();
}

// Start the core (and download it) only for a visitor who reaches the playground.
const observer: IntersectionObserver = new IntersectionObserver(
  (entries: IntersectionObserverEntry[]): void => {
    if (entries.some((entry: IntersectionObserverEntry): boolean => entry.isIntersecting)) start();
  },
  { rootMargin: "200px" },
);
observer.observe(root);
root.addEventListener("focusin", start);

/** The link's latest request: an older encoding that finishes later is dropped. */
let linked: number = 0;
async function updateLink(): Promise<void> {
  const ticket: number = ++linked;
  const fragment: string | null = await encodeFragment(state);
  if (ticket !== linked) return;
  // Too large for a link: the full playground opens on its example.
  openLink.href = fragment === null ? fullPath : fullPath + fragment;
}

for (const pane of ["schema", "instance"] as const) {
  editors[pane].onChange((text: string): void => {
    (pane === "schema" ? state.schemas : state.instances)[0].text = text;
    validator.send({ type: pane === "schema" ? "edit_schema" : "edit_instance", index: 0, text });
    void updateLink();
  });
}

// A result's location button moves the caret to what it points at.
results.addEventListener("click", (event: MouseEvent): void => {
  const jump: HTMLElement | null = (event.target as HTMLElement).closest(".jump");
  if (!jump) return;
  editors[jump.dataset.pane as Pane].reveal(Number(jump.dataset.line), Number(jump.dataset.col));
});

drawDiagnostics();
