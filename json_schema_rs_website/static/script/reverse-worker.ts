/**
 * The reverse codegen playground's module worker: runs the same core as `core-worker.ts`, built
 * with the `reverse` feature (the Rust source reader) into its own wasm, so the validator and
 * codegen pages do not download the reader. The page compiles the wasm and posts it here.
 * @module
 */

import init, { bridge_protocol, Core } from "./generated/core-reverse/json_schema_rs_playground.js";
import { serveCore, type WasmModule, type WorkerScope } from "./engine/worker.ts";

// wasm-bindgen types the bytes `dispatch` returns as `Uint8Array<ArrayBufferLike>`; they are always
// a fresh copy on an ordinary `ArrayBuffer`, which is what the engine declares.
serveCore(self as unknown as WorkerScope, { init, Core: Core as unknown as WasmModule["Core"], bridge_protocol });
