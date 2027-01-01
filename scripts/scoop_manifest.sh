#!/usr/bin/env bash
# Prints the Scoop manifest (bucket/jsonschemars.json) for a published release: scoop_manifest.sh v1.2.3.
# The hashes come from the release's `.sha256` files, so the release must already be published.
# publish-scoop.yml runs it after dist announces a release.
set -euo pipefail

tag="${1:?usage: scoop_manifest.sh <tag, e.g. v1.2.3>}"
version="${tag#v}"
base="https://github.com/goddtriffin/json-schema-rs/releases/download/${tag}"

sha256() {
  curl --proto '=https' --tlsv1.2 -fsSL "${base}/jsonschemars-$1.zip.sha256" | cut -d ' ' -f 1
}

x64="$(sha256 x86_64-pc-windows-msvc)"
arm64="$(sha256 aarch64-pc-windows-msvc)"

cat <<EOF
{
    "version": "${version}",
    "description": "JSON Schema CLI for every draft ever released, 100% spec compliant: draft 0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12. Validate JSON and YAML, generate Rust types or schemas, and bundle, dereference or canonicalize schemas.",
    "homepage": "https://www.jsonschemars.com",
    "license": "MIT",
    "architecture": {
        "64bit": {
            "url": "${base}/jsonschemars-x86_64-pc-windows-msvc.zip",
            "hash": "${x64}"
        },
        "arm64": {
            "url": "${base}/jsonschemars-aarch64-pc-windows-msvc.zip",
            "hash": "${arm64}"
        }
    },
    "bin": "jsonschemars.exe",
    "checkver": "github",
    "autoupdate": {
        "architecture": {
            "64bit": {
                "url": "https://github.com/goddtriffin/json-schema-rs/releases/download/v\$version/jsonschemars-x86_64-pc-windows-msvc.zip",
                "hash": { "url": "\$url.sha256" }
            },
            "arm64": {
                "url": "https://github.com/goddtriffin/json-schema-rs/releases/download/v\$version/jsonschemars-aarch64-pc-windows-msvc.zip",
                "hash": { "url": "\$url.sha256" }
            }
        }
    }
}
EOF
