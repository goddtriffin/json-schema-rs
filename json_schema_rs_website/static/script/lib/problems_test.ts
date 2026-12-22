import { linkNotice, problemUrl, TIMEOUT } from "./problems.ts";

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
