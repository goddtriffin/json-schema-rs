import { afterPress } from "./press.ts";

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

Deno.test("without a press the callback runs at once", (): void => {
  const log: string[] = [];
  afterPress(new EventTarget())((): number => log.push("ran"));
  assertEquals(log, ["ran"]);
});

Deno.test("during a press the callback runs after the click", async (): Promise<void> => {
  const target = new EventTarget();
  const log: string[] = [];
  target.addEventListener("click", (): number => log.push("click"));
  const settle: (then: () => void) => void = afterPress(target);
  target.dispatchEvent(new Event("mousedown"));
  settle((): number => log.push("ran"));
  target.dispatchEvent(new Event("mouseup"));
  target.dispatchEvent(new Event("click"));
  await timers();
  assertEquals(log, ["click", "ran"]);
});

Deno.test("after a press the callback runs at once again", async (): Promise<void> => {
  const target = new EventTarget();
  const log: string[] = [];
  const settle: (then: () => void) => void = afterPress(target);
  target.dispatchEvent(new Event("mousedown"));
  target.dispatchEvent(new Event("mouseup"));
  await timers();
  settle((): number => log.push("ran"));
  assertEquals(log, ["ran"]);
});

for (const type of ["dragstart", "contextmenu"]) {
  Deno.test(`a ${type} ends the press, whose mouseup may never come`, async (): Promise<void> => {
    const target = new EventTarget();
    const log: string[] = [];
    const settle: (then: () => void) => void = afterPress(target);
    target.dispatchEvent(new Event("mousedown"));
    settle((): number => log.push("during"));
    target.dispatchEvent(new Event(type));
    await timers();
    settle((): number => log.push("after"));
    assertEquals(log, ["during", "after"]);
  });
}
