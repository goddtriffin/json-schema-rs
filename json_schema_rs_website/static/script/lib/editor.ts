/**
 * The editor boundary: the playground talks to its editors only through {@link Editor}, so the
 * plain textarea behind it can be swapped for another editor without touching the page.
 *
 * A textarea is the server-rendered page itself, so nothing swaps in after load and no editor
 * script is downloaded (DESIGN.md, *Website*, has the measurements). Beside it sits a gutter of
 * line numbers that marks the lines an error points to.
 * @module
 */

/** One editor pane. */
export interface Editor {
  /** The text. */
  getText(): string;
  /** Replace the text (opening a file, loading a link). */
  setText(text: string): void;
  /** Put the caret at 1-based `line` and UTF-16 `column`, scroll it into view and focus. */
  reveal(line: number, column: number): void;
  /** Mark these 1-based lines in the gutter. */
  setDiagnostics(lines: readonly number[]): void;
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

/** The editor for the textarea and the server-drawn gutter inside `host`. */
export function createEditor(host: HTMLElement): Editor {
  const input: HTMLTextAreaElement = host.querySelector(".editor__text")!;
  const gutter: HTMLDivElement = host.querySelector(".editor__gutter")!;
  const numbers: HTMLDivElement = host.querySelector(".editor__numbers")!;
  const marks: HTMLDivElement = host.querySelector(".editor__marks")!;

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
  };

  renumber();
  input.addEventListener("scroll", sync, { passive: true });
  input.addEventListener("input", () => {
    renumber();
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
      sync();
    },
    reveal(line: number, column: number): void {
      const text: string = input.value;
      let start: number = 0;
      for (let current: number = 1; current < line; current++) {
        const next: number = text.indexOf("\n", start);
        if (next === -1) break;
        start = next + 1;
      }
      const offset: number = Math.min(start + Math.max(column - 1, 0), text.length);
      input.focus({ preventScroll: true });
      input.setSelectionRange(offset, offset);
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
    onChange(listener: (text: string) => void): void {
      listeners.push(listener);
    },
  };
}
