import { type Decoded, decodeFragment, encodeFragment, MAX_DECODED, MAX_FRAGMENT } from "./share.ts";

function assertEquals(actual: unknown, expected: unknown): void {
  const [a, e]: string[] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) throw new Error(`expected ${e}, got ${a}`);
}

Deno.test("a fragment decodes to the state it encodes", async (): Promise<void> => {
  const state: unknown = { schemas: [{ name: "s.json", text: '{"type": "string"}' }], root: null };
  const fragment: string | null = await encodeFragment(state);
  assertEquals(await decodeFragment(fragment ?? ""), { kind: "state", state });
});

Deno.test("a hash without a share link holds none", async (): Promise<void> => {
  assertEquals([await decodeFragment(""), await decodeFragment("#results")], [{ kind: "none" }, { kind: "none" }]);
});

Deno.test("a damaged share link is damaged", async (): Promise<void> => {
  assertEquals([await decodeFragment("#v1=!!!"), await decodeFragment("#v1=AAAA")], [
    { kind: "damaged" },
    { kind: "damaged" },
  ]);
});

Deno.test("a share link that inflates past the cap is refused", async (): Promise<void> => {
  // Zeros deflate about a thousand to one: a short link that would unpack past MAX_DECODED.
  const bomb: string = "0".repeat(MAX_DECODED + 1);
  const fragment: string | null = await encodeFragment(bomb);
  const decoded: Decoded = await decodeFragment(fragment ?? "");
  assertEquals([fragment !== null, decoded], [true, { kind: "too-large" }]);
});

Deno.test("state just under the decode cap still decodes", async (): Promise<void> => {
  // JSON.stringify adds two quotes.
  const state: string = "0".repeat(MAX_DECODED - 2);
  const decoded: Decoded = await decodeFragment((await encodeFragment(state)) ?? "");
  assertEquals(decoded.kind === "state" && decoded.state === state, true);
});

Deno.test("state whose link would pass the fragment cap is not encoded", async (): Promise<void> => {
  // Random text barely compresses.
  const noise: string = Array.from({ length: MAX_FRAGMENT }, (): string => Math.random().toString(36).slice(2))
    .join("");
  const fragment: string | null = await encodeFragment(noise);
  assertEquals(fragment, null);
});

Deno.test("an encoded fragment stays within the cap", async (): Promise<void> => {
  const fragment: string | null = await encodeFragment("x".repeat(100_000));
  assertEquals(fragment !== null && fragment.length <= MAX_FRAGMENT, true);
});
