import { scrubShareLinks, withoutShareLinks } from "./reports.ts";

function assertEquals(actual: unknown, expected: unknown): void {
  const [a, e]: string[] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) throw new Error(`expected ${e}, got ${a}`);
}

Deno.test("a share fragment is cut out of a URL", (): void => {
  assertEquals(
    withoutShareLinks("https://jsonschemars.com/playground/validate#v1=eJyrVkrOz0nNSy2pVLJSSs7P"),
    "https://jsonschemars.com/playground/validate",
  );
});

Deno.test("text around share fragments stays, and other fragments stay", (): void => {
  assertEquals(
    withoutShareLinks("from /a#v1=AbC-_9 to /b#v1=xyz, see /c#results"),
    "from /a to /b, see /c#results",
  );
});

Deno.test("every string of an event is scrubbed, nested ones too", (): void => {
  const event: unknown = {
    request: { url: "https://x.test/p#v1=AAAA" },
    breadcrumbs: [{ category: "navigation", data: { from: "/p", to: "/p#v1=BBBB" } }],
    spans: [{ data: { "url.full": "https://x.test/p#v1=CCCC" } }],
    level: "error",
    count: 2,
  };
  assertEquals(scrubShareLinks(event), {
    request: { url: "https://x.test/p" },
    breadcrumbs: [{ category: "navigation", data: { from: "/p", to: "/p" } }],
    spans: [{ data: { "url.full": "https://x.test/p" } }],
    level: "error",
    count: 2,
  });
});

Deno.test("a value nested past the depth limit is dropped, not sent", (): void => {
  let deep: unknown = "#v1=AAAA";
  for (let level: number = 0; level < 40; level++) deep = [deep];
  assertEquals(JSON.stringify(scrubShareLinks(deep)).includes("v1="), false);
});
