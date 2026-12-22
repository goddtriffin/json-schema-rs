/**
 * Share links: the whole playground (documents, root and settings) as deflated JSON in the URL
 * fragment. Browsers never send the fragment to a server, so a shared document stays between
 * the people holding the link.
 * @module
 */

import { LINK_TOO_LARGE, type Notice } from "./problems.ts";

/** The fragment that starts a share link; its payload is base64url. */
export const SHARE_PREFIX: string = "#v1=";

/**
 * The longest fragment a share link holds: 64 KiB. Chrome takes URLs up to 2 MB, but chat apps,
 * mail clients and link shorteners cut links far shorter, and Firefox's address bar shows only
 * 64 KiB; a longer link is refused rather than handed out to break later.
 */
export const MAX_FRAGMENT: number = 64 * 1024;

/** The most JSON a share link may inflate to: 10 MB. A larger one is refused, not unpacked. */
export const MAX_DECODED: number = 10 * 1024 * 1024;

function toBase64Url(bytes: Uint8Array): string {
  let binary: string = "";
  const chunk: number = 0x8000;
  for (let at: number = 0; at < bytes.length; at += chunk) {
    binary += String.fromCharCode(...bytes.subarray(at, at + chunk));
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function fromBase64Url(text: string): Uint8Array<ArrayBuffer> {
  const binary: string = atob(text.replace(/-/g, "+").replace(/_/g, "/"));
  const bytes: Uint8Array<ArrayBuffer> = new Uint8Array(binary.length);
  for (let at: number = 0; at < binary.length; at++) bytes[at] = binary.charCodeAt(at);
  return bytes;
}

/** `bytes` through `stream`, or null once the output passes `limit` bytes (reading stops there). */
async function through(
  bytes: Uint8Array<ArrayBuffer>,
  stream: GenericTransformStream,
  limit: number = Infinity,
): Promise<Uint8Array | null> {
  const reader: ReadableStreamDefaultReader<Uint8Array> = new Blob([bytes]).stream().pipeThrough(
    stream as unknown as TransformStream<Uint8Array, Uint8Array>,
  ).getReader();
  const chunks: Uint8Array[] = [];
  let total: number = 0;
  for (;;) {
    const { done, value }: ReadableStreamReadResult<Uint8Array> = await reader.read();
    if (done) break;
    total += value.length;
    if (total > limit) {
      await reader.cancel();
      return null;
    }
    chunks.push(value);
  }
  const out: Uint8Array = new Uint8Array(total);
  let at: number = 0;
  for (const chunk of chunks) {
    out.set(chunk, at);
    at += chunk.length;
  }
  return out;
}

/** The fragment holding `state`, or null when it would be longer than {@link MAX_FRAGMENT}. */
export async function encodeFragment(state: unknown): Promise<string | null> {
  const json: Uint8Array<ArrayBuffer> = new TextEncoder().encode(JSON.stringify(state));
  const packed: Uint8Array = (await through(json, new CompressionStream("deflate-raw")))!;
  // Base64 makes 4 characters of every 3 bytes: check before building a string that long.
  if (SHARE_PREFIX.length + Math.ceil(packed.length / 3) * 4 > MAX_FRAGMENT) return null;
  return SHARE_PREFIX + toBase64Url(packed);
}

/** What a URL fragment holds. */
export type Decoded =
  /** No share link. */
  | { kind: "none" }
  | { kind: "state"; state: unknown }
  /** A share link that inflates past {@link MAX_DECODED}. */
  | { kind: "too-large" }
  /** A share link that is not deflated JSON. */
  | { kind: "damaged" };

/** The state in `hash`. */
export async function decodeFragment(hash: string): Promise<Decoded> {
  if (!hash.startsWith(SHARE_PREFIX)) return { kind: "none" };
  try {
    const packed: Uint8Array<ArrayBuffer> = fromBase64Url(hash.slice(SHARE_PREFIX.length));
    const json: Uint8Array | null = await through(packed, new DecompressionStream("deflate-raw"), MAX_DECODED);
    if (!json) return { kind: "too-large" };
    return { kind: "state", state: JSON.parse(new TextDecoder().decode(json)) };
  } catch {
    return { kind: "damaged" };
  }
}

/** Show `label` in `button` (or a button's label element) for two seconds, then its own label again. */
export function flash(button: HTMLElement, label: string): void {
  const own: string = button.dataset.label ??= button.textContent ?? "";
  button.textContent = label;
  setTimeout((): void => {
    button.textContent = own;
  }, 2000);
}

/**
 * Make `button` put a share link holding `state()` in the address bar and on the clipboard, or call `refuse` with
 * why it cannot.
 */
export function setUpShare(button: HTMLButtonElement, state: () => unknown, refuse: (why: Notice) => void): void {
  button.addEventListener("click", async (): Promise<void> => {
    const fragment: string | null = await encodeFragment(state());
    if (fragment === null) {
      refuse({
        problem: LINK_TOO_LARGE,
        detail: `This input is too large to share: its link would be over ${MAX_FRAGMENT / 1024} KiB.`,
      });
      return flash(button, "Too large to share");
    }
    history.replaceState(null, "", fragment);
    try {
      await navigator.clipboard.writeText(location.href);
      flash(button, "Link copied");
    } catch {
      flash(button, "Link in address bar");
    }
  });
}
