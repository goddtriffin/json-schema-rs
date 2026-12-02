/**
 * Share links: the whole playground (documents, root and settings) as deflated JSON in the URL
 * fragment. Browsers never send the fragment to a server, so a shared document stays between
 * the people holding the link.
 * @module
 */

const PREFIX: string = "#v1=";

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

async function through(bytes: Uint8Array<ArrayBuffer>, stream: GenericTransformStream): Promise<Uint8Array> {
  const piped: ReadableStream<Uint8Array> = new Blob([bytes]).stream().pipeThrough(
    stream as unknown as TransformStream<Uint8Array, Uint8Array>,
  );
  return new Uint8Array(await new Response(piped).arrayBuffer());
}

/** The fragment holding `state`. */
export async function encodeFragment(state: unknown): Promise<string> {
  const json: Uint8Array<ArrayBuffer> = new TextEncoder().encode(JSON.stringify(state));
  return PREFIX + toBase64Url(await through(json, new CompressionStream("deflate-raw")));
}

/** The state in `hash`, or null when it holds none (or is damaged). */
export async function decodeFragment(hash: string): Promise<unknown> {
  if (!hash.startsWith(PREFIX)) return null;
  try {
    const packed: Uint8Array<ArrayBuffer> = fromBase64Url(hash.slice(PREFIX.length));
    const json: Uint8Array = await through(packed, new DecompressionStream("deflate-raw"));
    return JSON.parse(new TextDecoder().decode(json));
  } catch {
    return null;
  }
}
