import { fetchCore, isNetworkFailure } from "./validator.ts";

function assertEquals(actual: unknown, expected: unknown): void {
  const [a, e]: string[] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) throw new Error(`expected ${e}, got ${a}`);
}

/** What `fetchCore` gave: the response's status, or whether its error is quiet and its message. */
async function outcome(fetcher: () => Promise<Response>): Promise<unknown> {
  try {
    const response: Response = await fetchCore("/core.wasm", fetcher);
    return { status: response.status };
  } catch (error) {
    return { quiet: isNetworkFailure(error), message: (error as Error).message };
  }
}

Deno.test("a fetch the network dropped is a quiet failure", async (): Promise<void> => {
  assertEquals(
    await outcome((): Promise<Response> => Promise.reject(new TypeError("Failed to fetch"))),
    { quiet: true, message: "TypeError: Failed to fetch" },
  );
});

Deno.test("a fetch aborted by leaving the page is a quiet failure", async (): Promise<void> => {
  assertEquals(
    await outcome((): Promise<Response> =>
      Promise.reject(new DOMException("The user aborted a request.", "AbortError"))
    ),
    { quiet: true, message: "AbortError: The user aborted a request." },
  );
});

Deno.test("a server error is reported", async (): Promise<void> => {
  assertEquals(
    await outcome((): Promise<Response> => Promise.resolve(new Response("down", { status: 503 }))),
    { quiet: false, message: "the core's wasm (/core.wasm) answered HTTP 503" },
  );
});

Deno.test("a missing core is reported", async (): Promise<void> => {
  assertEquals(
    await outcome((): Promise<Response> => Promise.resolve(new Response("", { status: 404 }))),
    { quiet: false, message: "the core's wasm (/core.wasm) answered HTTP 404" },
  );
});

Deno.test("a fetched core is returned", async (): Promise<void> => {
  assertEquals(
    await outcome((): Promise<Response> => Promise.resolve(new Response("", { status: 200 }))),
    { status: 200 },
  );
});

Deno.test("other errors are not quiet", (): void => {
  assertEquals(
    [
      isNetworkFailure(new TypeError("Failed to fetch")),
      isNetworkFailure(new Error("the core did not load")),
      isNetworkFailure(new WebAssembly.CompileError("bad magic")),
      isNetworkFailure(new DOMException("blocked", "SecurityError")),
      isNetworkFailure("Failed to fetch"),
      isNetworkFailure(new DOMException("aborted", "AbortError")),
    ],
    [false, false, false, false, false, true],
  );
});
