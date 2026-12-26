/**
 * What the core validates (the `json_schema_rs_playground::Request` JSON), and reading one from
 * an untrusted source (a shared link): anything the page could not have produced itself is
 * dropped or set to its default, so the core never gets a request it cannot read.
 * @module
 */

import type { Doc } from "./files.ts";

export interface Settings {
  dialect: string;
  force_dialect: boolean;
  formats: string;
  lenient_refs: boolean;
  lenient_booleans: boolean;
  lenient_draft3_keywords: boolean;
  reject_duplicate_keys: boolean;
}

export interface Request {
  schemas: Doc[];
  root: string | null;
  instances: Doc[];
  settings: Settings;
  /** Set by the home page's demo, which has no Settings panel: problems point to the full playground. */
  demo?: true;
}

/** The choices the page offers: its dialect selector's and format radios' values. */
export interface Choices {
  dialects: readonly string[];
  formats: readonly string[];
}

/** The settings a request without them (or with a value the page does not offer) gets. */
export const DEFAULT_DIALECT: string = "auto";
export const DEFAULT_FORMATS: string = "draft";

function isDocs(value: unknown): value is Doc[] {
  return Array.isArray(value) &&
    value.every((doc: unknown): boolean =>
      typeof doc === "object" && doc !== null &&
      typeof (doc as Doc).name === "string" && typeof (doc as Doc).text === "string"
    );
}

function oneOf(value: unknown, allowed: readonly string[], fallback: string): string {
  return typeof value === "string" && allowed.includes(value) ? value : fallback;
}

/** `value` as a request, or null when it holds no documents. Unknown settings become defaults. */
export function readRequest(value: unknown, choices: Choices): Request | null {
  if (typeof value !== "object" || value === null) return null;
  const request: Partial<Request> = value as Partial<Request>;
  if (!isDocs(request.schemas) || !isDocs(request.instances)) return null;
  const settings: Partial<Settings> = typeof request.settings === "object" && request.settings !== null
    ? request.settings
    : {};
  const dialect: string = oneOf(settings.dialect, choices.dialects, DEFAULT_DIALECT);
  return {
    schemas: request.schemas.map(({ name, text }: Doc): Doc => ({ name, text })),
    root: typeof request.root === "string" ? request.root : null,
    instances: request.instances.map(({ name, text }: Doc): Doc => ({ name, text })),
    settings: {
      dialect,
      force_dialect: settings.force_dialect === true && dialect !== DEFAULT_DIALECT,
      formats: oneOf(settings.formats, choices.formats, DEFAULT_FORMATS),
      lenient_refs: settings.lenient_refs === true,
      lenient_booleans: settings.lenient_booleans === true,
      lenient_draft3_keywords: settings.lenient_draft3_keywords === true,
      reject_duplicate_keys: settings.reject_duplicate_keys === true,
    },
  };
}

/** The codegen playground's settings (the `json_schema_rs_playground::codegen::CodegenSettings` JSON). */
export interface CodegenSettings {
  dialect: string;
  self_validating: boolean;
  constrained_newtypes: boolean;
  builders: boolean;
  schema_defaults: boolean;
  lenient_refs: boolean;
  lenient_booleans: boolean;
  lenient_draft3_keywords: boolean;
}

/** What the codegen playground's core generates from; `tool` boots the core as codegen. */
export interface CodegenRequest {
  tool: "codegen";
  schemas: Doc[];
  settings: CodegenSettings;
}

function flag(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

/**
 * `value` as a codegen request, or null when it holds no schemas (none, or an empty list). A
 * dialect the page does not offer, or a setting that is not a boolean, becomes its entry in
 * `defaults`: the page's server-rendered settings, which are the library's defaults, so the
 * library stays their one source.
 */
export function readCodegenRequest(
  value: unknown,
  dialects: readonly string[],
  defaults: CodegenSettings,
): CodegenRequest | null {
  if (typeof value !== "object" || value === null) return null;
  const request: Partial<CodegenRequest> = value as Partial<CodegenRequest>;
  if (!isDocs(request.schemas) || request.schemas.length === 0) return null;
  const settings: Partial<CodegenSettings> = typeof request.settings === "object" && request.settings !== null
    ? request.settings
    : {};
  return {
    tool: "codegen",
    schemas: request.schemas.map(({ name, text }: Doc): Doc => ({ name, text })),
    settings: {
      dialect: oneOf(settings.dialect, dialects, defaults.dialect),
      self_validating: flag(settings.self_validating, defaults.self_validating),
      constrained_newtypes: flag(settings.constrained_newtypes, defaults.constrained_newtypes),
      builders: flag(settings.builders, defaults.builders),
      schema_defaults: flag(settings.schema_defaults, defaults.schema_defaults),
      lenient_refs: flag(settings.lenient_refs, defaults.lenient_refs),
      lenient_booleans: flag(settings.lenient_booleans, defaults.lenient_booleans),
      lenient_draft3_keywords: flag(settings.lenient_draft3_keywords, defaults.lenient_draft3_keywords),
    },
  };
}

/** The reverse codegen playground's settings (the `json_schema_rs_playground::reverse::ReverseSettings` JSON). */
export interface ReverseSettings {
  dialect: string;
  inline_subschemas: boolean;
}

/** What the reverse codegen playground's core generates from; `tool` boots the core as reverse codegen. */
export interface ReverseRequest {
  tool: "reverse";
  source: string;
  /** The root type the visitor chose; null takes the file's own. */
  root: string | null;
  settings: ReverseSettings;
}

/**
 * `value` as a reverse codegen request, or null when it holds no Rust source. A dialect the page
 * does not offer, or a setting that is not a boolean, becomes its entry in `defaults` (the page's
 * server-rendered settings); a root that is not a string is the file's own.
 */
export function readReverseRequest(
  value: unknown,
  dialects: readonly string[],
  defaults: ReverseSettings,
): ReverseRequest | null {
  if (typeof value !== "object" || value === null) return null;
  const request: Partial<ReverseRequest> = value as Partial<ReverseRequest>;
  if (typeof request.source !== "string") return null;
  const settings: Partial<ReverseSettings> = typeof request.settings === "object" && request.settings !== null
    ? request.settings
    : {};
  return {
    tool: "reverse",
    source: request.source,
    root: typeof request.root === "string" ? request.root : null,
    settings: {
      dialect: oneOf(settings.dialect, dialects, defaults.dialect),
      inline_subschemas: flag(settings.inline_subschemas, defaults.inline_subschemas),
    },
  };
}
