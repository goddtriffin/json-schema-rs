/**
 * The playground core, as a page talks to it: json-schema-rs (the `json_schema_rs_playground`
 * crate as wasm) in a module worker, off the page's thread. The full validator playground, the
 * home page's small one, the codegen playground and the reverse codegen playground all drive it
 * through {@link startValidator}; the codegen pages boot it with `tool: "codegen"` or
 * `tool: "reverse"` (from a wasm built with the reverse feature) and name their work in {@link Words}.
 *
 * One batch of actions is in flight at a time, and later edits to the same document merge into
 * the queued one. A core that does not answer within {@link TIMEOUT_MS}, or whose worker fails, is
 * stopped; the next change starts a new worker, booted from the page's state.
 * @module
 */

import { connect, CoreClient } from "../engine/client.ts";
import type { FromWorker } from "../engine/protocol.ts";
import type { Doc } from "./files.ts";
import type { CodegenSettings, ReverseSettings, Settings } from "./request.ts";

/** How long the core may take to answer before its worker is stopped (a pathological pattern). */
export const TIMEOUT_MS: number = 10_000;

export interface RootChoice {
  name: string | null;
  by: "only" | "unreferenced" | "guess" | "user";
  candidates: string[];
}

/** The core's `report` view. */
export interface ReportView {
  revision: number;
  html: string;
  summary: string;
  status: string;
  root: RootChoice | null;
  timing: string;
  /**
   * The codegen playground's generated Rust (to copy) and the file name to download it under. The reverse
   * playground's schema is only in `html`; its `file` is null while there is none.
   */
  code?: string | null;
  file?: string | null;
  /** The reverse playground's types that can be the root, the one generated, and whether its schema opens in the validator. */
  roots?: string[];
  reverse_root?: string | null;
  validates?: boolean;
  /** How many warnings the reverse playground's `html` lists. */
  warnings?: number;
}

export type Action =
  | { type: "edit_schema"; index: number; text: string }
  | { type: "edit_instance"; index: number; text: string }
  | { type: "set_schemas"; documents: Doc[] }
  | { type: "set_instances"; documents: Doc[] }
  | { type: "choose_root"; name: string }
  | { type: "set_settings"; settings: Settings }
  | { type: "set_codegen_settings"; settings: CodegenSettings }
  | { type: "edit_source"; text: string }
  | { type: "set_source"; text: string }
  | { type: "set_reverse_settings"; settings: ReverseSettings };

/** How a page names the core's work in what it shows when the core cannot answer. */
export interface Words {
  /** The batch took too long: why it was stopped. */
  slow: string;
  /** The title over a stop's reason. */
  stopped: string;
  /** The worker failed. */
  failed: string;
  /** The core refused a change. */
  refused: string;
}

const VALIDATOR_WORDS: Words = {
  slow: `Validation took more than ${TIMEOUT_MS / 1000} seconds and was stopped (a pattern or a schema may be ` +
    "too slow to evaluate). Edit to try again.",
  stopped: "Validation stopped",
  failed: "Validator failed",
  refused: "The validator could not apply that change",
};

/** What the page gives the core and what it draws. */
export interface Page {
  /** The worker script's and the wasm's (hashed) URLs. */
  worker: string;
  wasm: string;
  /** The page's copy of what the core holds: a (re)started worker boots from it. */
  state(): object;
  /** How the page names the core's work; the validator's words by default. */
  words?: Words;
  /** Draw a report. */
  draw(view: ReportView): void;
  /** Replace the results with one problem: why the core could not answer. */
  problem(line: string, title: string, detail: string): void;
  /** The worker could not start (a flaky wasm fetch); the next change tries again. */
  startFailed(): void;
}

/** The running validator. */
export interface Validator {
  /** Start the worker (the page's state boots it). Never rejects: a failed start calls `startFailed`. */
  start(): Promise<void>;
  /** Apply a change the page has already made to its state. */
  send(action: Action): void;
}

function sameSlot(a: Action, b: Action): boolean {
  if (a.type !== b.type) return false;
  if ("index" in a && "index" in b) return a.index === b.index;
  return true;
}

/**
 * A fetch that never got a response: the network dropped, or leaving the page aborted it. Nothing
 * is wrong with the site, so it is not reported; the next change tries again.
 */
export class NetworkFailure extends Error {
  override name: string = "NetworkFailure";
}

/**
 * The core's wasm response. A fetch that gets no response is a {@link NetworkFailure}; a response
 * that is not 2xx is a plain error, reported like any other.
 */
export async function fetchCore(url: string, fetcher: (url: string) => Promise<Response> = fetch): Promise<Response> {
  let response: Response;
  try {
    response = await fetcher(url);
  } catch (error) {
    throw new NetworkFailure(String(error), { cause: error });
  }
  if (!response.ok) throw new Error(`the core's wasm (${url}) answered HTTP ${response.status}`);
  return response;
}

/** Whether `error` is an expected network failure ({@link NetworkFailure}, or an aborted fetch), kept out of error reports. */
export function isNetworkFailure(error: unknown): boolean {
  return error instanceof NetworkFailure || (error instanceof DOMException && error.name === "AbortError");
}

/** The validator for `page`; nothing runs until {@link Validator.start}. */
export function startValidator(page: Page): Validator {
  const words: Words = page.words ?? VALIDATOR_WORDS;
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

  function waiting(): boolean {
    return booting || seen < sent;
  }

  /** Start (or restart) the countdown while an answer is due; stop it when none is. */
  function arm(): void {
    if (watchdog !== null) clearTimeout(watchdog);
    watchdog = waiting()
      ? setTimeout((): void => {
        stop("Took too long", words.slow);
      }, TIMEOUT_MS)
      : null;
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
    // A new worker's boot carries the page's state, as does the first boot: nothing to send.
    if (stopped) return void launch();
    if (!client) return;
    const at: number = queue.findIndex((queued: Action): boolean => sameSlot(queued, action));
    if (at === -1) queue.push(action);
    else queue[at] = action;
    pump();
  }

  function draw(view: ReportView): void {
    seen = view.revision;
    booting = false;
    page.draw(view);
    arm();
    pump();
  }

  /** The core refused an action (it applied nothing, so its revision did not move): show why. */
  function refused(error: string): void {
    sent--;
    page.problem("Change not applied", words.refused, error);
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
    page.problem(line, words.stopped, detail);
  }

  /**
   * {@link boot}, never rejecting: a failed start (a dropped wasm fetch, a blocked worker) shows
   * the page's start failure and is retried by the next change. It goes to the error reports as an
   * uncaught error would, unless it is a {@link isNetworkFailure network failure}.
   */
  async function launch(): Promise<void> {
    try {
      await boot();
    } catch (error) {
      stopped = true;
      page.startFailed();
      if (!isNetworkFailure(error)) reportError(error);
    }
  }

  /** Start a worker running the core and boot it from the page's state. */
  async function boot(): Promise<void> {
    stopped = false;
    const started: Worker = new Worker(page.worker, { type: "module" });
    worker = started;
    wasm ??= WebAssembly.compileStreaming(fetchCore(page.wasm));
    try {
      started.postMessage({ t: "module", module: await wasm });
    } catch (error) {
      wasm = null;
      // The worker would only echo it back as a plain error: keep it whole, so it can stay quiet.
      if (isNetworkFailure(error)) {
        started.terminate();
        if (worker === started) worker = null;
        throw error;
      }
      started.postMessage({ t: "module", error: String(error) });
    }
    try {
      await connect(started);
    } catch (error) {
      if (worker !== started) return;
      started.terminate();
      worker = null;
      throw error;
    }
    if (worker !== started) return;
    started.addEventListener("message", (event: MessageEvent<FromWorker>): void => {
      if (worker !== started) return;
      // Every error reply answers an act this page sent: the page never calls the client's
      // restart or start, which could also produce one.
      if (event.data.t === "fail") stop(words.failed, event.data.error);
      else if (event.data.t === "out" && event.data.error) refused(event.data.error);
    });
    started.addEventListener("error", (event: ErrorEvent): void => {
      if (worker === started) stop(words.failed, event.message || "Its worker failed.");
    });
    queue.length = 0;
    sent = 0;
    seen = 0;
    booting = true;
    client = new CoreClient(started, (): object => page.state(), (): undefined => undefined);
    client.watch<ReportView>("report", draw);
    arm();
  }

  return { start: launch, send };
}

/** A results pane's content when the core could not answer: one problem, titled. */
export function problemSection(title: string, detail: string): HTMLElement {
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
  return section;
}
