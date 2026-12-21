/**
 * The editor boundary: the playground talks to its editors only through {@link Editor}, so the
 * plain textarea behind it can be swapped for another editor without touching the page.
 *
 * A textarea is the server-rendered page itself, so nothing swaps in after load and no editor
 * script is downloaded (DESIGN.md, *Website*, has the measurements). Beside it sits a gutter of
 * line numbers that marks the lines an error points to. An editor whose markup has an
 * `.editor__spans` layer behind the textarea also underlines the exact spans problems cover.
 * @module
 */

/** A range of the text: 1-based lines, 1-based UTF-16 columns, the end exclusive. */
export interface Span {
  line: number;
  column: number;
  endLine: number;
  endColumn: number;
}

/** One editor pane. */
export interface Editor {
  /** The text. */
  getText(): string;
  /** Replace the text (opening a file, loading a link). */
  setText(text: string): void;
  /**
   * Put the caret at 1-based `line` and UTF-16 `column` (selecting up to `end`, when given), scroll
   * it into view and focus.
   */
  reveal(line: number, column: number, end?: { line: number; column: number }): void;
  /** Mark these 1-based lines in the gutter. */
  setDiagnostics(lines: readonly number[]): void;
  /** Underline these spans (an editor without a spans layer ignores them). */
  setSpans(spans: readonly Span[]): void;
  /** Called with the text after every edit the visitor makes. */
  onChange(listener: (text: string) => void): void;
  /** The element that takes focus. */
  readonly input: HTMLTextAreaElement;
}

/** Count of lines in `text` (one more than its newlines). */
function lineCount(text: string): number {
  let count: number = 1;
  let at: number = text.indexOf("\n");
  while (at !== -1) {
    count++;
    at = text.indexOf("\n", at + 1);
  }
  return count;
}

/** The UTF-16 offset of 1-based `line` and `column` in `text`, clamped to it. */
export function offsetOf(text: string, line: number, column: number): number {
  let start: number = 0;
  for (let current: number = 1; current < line; current++) {
    const next: number = text.indexOf("\n", start);
    if (next === -1) return text.length;
    start = next + 1;
  }
  const end: number = text.indexOf("\n", start);
  const lineEnd: number = end === -1 ? text.length : end;
  return Math.min(start + Math.max(column - 1, 0), lineEnd);
}

/**
 * Each span as offsets into `text`, sorted and without overlaps. An empty span covers the
 * character after it (or the one before at a line's end), so every problem shows.
 */
export function spanOffsets(text: string, spans: readonly Span[]): [number, number][] {
  const ranges: [number, number][] = spans.map((span: Span): [number, number] => {
    let start: number = offsetOf(text, span.line, span.column);
    let end: number = Math.max(start, offsetOf(text, span.endLine, span.endColumn));
    if (end === start) {
      if (start < text.length && text[start] !== "\n") end = start + 1;
      else if (start > 0 && text[start - 1] !== "\n") start -= 1;
    }
    return [start, end];
  }).filter(([start, end]: [number, number]): boolean => end > start);
  ranges.sort((a: [number, number], b: [number, number]): number => a[0] - b[0]);
  const merged: [number, number][] = [];
  for (const range of ranges) {
    const last: [number, number] | undefined = merged[merged.length - 1];
    if (last && range[0] <= last[1]) last[1] = Math.max(last[1], range[1]);
    else merged.push([range[0], range[1]]);
  }
  return merged;
}

/** The editor for the textarea and the server-drawn gutter inside `host`. */
export function createEditor(host: HTMLElement): Editor {
  const input: HTMLTextAreaElement = host.querySelector(".editor__text")!;
  const gutter: HTMLDivElement = host.querySelector(".editor__gutter")!;
  const numbers: HTMLDivElement = host.querySelector(".editor__numbers")!;
  const marks: HTMLDivElement = host.querySelector(".editor__marks")!;
  const spansLayer: HTMLDivElement | null = host.querySelector(".editor__spans");
  let spans: readonly Span[] = [];

  // The server drew the numbers for the text it sent; a browser restoring a form may have changed it.
  let shown: number = 0;
  const listeners: ((text: string) => void)[] = [];

  const renumber = (): void => {
    const count: number = lineCount(input.value);
    if (count === shown) return;
    shown = count;
    const lines: string[] = new Array<string>(count);
    for (let line: number = 0; line < count; line++) lines[line] = String(line + 1);
    // A trailing line keeps the gutter scrollable as far as the textarea, past its scrollbar.
    numbers.textContent = lines.join("\n") + "\n ";
  };

  const sync = (): void => {
    gutter.scrollTop = input.scrollTop;
    if (spansLayer) {
      spansLayer.scrollTop = input.scrollTop;
      spansLayer.scrollLeft = input.scrollLeft;
    }
  };

  /** Draw the spans behind the text: the same text, invisible, with each span in a `<mark>`. */
  const drawSpans = (): void => {
    if (!spansLayer) return;
    const text: string = input.value;
    const nodes: Node[] = [];
    let at: number = 0;
    for (const [start, end] of spanOffsets(text, spans)) {
      if (start > at) nodes.push(document.createTextNode(text.slice(at, start)));
      const mark: HTMLElement = document.createElement("mark");
      mark.className = "editor__span";
      mark.textContent = text.slice(start, end);
      nodes.push(mark);
      at = end;
    }
    // The rest, and a trailing line so the layer scrolls as far as the textarea.
    nodes.push(document.createTextNode(text.slice(at) + "\n "));
    spansLayer.replaceChildren(...nodes);
    sync();
  };

  renumber();
  input.addEventListener("scroll", sync, { passive: true });
  input.addEventListener("input", () => {
    renumber();
    // The spans were for the text before this edit: they go until the core answers for this one.
    if (spans.length > 0) {
      spans = [];
      drawSpans();
    }
    for (const listener of listeners) listener(input.value);
  });

  return {
    input,
    getText: (): string => input.value,
    setText(text: string): void {
      input.value = text;
      input.scrollTop = 0;
      input.scrollLeft = 0;
      renumber();
      spans = [];
      drawSpans();
      sync();
    },
    reveal(line: number, column: number, end?: { line: number; column: number }): void {
      const text: string = input.value;
      let start: number = 0;
      for (let current: number = 1; current < line; current++) {
        const next: number = text.indexOf("\n", start);
        if (next === -1) break;
        start = next + 1;
      }
      const offset: number = Math.min(start + Math.max(column - 1, 0), text.length);
      const until: number = end ? Math.max(offset, offsetOf(text, end.line, end.column)) : offset;
      input.focus({ preventScroll: true });
      input.setSelectionRange(offset, until);
      const height: number = parseFloat(getComputedStyle(input).lineHeight) || 20;
      input.scrollTop = Math.max(0, (line - 1) * height - input.clientHeight / 3);
      sync();
    },
    setDiagnostics(lines: readonly number[]): void {
      const unique: number[] = [...new Set(lines)];
      marks.replaceChildren(
        ...unique.map((line: number): HTMLDivElement => {
          const mark: HTMLDivElement = document.createElement("div");
          mark.className = "editor__mark";
          mark.style.top = `calc(${line - 1} * var(--line) * 1em + 8px)`;
          return mark;
        }),
      );
    },
    setSpans(next: readonly Span[]): void {
      // Without spans the layer is invisible, so it need not follow the text.
      if (next.length === 0 && spans.length === 0) return;
      spans = next;
      drawSpans();
    },
    onChange(listener: (text: string) => void): void {
      listeners.push(listener);
    },
  };
}
