function assertEquals(actual: unknown, expected: unknown): void {
  const [a, e]: string[] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) throw new Error(`expected ${e}, got ${a}`);
}

/** What has run once every timer already set has. */
function timers(): Promise<void> {
  return new Promise((resolve: () => void): void => {
    setTimeout(resolve);
  });
}

/** The little of an element that the layout uses. */
class StubElement extends EventTarget {
  readonly dataset: Record<string, string> = {};
  readonly classes: Set<string> = new Set();
  readonly classList = {
    contains: (name: string): boolean => this.classes.has(name),
    remove: (name: string): boolean => this.classes.delete(name),
    toggle: (name: string, on: boolean = !this.classes.has(name)): void => {
      if (on) this.classes.add(name);
      else this.classes.delete(name);
    },
  };
  readonly #selector: string;
  readonly #children: Record<string, StubElement>;

  constructor(selector: string, children: Record<string, StubElement> = {}) {
    super();
    this.#selector = selector;
    this.#children = children;
  }

  querySelector(selector: string): StubElement | null {
    return this.#children[selector] ?? null;
  }

  querySelectorAll(): StubElement[] {
    return [];
  }

  contains(): boolean {
    return true;
  }

  matches(selectors: string): boolean {
    return selectors.split(", ").includes(this.#selector);
  }

  setAttribute(): void {}
}

/** A playground on a phone held upright, wired by `setUpLayout`, and the window its presses reach. */
async function playground() {
  const page = new EventTarget();
  const portrait: EventTarget = Object.assign(new EventTarget(), { matches: true });
  Object.defineProperty(globalThis, "matchMedia", { value: (): EventTarget => portrait, configurable: true });
  Object.defineProperty(globalThis, "window", { value: page, configurable: true });
  const summary = new StubElement("#summary");
  const root = new StubElement("#playground", {
    "#split": new StubElement("#split"),
    "#inputs": new StubElement("#inputs"),
    "#divider-cols": new StubElement("#divider-cols"),
    "#summary": summary,
  });
  // Loaded here: the module reads `matchMedia` as it loads.
  const { setUpLayout } = await import("./layout.ts");
  setUpLayout(root as unknown as HTMLElement);
  /** Move the focus as a browser does: `focusout` of the one, then `focusin` of the other. */
  const focus = (from: StubElement | null, to: StubElement): void => {
    if (from) root.dispatchEvent(Object.assign(new Event("focusout"), { relatedTarget: to }));
    const focusin = new Event("focusin");
    Object.defineProperty(focusin, "target", { value: to });
    root.dispatchEvent(focusin);
  };
  return {
    editor: new StubElement("textarea"),
    button: new StubElement("button"),
    focus,
    press: (type: string): boolean => page.dispatchEvent(new Event(type)),
    tapSummary: (): boolean => summary.dispatchEvent(new Event("click")),
    state: (): string => [...root.classes].join(" "),
  };
}

Deno.test("leaving an editor by a press moves nothing until the press has ended", async (): Promise<void> => {
  const { editor, button, focus, press, state } = await playground();
  const states: string[] = [];
  focus(null, editor);
  press("mousedown");
  focus(editor, button);
  states.push(state());
  press("mouseup");
  states.push(state());
  await timers();
  states.push(state());
  assertEquals(states, ["is-typing", "is-typing", ""]);
});

Deno.test("leaving an editor by the keyboard ends typing at once", async (): Promise<void> => {
  const { editor, button, focus, state } = await playground();
  focus(null, editor);
  focus(editor, button);
  assertEquals(state(), "");
});

Deno.test("a jump from the expanded results into an editor closes them", async (): Promise<void> => {
  const { editor, button, focus, press, tapSummary, state } = await playground();
  const states: string[] = [];
  focus(null, editor);
  tapSummary();
  states.push(state());
  press("mousedown");
  focus(editor, button);
  press("mouseup");
  // The click comes before any timer, and focuses the editor again.
  focus(button, editor);
  await timers();
  states.push(state());
  assertEquals(states, ["is-typing is-expanded", "is-typing"]);
});
