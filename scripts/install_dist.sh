#!/usr/bin/env bash
#
# install_dist.sh [dir]: installs dist (https://github.com/axodotdev/cargo-dist) at the version dist-workspace.toml
# pins, from its GitHub Release archive for this host, after checking the archive's sha256 against the ones pinned
# below. Never runs a downloaded script. Installs into [dir], default $CARGO_HOME/bin (~/.cargo/bin, where the release
# workflow expects it).
#
# The release workflow runs this in place of dist's generated `curl ... | sh` (scripts/release_generate.sh patches it
# in). To move to another dist version: change `version` and every sha256 below (each archive's `.sha256` file on that
# release, checked against the archive itself), and cargo-dist-version in dist-workspace.toml.

set -euo pipefail

version="0.33.1"
dir="${1:-${CARGO_HOME:-${HOME}/.cargo}/bin}"
# Git Bash on Windows: CARGO_HOME is a Windows path (C:\Users\...).
if command -v cygpath >/dev/null 2>&1; then
  dir="$(cygpath --unix "${dir}")"
fi

case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) triple="x86_64-unknown-linux-gnu" sha256="da68e159d5fed1ee61b00284da444e719927dbd0b7d0e2c34e57a04414453cf9" ;;
  Linux/aarch64 | Linux/arm64) triple="aarch64-unknown-linux-gnu" sha256="e883f4c6c17f2458d6ced950d978c04b45423ed3a5fdbebcb8f8de568389e1c1" ;;
  Darwin/arm64) triple="aarch64-apple-darwin" sha256="b8bf041a38e9e54ecf41eee2574ca6644043796620bb0ee8340e9c0acbaaae8f" ;;
  Darwin/x86_64) triple="x86_64-apple-darwin" sha256="e9dc303035fbb2f44295948e0a076f1d1d218a0328e9b84e16955863bba92bf4" ;;
  MINGW*/x86_64 | MSYS*/x86_64 | CYGWIN*/x86_64) triple="x86_64-pc-windows-msvc" sha256="79dfcce84e6a8e69210f11fc23d445c3aac7af6a29e0e981867f053c0a869316" ;;
  *)
    echo "error: no pinned dist ${version} archive for $(uname -s)/$(uname -m)" >&2
    exit 1
    ;;
esac

case "${triple}" in
  *windows*) archive="cargo-dist-${triple}.zip" ;;
  *) archive="cargo-dist-${triple}.tar.xz" ;;
esac

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location --retry 3 \
  --output "${work}/${archive}" "https://github.com/axodotdev/cargo-dist/releases/download/v${version}/${archive}"

if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "${work}/${archive}" | cut -d ' ' -f 1)"
else
  actual="$(shasum -a 256 "${work}/${archive}" | cut -d ' ' -f 1)"
fi
if [[ "${actual}" != "${sha256}" ]]; then
  echo "error: ${archive} has sha256 ${actual}, expected ${sha256}" >&2
  exit 1
fi

mkdir -p "${dir}"
case "${archive}" in
  *.zip)
    if command -v unzip >/dev/null 2>&1; then
      unzip -q -o "${work}/${archive}" dist.exe -d "${work}/out"
    else
      7z x -y -o"${work}/out" "${work}/${archive}" dist.exe >/dev/null
    fi
    cp "${work}/out/dist.exe" "${dir}/dist.exe"
    ;;
  *)
    tar -xJf "${work}/${archive}" -C "${work}"
    cp "${work}/cargo-dist-${triple}/dist" "${dir}/dist"
    chmod +x "${dir}/dist"
    ;;
esac

echo "installed dist ${version} (${triple}, sha256 ${sha256}) to ${dir}"
