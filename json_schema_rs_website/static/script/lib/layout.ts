/**
 * The playground's layout: draggable dividers, maximizing one pane, the phone's input tabs, and
 * the phone's one-line results while the keyboard is open. The split sizes are remembered on
 * this device.
 * @module
 */

import { afterPress } from "./press.ts";

/** Which input pane shows on a phone held upright. */
export type Pane = "schema" | "instance";

const STORE: string = "jsr.playground.split";
const MIN: number = 15;
const MAX: number = 85;

/** A phone held upright: results on top, one input below. */
export const phonePortrait: MediaQueryList = matchMedia("(max-width: 600px) and (orientation: portrait)");

function clamp(percent: number): number {
  return Math.min(MAX, Math.max(MIN, percent));
}

function remembered(): Record<string, number> {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(STORE) ?? "{}");
    return typeof parsed === "object" && parsed !== null ? parsed as Record<string, number> : {};
  } catch {
    return {};
  }
}

function remember(sizes: Record<string, number>): void {
  try {
    localStorage.setItem(STORE, JSON.stringify(sizes));
  } catch {
    // Storage is blocked: the split still works, it just is not remembered.
  }
}

/** Make `divider` resize `variable` on `root` as a share of `area`'s width or height. */
function draggable(
  root: HTMLElement,
  divider: HTMLElement,
  area: HTMLElement,
  variable: string,
  vertical: boolean,
  sizes: Record<string, number>,
): void {
  const set = (percent: number): void => {
    sizes[variable] = clamp(percent);
    root.style.setProperty(variable, `${sizes[variable]}%`);
  };
  if (typeof sizes[variable] === "number") set(sizes[variable]);

  divider.addEventListener("pointerdown", (down: PointerEvent): void => {
    down.preventDefault();
    divider.setPointerCapture(down.pointerId);
    divider.classList.add("is-dragging");
    const box: DOMRect = area.getBoundingClientRect();
    const move = (event: PointerEvent): void => {
      set(vertical ? ((event.clientY - box.top) / box.height) * 100 : ((event.clientX - box.left) / box.width) * 100);
    };
    const up = (): void => {
      divider.classList.remove("is-dragging");
      divider.removeEventListener("pointermove", move);
      remember(sizes);
    };
    divider.addEventListener("pointermove", move);
    divider.addEventListener("pointerup", up, { once: true });
    divider.addEventListener("pointercancel", up, { once: true });
  });

  divider.addEventListener("keydown", (event: KeyboardEvent): void => {
    const step: number = event.shiftKey ? 10 : 2;
    const back: string = vertical ? "ArrowUp" : "ArrowLeft";
    const forward: string = vertical ? "ArrowDown" : "ArrowRight";
    if (event.key !== back && event.key !== forward) return;
    event.preventDefault();
    set((sizes[variable] ?? 50) + (event.key === forward ? step : -step));
    remember(sizes);
  });
}

/** The layout's controls, wired. `show` reveals an input pane (for a jump to an error). */
export interface Layout {
  show(pane: Pane): void;
}

export function setUpLayout(root: HTMLElement): Layout {
  const split: HTMLElement = root.querySelector("#split")!;
  const inputs: HTMLElement = root.querySelector("#inputs")!;
  const sizes: Record<string, number> = remembered();
  draggable(root, root.querySelector("#divider-cols")!, split, "--split-x", false, sizes);
  // The codegen playground has one input, so no divider between inputs.
  const rows: HTMLElement | null = root.querySelector("#divider-rows");
  if (rows) draggable(root, rows, inputs, "--split-y", true, sizes);

  // Maximize: one box fills the playground; pressing again restores the split.
  for (const button of root.querySelectorAll<HTMLButtonElement>("[data-maximize]")) {
    const box: HTMLElement = button.closest(".box")!;
    const name: string = box.id === "output" ? "output" : box.dataset.pane!;
    button.addEventListener("click", (): void => {
      const on: boolean = root.dataset.max !== name;
      if (on) root.dataset.max = name;
      else delete root.dataset.max;
      for (const other of root.querySelectorAll<HTMLButtonElement>("[data-maximize]")) {
        other.setAttribute("aria-pressed", String(on && other === button));
      }
    });
  }

  // The phone's input tabs.
  const tabs: HTMLButtonElement[] = [...root.querySelectorAll<HTMLButtonElement>(".phone-tabs__tab")];
  const show = (pane: Pane): void => {
    split.dataset.show = pane;
    for (const tab of tabs) tab.setAttribute("aria-selected", String(tab.dataset.show === pane));
    if (root.dataset.max && root.dataset.max !== pane) {
      delete root.dataset.max;
      for (const button of root.querySelectorAll("[data-maximize]")) button.setAttribute("aria-pressed", "false");
    }
  };
  for (const tab of tabs) tab.addEventListener("click", (): void => show(tab.dataset.show as Pane));

  // While an editor has focus on a phone, the keyboard is up: results shrink to their status
  // line, which expands when tapped.
  const summary: HTMLButtonElement = root.querySelector("#summary")!;
  const typing = (on: boolean): void => {
    root.classList.toggle("is-typing", on);
    if (!on) root.classList.remove("is-expanded");
    summary.setAttribute("aria-expanded", String(!on || root.classList.contains("is-expanded")));
  };
  // Leaving an editor by a press waits for the press to end: growing the results at once would move the control
  // from under the finger, and the click would miss it.
  const settle: (then: () => void) => void = afterPress(window);
  let left: boolean = false;
  root.addEventListener("focusin", (event: FocusEvent): void => {
    if (!(event.target as HTMLElement).matches("textarea")) return;
    // A jump from the results into an editor comes back before they settled: they close over it all the same.
    if (left) root.classList.remove("is-expanded");
    left = false;
    if (phonePortrait.matches) typing(true);
  });
  root.addEventListener("focusout", (event: FocusEvent): void => {
    const next: Element | null = event.relatedTarget as Element | null;
    if (!next || !root.contains(next) || !next.matches("textarea, #summary")) {
      left = true;
      settle((): void => {
        if (left) typing(false);
      });
    }
  });
  summary.addEventListener("pointerdown", (event: PointerEvent): void => {
    // Keep the editor focused (and the keyboard up) while the results expand.
    if (root.classList.contains("is-typing")) event.preventDefault();
  });
  summary.addEventListener("click", (): void => {
    if (!root.classList.contains("is-typing")) return;
    root.classList.toggle("is-expanded");
    summary.setAttribute("aria-expanded", String(root.classList.contains("is-expanded")));
  });
  phonePortrait.addEventListener("change", (): void => typing(false));

  return { show };
}
