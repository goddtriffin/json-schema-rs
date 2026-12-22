# jsonschemars.com

The website: a small landing page, the validator playground at `/playground/validate`, the codegen
playground at `/playground/codegen`, the reverse codegen playground at `/playground/reverse-codegen`, and the
privacy and terms pages. This crate is the server (built on webserver-base); `json_schema_rs_playground` is the
playground's core, run natively by the server for the first view and as wasm in the page's worker after
that (two wasm files: the reverse page's also holds the Rust reader). Why it is built this way: [DESIGN.md, *Website*](../DESIGN.md#website).

## Prerequisites

- Rust with the `wasm32-unknown-unknown` target: `rustup target add wasm32-unknown-unknown`
- `wasm-bindgen` at the version `json_schema_rs_playground` pins:
  `cargo install --locked wasm-bindgen-cli@0.2.130`
- `wasm-opt` from [binaryen](https://github.com/WebAssembly/binaryen)
- [Deno](https://deno.com) (bundles, formats, lints and type-checks the TypeScript)
- Node (runs Sass through `npx`)

## Run it

```sh
make website_dev                  # builds, then serves http://127.0.0.1:8080
make website_dev WEB_PORT=8081    # another port
```

The local environment sends nothing to Sentry or Plausible.

`make website` builds everything into `json_schema_rs_website/bin/` without serving it; `make test` runs
it first, then the site's tests (`tests/site.rs`) and the TypeScript checks. `make website_docker_build`
builds the production image.

## Layout

| Path | What |
|---|---|
| `src/` | The server: pages, their data (`home.rs` reads the charts and compliance from the committed harness results, `reverse.rs` the reverse codegen examples and the reverse page's first view), the Content-Security-Policy, the `/playground` redirect, and `diagnostics.rs` (the `/diagnostics` index and a page per diagnostic code, built from the library's registry, and the 301s to them) |
| `reverse/` | The reverse codegen examples: each Rust file and its schemas in every dialect (JSON), which `tests/reverse_examples.rs` checks against the derive and the page's reader; `make update_reverse_examples` rewrites the JSON |
| `html/` | Handlebars pages and partials |
| `static/script/` | TypeScript: `home.ts`, `playground.ts`, `codegen.ts` and `reverse.ts` (the pages), `lib/validator.ts` (their session with the core), `core-worker.ts` and `reverse-worker.ts` (the workers); `engine/` is vendored from the toddstack-frontend-engine crate |
| `static/scss/` | Styles |
| `tests/site.rs` | Routes, headers, the first view, the diagnostic pages, their redirects and the sitemap, and that every diagnostic code shown links to its page, through the router `main` serves |
| `tests/reverse_examples.rs` | The reverse codegen examples' schemas match what the derive generates, and what the page's reader generates |

## Configuration

The server reads webserver-base's `WSB_*` variables (environment, port, Sentry DSNs, analytics) and
`JSON_SCHEMA_RS_BASE_URL` (optional, default `https://jsonschemars.com`). Nothing secret is committed:
DSNs and analytics IDs come from the environment.
