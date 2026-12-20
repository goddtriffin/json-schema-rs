# The `jsonschemars` CLI image: one static binary on an empty base. Build context: the repository root
# (`make docker_build`), cut down by Dockerfile.dockerignore.
#
# The binary is compiled on the build machine ($BUILDPLATFORM) for the image's platform ($TARGETPLATFORM), so a
# multi-platform build needs no emulation. The release build's dependencies are pure Rust (no C), so rustc links a
# static musl executable itself: rust-lld with the target's self-contained musl CRT.

# rust:1.100.0-alpine3.24, pinned to its multi-platform index digest.
FROM --platform=$BUILDPLATFORM rust:1.100.0-alpine3.24@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS builder

ARG TARGETARCH

RUN case "$TARGETARCH" in \
      amd64) echo x86_64-unknown-linux-musl ;; \
      arm64) echo aarch64-unknown-linux-musl ;; \
      *) echo "unsupported target arch: $TARGETARCH" >&2; exit 1 ;; \
    esac > /target \
 && rustup target add "$(cat /target)"

WORKDIR /json-schema-rs
COPY . .

# The release binaries' features (dist-workspace.toml's `features` for this package).
RUN target="$(cat /target)" \
 && export RUSTFLAGS="-C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes -C target-feature=+crt-static" \
 && cargo build --locked --profile dist --target "$target" --package jsonschemars \
      --features chrono,uuid,indexmap,linear-regex \
 && cp "target/$target/dist/jsonschemars" /jsonschemars

# Fail the build if the binary is not static: a dynamic one has an INTERP program header (a dynamic loader path).
RUN readelf -l /jsonschemars > /tmp/program-headers && \
    if grep -q INTERP /tmp/program-headers; then \
      echo "error: /jsonschemars is dynamically linked (has an INTERP header)" >&2; exit 1; \
    fi

FROM scratch

COPY --from=builder /jsonschemars /jsonschemars

# Not root: the numeric id of `nobody` (there is no /etc/passwd). Mount the files at /work; to read files only
# their owner can read, or to write output there, run as that owner (`--user "$(id -u):$(id -g)"`).
USER 65534:65534
WORKDIR /work
ENTRYPOINT ["/jsonschemars"]
