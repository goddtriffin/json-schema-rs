import { offsetOf, spanOffsets } from "./editor.ts";

function assertEquals(actual: unknown, expected: unknown): void {
  const [a, e]: [string, string] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) throw new Error(`expected ${e}, got ${a}`);
}

const TEXT: string = "struct A {\n    b: Instant,\n}";

Deno.test("an offset counts 1-based lines and UTF-16 columns, clamped to its line", (): void => {
  assertEquals(
    [offsetOf(TEXT, 1, 1), offsetOf(TEXT, 2, 8), offsetOf(TEXT, 1, 99), offsetOf(TEXT, 9, 1)],
    [0, 18, 10, TEXT.length],
  );
});

Deno.test("a span covers its range, end exclusive", (): void => {
  assertEquals(spanOffsets(TEXT, [{ line: 2, column: 8, endLine: 2, endColumn: 15 }]), [[18, 25]]);
});

Deno.test("an empty span covers the character after it, or before it at a line's end", (): void => {
  assertEquals(
    spanOffsets(TEXT, [
      { line: 1, column: 1, endLine: 1, endColumn: 1 },
      { line: 1, column: 11, endLine: 1, endColumn: 11 },
    ]),
    [[0, 1], [9, 10]],
  );
});

Deno.test("overlapping spans merge, in text order", (): void => {
  assertEquals(
    spanOffsets(TEXT, [
      { line: 2, column: 8, endLine: 2, endColumn: 15 },
      { line: 2, column: 5, endLine: 2, endColumn: 10 },
    ]),
    [[15, 25]],
  );
});
