import { linkNotice, problemSection, problemUrl, showNotice, TIMEOUT } from "./problems.ts";

function assertEquals(actual: unknown, expected: unknown): void {
  const [a, e]: string[] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) throw new Error(`expected ${e}, got ${a}`);
}

Deno.test("a problem links to its registry page", (): void => {
  assertEquals(problemUrl(TIMEOUT), "https://jsonschemars.com/diagnostics/jsrs09001-playground-timeout");
});

Deno.test("a link that did not open says which problem it has", (): void => {
  assertEquals(
    [linkNotice("too-large").problem.code, linkNotice("damaged").problem.code],
    ["JSRS09006", "JSRS09007"],
  );
});

/** The little of an element that building a problem uses. `html` keeps only the links: they are what is tested. */
class StubElement {
  readonly dataset: Record<string, string> = {};
  readonly styles: Record<string, string> = {};
  readonly style = {
    setProperty: (name: string, value: string): void => {
      this.styles[name] = value;
    },
  };
  href = "";
  readonly #tag: string;
  #children: (StubElement | string)[] = [];

  constructor(tag: string) {
    this.#tag = tag;
  }

  set textContent(text: string) {
    this.#children = [text];
  }

  append(...children: (StubElement | string)[]): void {
    this.#children.push(...children);
  }

  /** Taller with each child, as a pane that follows its content is. */
  getBoundingClientRect(): { height: number } {
    return { height: this.#children.length * 100 };
  }

  querySelector(): null {
    return null;
  }

  setAttribute(): void {}

  html(): string {
    const inner: string = this.#children.map((child): string => typeof child === "string" ? child : child.html())
      .join("");
    return this.#tag === "a" ? `<a href="${this.href}">${inner}</a>` : inner;
  }
}

/** What `build` returns when `document` makes stub elements. */
function withStubDocument(build: () => StubElement): string {
  const document = { createElement: (tag: string): StubElement => new StubElement(tag) };
  Object.defineProperty(globalThis, "document", { value: document, configurable: true });
  try {
    return build().html();
  } finally {
    Reflect.deleteProperty(globalThis, "document");
  }
}

const TIMEOUT_LINK: string =
  '<a href="https://jsonschemars.com/diagnostics/jsrs09001-playground-timeout">[JSRS09001] playground-timeout</a>';

Deno.test("a notice links its code to the code's page", (): void => {
  const actual: string = withStubDocument((): StubElement => {
    const results = new StubElement("div");
    showNotice(results as unknown as HTMLElement, { problem: TIMEOUT, detail: "Too slow." });
    return results;
  });
  assertEquals(actual, `${TIMEOUT_LINK}: Too slow.`);
});

Deno.test("a notice comes after the results, whose height is kept", (): void => {
  const results = new StubElement("div");
  results.append("results ");
  const actual: string = withStubDocument((): StubElement => {
    showNotice(results as unknown as HTMLElement, { problem: TIMEOUT, detail: "Too slow." });
    return results;
  });
  assertEquals([actual, results.styles], [`results ${TIMEOUT_LINK}: Too slow.`, { "--kept": "100px" }]);
});

Deno.test("a problem in place of the results links its code to the code's page", (): void => {
  const actual: string = withStubDocument((): StubElement =>
    problemSection(TIMEOUT, "Stopped", "Too slow.") as unknown as StubElement
  );
  assertEquals(actual, `ErrorStopped${TIMEOUT_LINK}: Too slow.`);
});
