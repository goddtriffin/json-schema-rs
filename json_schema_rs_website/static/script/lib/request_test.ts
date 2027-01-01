import {
  type Choices,
  type CodegenRequest,
  type CodegenSettings,
  readCodegenRequest,
  readRequest,
  readReverseRequest,
  type Request,
  type ReverseRequest,
  type ReverseSettings,
} from "./request.ts";

const CHOICES: Choices = {
  dialects: [
    "auto",
    "2020-12",
    "2019-09",
    "draft-07",
    "draft-06",
    "draft-05",
    "draft-04",
    "draft-03",
    "draft-02",
    "draft-01",
    "draft-00",
  ],
  formats: ["draft", "assert", "annotate"],
};

function assertEquals(actual: unknown, expected: unknown): void {
  const [a, e]: string[] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) throw new Error(`expected ${e}, got ${a}`);
}

function withSettings(settings: unknown): unknown {
  return { schemas: [{ name: "s.json", text: "{}" }], instances: [], settings };
}

Deno.test("a request the page made is read unchanged", (): void => {
  const request: Request = {
    schemas: [{ name: "s.json", text: "{}" }],
    root: "s.json",
    instances: [{ name: "i.json", text: "1" }],
    settings: {
      dialect: "draft-07",
      force_dialect: true,
      formats: "assert",
      lenient_refs: true,
      lenient_booleans: true,
      lenient_draft3_keywords: true,
      reject_duplicate_keys: true,
    },
  };
  assertEquals(readRequest(request, CHOICES), request);
});

Deno.test("unknown dialect and formats become the defaults", (): void => {
  const read: Request | null = readRequest(
    withSettings({ dialect: "draft-99", force_dialect: true, formats: '"]x' }),
    CHOICES,
  );
  assertEquals(read?.settings, {
    dialect: "auto",
    force_dialect: false,
    formats: "draft",
    lenient_refs: false,
    lenient_booleans: false,
    lenient_draft3_keywords: false,
    reject_duplicate_keys: false,
  });
});

Deno.test("a link shared before a setting existed gets it off", (): void => {
  const read: Request | null = readRequest(
    withSettings({
      dialect: "draft-07",
      force_dialect: false,
      formats: "assert",
      lenient_refs: true,
      lenient_booleans: true,
      lenient_draft3_keywords: true,
    }),
    CHOICES,
  );
  assertEquals(read?.settings.reject_duplicate_keys, false);
});

Deno.test("settings of the wrong type become the defaults", (): void => {
  const expected: unknown = {
    dialect: "auto",
    force_dialect: false,
    formats: "draft",
    lenient_refs: false,
    lenient_booleans: false,
    lenient_draft3_keywords: false,
    reject_duplicate_keys: false,
  };
  assertEquals(
    [
      readRequest(
        withSettings({
          dialect: 7,
          force_dialect: "yes",
          formats: null,
          lenient_refs: "yes",
          lenient_booleans: 1,
          lenient_draft3_keywords: 1,
          reject_duplicate_keys: "true",
        }),
        CHOICES,
      )?.settings,
      readRequest(withSettings("draft-07"), CHOICES)?.settings,
      readRequest(withSettings(null), CHOICES)?.settings,
      readRequest(withSettings(undefined), CHOICES)?.settings,
    ],
    [expected, expected, expected, expected],
  );
});

Deno.test("forcing needs a dialect to force", (): void => {
  assertEquals(
    [
      readRequest(withSettings({ dialect: "auto", force_dialect: true }), CHOICES)?.settings.force_dialect,
      readRequest(withSettings({ dialect: "draft-04", force_dialect: true }), CHOICES)?.settings.force_dialect,
    ],
    [false, true],
  );
});

Deno.test("documents must be named texts", (): void => {
  assertEquals(
    [
      readRequest(null, CHOICES),
      readRequest("x", CHOICES),
      readRequest({ schemas: [{ name: "s.json" }], instances: [] }, CHOICES),
      readRequest({ schemas: [], instances: [{ name: 1, text: "1" }] }, CHOICES),
      readRequest({ schemas: [] }, CHOICES),
    ],
    [null, null, null, null, null],
  );
});

Deno.test("documents keep only their name and text, and a root that is not a name is dropped", (): void => {
  const read: Request | null = readRequest(
    { schemas: [{ name: "s.json", text: "{}", extra: 1 }], root: 3, instances: [] },
    CHOICES,
  );
  assertEquals([read?.schemas, read?.root], [[{ name: "s.json", text: "{}" }], null]);
});

Deno.test("a request shared from the home page's demo is not a demo in the full playground", (): void => {
  const read: Request | null = readRequest({ schemas: [], instances: [], demo: true }, CHOICES);
  assertEquals(read !== null && "demo" in read, false);
});

const DIALECTS: readonly string[] = CHOICES.dialects;

/** The page's rendered settings; unlike the library's defaults, so a test sees where a value came from. */
const RENDERED: CodegenSettings = {
  dialect: "2019-09",
  self_validating: false,
  constrained_newtypes: true,
  builders: true,
  schema_defaults: false,
  lenient_refs: false,
  lenient_booleans: true,
  lenient_draft3_keywords: true,
};

Deno.test("a codegen request the page made is read unchanged", (): void => {
  const request: CodegenRequest = {
    tool: "codegen",
    schemas: [{ name: "s.json", text: "{}" }],
    settings: {
      dialect: "draft-07",
      self_validating: false,
      constrained_newtypes: false,
      builders: true,
      schema_defaults: true,
      lenient_refs: true,
      lenient_booleans: false,
      lenient_draft3_keywords: false,
    },
  };
  assertEquals(readCodegenRequest(request, DIALECTS, RENDERED), request);
});

Deno.test("a codegen request's unreadable settings become the page's rendered settings", (): void => {
  const read: CodegenRequest | null = readCodegenRequest(
    { schemas: [{ name: "s.json", text: "{}" }], settings: { dialect: "draft-99", builders: "yes", lenient_refs: 1 } },
    DIALECTS,
    RENDERED,
  );
  assertEquals(read?.settings, RENDERED);
});

Deno.test("a codegen request without schemas is not read", (): void => {
  assertEquals(readCodegenRequest({ settings: {} }, DIALECTS, RENDERED), null);
});

Deno.test("a codegen request with an empty list of schemas is not read", (): void => {
  assertEquals(readCodegenRequest({ schemas: [], settings: {} }, DIALECTS, RENDERED), null);
});

Deno.test("a codegen request drops what the page never sends", (): void => {
  const read: CodegenRequest | null = readCodegenRequest(
    { tool: "validate", schemas: [{ name: "s.json", text: "{}", extra: 1 }], instances: [] },
    DIALECTS,
    RENDERED,
  );
  assertEquals(read, {
    tool: "codegen",
    schemas: [{ name: "s.json", text: "{}" }],
    settings: RENDERED,
  });
});

const REVERSE_DIALECTS: string[] = ["2020-12", "2019-09", "draft-07", "openapi-3.0"];
const REVERSE_RENDERED: ReverseSettings = { dialect: "2020-12", inline_subschemas: false };

Deno.test("a reverse request the page made is read unchanged", (): void => {
  const request: ReverseRequest = {
    tool: "reverse",
    source: "#[derive(ToJsonSchema)]\nstruct A { b: u8 }",
    root: "A",
    settings: { dialect: "openapi-3.0", inline_subschemas: true },
  };
  assertEquals(readReverseRequest(request, REVERSE_DIALECTS, REVERSE_RENDERED), request);
});

Deno.test("a reverse request's unreadable settings and root become the page's own", (): void => {
  const read: ReverseRequest | null = readReverseRequest(
    { source: "", root: 7, settings: { dialect: "draft-99", inline_subschemas: "yes" } },
    REVERSE_DIALECTS,
    REVERSE_RENDERED,
  );
  assertEquals(read, { tool: "reverse", source: "", root: null, settings: REVERSE_RENDERED });
});

Deno.test("a reverse request without Rust is not read", (): void => {
  assertEquals(readReverseRequest({ settings: {} }, REVERSE_DIALECTS, REVERSE_RENDERED), null);
  assertEquals(readReverseRequest("struct A;", REVERSE_DIALECTS, REVERSE_RENDERED), null);
});
