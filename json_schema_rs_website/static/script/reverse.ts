/**
 * The reverse codegen examples: every example's Rust and its schema in every dialect are already
 * on the page (the server renders them from the committed, test-checked schema files). This
 * script only shows the picked pair, copies either pane, and points "Open in the validator" at a
 * share link holding the shown schema and the example's valid instance. The `#fragment` names the
 * example, so a link can open it.
 * @module
 */

import { setUpLayout } from "./lib/layout.ts";
import type { Request } from "./lib/request.ts";
import { encodeFragment, flash } from "./lib/share.ts";

const root: HTMLElement = document.querySelector("#playground")!;
const exampleSelect: HTMLSelectElement = root.querySelector("#example")!;
const dialectSelect: HTMLSelectElement = root.querySelector("#dialect")!;
const validateLink: HTMLAnchorElement = root.querySelector("#validate")!;
const sources: HTMLElement[] = [...root.querySelectorAll<HTMLElement>("#sources [data-example]")];
const schemas: HTMLElement[] = [...root.querySelectorAll<HTMLElement>("#schemas [data-example]")];
setUpLayout(root);

const VALIDATE_PATH: string = validateLink.pathname;

function shown(panes: HTMLElement[]): HTMLElement | undefined {
  return panes.find((pane: HTMLElement): boolean => !pane.hidden);
}

/** The shown pane's code as plain text, or null when it shows errors instead. */
function code(panes: HTMLElement[]): string | null {
  return shown(panes)?.querySelector("pre code")?.textContent ?? null;
}

/** Point the validator link at the shown schema; hidden for dialects the validator does not read. */
let linking: number = 0;
async function link(): Promise<void> {
  const option: HTMLOptionElement | undefined = dialectSelect.selectedOptions[0];
  const text: string | null = code(schemas);
  const ticket: number = ++linking;
  validateLink.hidden = text === null || option?.dataset.validates !== "true";
  validateLink.href = VALIDATE_PATH;
  if (validateLink.hidden || text === null) return;
  const request: Request = {
    schemas: [{ name: "schema.json", text }],
    root: null,
    instances: [{ name: "instance.json", text: shown(sources)?.dataset.instance ?? "{}" }],
    settings: { dialect: "auto", force_dialect: false, formats: "draft" },
  };
  const fragment: string | null = await encodeFragment(request);
  if (ticket === linking && fragment !== null) validateLink.href = VALIDATE_PATH + fragment;
}

function show(): void {
  const example: string = exampleSelect.value;
  const dialect: string = dialectSelect.value;
  for (const pane of sources) pane.hidden = pane.dataset.example !== example;
  for (const pane of schemas) pane.hidden = pane.dataset.example !== example || pane.dataset.dialect !== dialect;
  void link();
}

/** Open the example the `#fragment` names, if it names one. */
function fromHash(): void {
  const slug: string = decodeURIComponent(location.hash.slice(1));
  if ([...exampleSelect.options].some((option: HTMLOptionElement): boolean => option.value === slug)) {
    exampleSelect.value = slug;
  }
  show();
}

exampleSelect.addEventListener("change", (): void => {
  history.replaceState(null, "", `#${exampleSelect.value}`);
  show();
});
dialectSelect.addEventListener("change", show);
addEventListener("hashchange", fromHash);
// A browser may restore the selects from an earlier visit: show what they hold.
fromHash();

/** Make `button` copy the shown pane's code, reporting in its label for two seconds. */
function copier(button: HTMLButtonElement, panes: HTMLElement[]): void {
  const label: HTMLElement = button.querySelector(".output-action__label")!;
  const report = (text: string): void => {
    button.classList.add("is-flashing");
    flash(label, text);
    setTimeout((): void => button.classList.remove("is-flashing"), 2000);
  };
  button.addEventListener("click", async (): Promise<void> => {
    const text: string | null = code(panes);
    if (text === null) return;
    try {
      await navigator.clipboard.writeText(text);
      report("Copied");
    } catch {
      report("Copy blocked");
    }
  });
}

copier(root.querySelector("#copy-source")!, sources);
copier(root.querySelector("#copy-schema")!, schemas);
