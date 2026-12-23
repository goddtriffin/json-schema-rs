/**
 * Waiting for a press to end, so that nothing moves between its start and its click.
 * @module
 */

/**
 * Watch the presses on `target`, and return a function that runs a callback once the press in progress has had its
 * click, or at once when there is none. It watches the mouse events: a tap sends them too, after the finger lifts, and
 * the focus moves between its `mousedown` and its `mouseup`. Only the last callback given during a press runs.
 */
export function afterPress(target: EventTarget): (then: () => void) => void {
  let pressed: boolean = false;
  let waiting: (() => void) | null = null;
  target.addEventListener("mousedown", (): void => {
    pressed = true;
  }, { capture: true });
  // The browser sends `click` right after `mouseup`, before any timer.
  const end = (): void => {
    setTimeout((): void => {
      pressed = false;
      const then: (() => void) | null = waiting;
      waiting = null;
      then?.();
    });
  };
  // A press that becomes a drag, or opens a context menu, may get no `mouseup`, and has no click to wait for.
  for (const type of ["mouseup", "dragstart", "contextmenu"]) target.addEventListener(type, end, { capture: true });
  return (then: () => void): void => {
    if (pressed) waiting = then;
    else then();
  };
}
