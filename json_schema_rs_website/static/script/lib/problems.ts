/**
 * The problems the pages report themselves, when the core cannot: each has a permanent code and name from
 * the registry (`json_schema_rs/src/diagnostics.rs`, area 09) and links to the page that explains it, like the
 * core's own (`open_problem` in `json_schema_rs_playground/src/html.rs`). A test of the site
 * (`src/diagnostics.rs`) checks this list against the registry.
 * @module
 */

/** A registry entry a page reports. */
export interface Problem {
  readonly code: string;
  readonly name: string;
}

/** The core took too long and was stopped. */
export const TIMEOUT: Problem = { code: "JSRS09001", name: "playground-timeout" };
/** The core's worker failed in the middle of a run. */
export const WORKER_FAILED: Problem = { code: "JSRS09002", name: "playground-worker-failed" };
/** The core refused a change. */
export const CHANGE_REFUSED: Problem = { code: "JSRS09003", name: "playground-change-refused" };
/** The core did not load. */
export const START_FAILED: Problem = { code: "JSRS09004", name: "playground-start-failed" };
/** A share link's input is over the size limit, made or opened. */
export const LINK_TOO_LARGE: Problem = { code: "JSRS09006", name: "share-link-too-large" };
/** A share link does not hold what a page reads. */
export const LINK_DAMAGED: Problem = { code: "JSRS09007", name: "share-link-damaged" };

/** A problem and what to say about it, shown over the results until the next change. */
export interface Notice {
  problem: Problem;
  detail: string;
}

/** The page that explains `problem`. */
export function problemUrl(problem: Problem): string {
  return `https://jsonschemars.com/diagnostics/${problem.code.toLowerCase()}-${problem.name}`;
}

/** Fill `line` with `problem`'s code and name, linked to its page, then `detail`. */
function describe(line: HTMLElement, problem: Problem, detail: string): void {
  const link: HTMLAnchorElement = document.createElement("a");
  link.className = "error__code";
  link.href = problemUrl(problem);
  link.target = "_blank";
  link.rel = "noopener";
  link.textContent = `[${problem.code}] ${problem.name}`;
  line.append(link, `: ${detail}`);
}

/** A results pane's content when the core could not answer: one problem, titled. */
export function problemSection(problem: Problem, title: string, detail: string): HTMLElement {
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
  describe(message, problem, detail);
  item.append(message);
  list.append(item);
  section.append(head, list);
  return section;
}

/**
 * Show `notice` over the bottom edge of `results`, in place of the one there. It comes after what the pane shows, so
 * scrolling reaches what it covers. The stylesheet takes its height (`--notice`, kept up to date here) back out of the
 * pane's, so nothing on screen moves.
 */
export function showNotice(results: HTMLElement, notice: Notice): void {
  results.querySelector(":scope > [data-notice]")?.remove();
  const note: HTMLParagraphElement = document.createElement("p");
  note.className = "note";
  note.dataset.notice = "";
  note.setAttribute("role", "status");
  describe(note, notice.problem, notice.detail);
  results.append(note);
  const fit = (): void => {
    const height: number = note.getBoundingClientRect().height;
    // Zero while the pane is hidden (or the notice is gone): the last height still holds.
    if (height > 0) results.style.setProperty("--notice", `${height}px`);
  };
  // At once, so that no frame shows the pane grown; then whenever the notice wraps differently, or its pane shows again.
  fit();
  new ResizeObserver(fit).observe(note);
}

/** Why a share link that did not open did not. */
export function linkNotice(kind: "too-large" | "damaged"): Notice {
  return kind === "too-large"
    ? {
      problem: LINK_TOO_LARGE,
      detail: "This share link is too large to open (over 10 MB unpacked); showing the example instead.",
    }
    : { problem: LINK_DAMAGED, detail: "This share link is damaged; showing the example instead." };
}
