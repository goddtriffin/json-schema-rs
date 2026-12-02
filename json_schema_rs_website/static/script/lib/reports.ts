/**
 * Keeps share links out of error reports. A share link carries the documents in the URL
 * fragment, and the Sentry browser SDK sends the page's URL with every event (its request URL,
 * navigation breadcrumbs, span data), fragment included. {@link keepShareLinksOutOfReports}
 * cuts the share fragment out of every string an event holds before it is sent, so an error
 * report never carries what was typed into the playground.
 * @module
 */

import { SHARE_PREFIX } from "./share.ts";

/** How deep {@link scrubShareLinks} walks an event: far deeper than any Sentry event nests. */
const MAX_DEPTH: number = 32;

/** The Sentry browser bundle's global, when it loaded. */
interface SentryGlobal {
  addEventProcessor(processor: (event: unknown) => unknown): void;
}

/** `text` with every share fragment (`#v1=` and its base64url payload) cut out. */
export function withoutShareLinks(text: string): string {
  let out: string = text;
  for (let at: number = out.indexOf(SHARE_PREFIX); at !== -1; at = out.indexOf(SHARE_PREFIX, at)) {
    let end: number = at + SHARE_PREFIX.length;
    while (end < out.length && /[A-Za-z0-9_-]/.test(out[end])) end++;
    out = out.slice(0, at) + out.slice(end);
  }
  return out;
}

/**
 * `value` with {@link withoutShareLinks} applied to every string it holds, in place for arrays
 * and objects. Past {@link MAX_DEPTH} a nested value is dropped rather than sent unscrubbed.
 */
export function scrubShareLinks(value: unknown, depth: number = 0): unknown {
  if (typeof value === "string") return withoutShareLinks(value);
  if (value === null || typeof value !== "object") return value;
  if (depth >= MAX_DEPTH) return undefined;
  if (Array.isArray(value)) {
    for (let index: number = 0; index < value.length; index++) {
      value[index] = scrubShareLinks(value[index], depth + 1);
    }
    return value;
  }
  const record: Record<string, unknown> = value as Record<string, unknown>;
  for (const key of Object.keys(record)) record[key] = scrubShareLinks(record[key], depth + 1);
  return record;
}

/** The event fields that hold a page URL, blanked when a scrub throws. */
const URL_FIELDS: readonly string[] = ["request", "breadcrumbs", "spans", "transaction", "contexts", "extra", "tags"];

/**
 * `event` scrubbed, and never sent with a share fragment: when the scrub throws, the event comes back
 * with every field that can hold a URL removed, or `null` (the event is dropped) when even that fails.
 */
export function scrubEventSafely(event: unknown): unknown {
  try {
    return scrubShareLinks(event);
  } catch {
    try {
      const record: Record<string, unknown> = event as Record<string, unknown>;
      for (const field of URL_FIELDS) delete record[field];
      return JSON.stringify(record).includes(SHARE_PREFIX) ? null : record;
    } catch {
      return null;
    }
  }
}

/** Scrub share links from every event the page's Sentry sends; nothing when Sentry did not load. */
export function keepShareLinksOutOfReports(): void {
  const sentry: SentryGlobal | undefined = (globalThis as { Sentry?: SentryGlobal }).Sentry;
  sentry?.addEventProcessor(scrubEventSafely);
}
