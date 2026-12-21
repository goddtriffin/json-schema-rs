# The jsonschemars.com image. Build context: the repository root (`make website_docker_build`), cut down by
# Dockerfile.dockerignore.
#
# The Rust stages run natively on the build machine ($BUILDPLATFORM: arm64 on a Mac, amd64 on a Linux box). The
# server is cross-compiled to a static-pie x86_64-unknown-linux-musl executable. zig is only the C compiler (for
# aws-lc-sys, ring, zstd-sys and psm); rustc links with rust-lld and its own self-contained musl CRT objects, which
# zig's linker can't do for static-pie (and zig's linker would also turn rustc's `--strip-debug` into a full strip,
# dropping the function names in panic and Sentry backtraces). cargo-chef caches the dependency build in its own
# layer.
#
# The playground's wasm, the CSS and the scripts are platform-independent output, so they build on $BUILDPLATFORM
# too. The static assets stage stays on the target platform (linux/amd64), because it runs the server binary itself
# (`gen-static-assets`, `gen-static-scripts`).

ARG TARGET=x86_64-unknown-linux-musl

#########
# Tools #
#########

FROM --platform=$BUILDPLATFORM rust:1.100.0-alpine3.24 AS tools

ARG TARGET
ARG BUILDARCH
ARG ZIG_VERSION=0.17.1
ARG ZIG_SHA256_ARM64=a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795
ARG ZIG_SHA256_AMD64=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a
ARG CARGO_CHEF_VERSION=0.1.78

RUN apk add --no-cache musl-dev xz make

# zig, from the official tarball, checked against its published sha256
RUN case "$BUILDARCH" in \
      arm64) arch=aarch64; sum="$ZIG_SHA256_ARM64" ;; \
      amd64) arch=x86_64; sum="$ZIG_SHA256_AMD64" ;; \
      *) echo "unsupported build arch: $BUILDARCH" >&2; exit 1 ;; \
    esac \
 && wget -q -O /tmp/zig.tar.xz "https://ziglang.org/download/${ZIG_VERSION}/zig-${arch}-linux-${ZIG_VERSION}.tar.xz" \
 && echo "$sum  /tmp/zig.tar.xz" | sha256sum -c - \
 && mkdir /opt/zig \
 && tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1 \
 && rm /tmp/zig.tar.xz
ENV PATH="/opt/zig:${PATH}"

RUN cargo install --locked cargo-chef@${CARGO_CHEF_VERSION} \
 && rm -rf "$CARGO_HOME/registry"
RUN rustup target add ${TARGET}

# zig as the C compiler and archiver for the target. cc-rs sees a clang and adds its own
# `--target=x86_64-unknown-linux-musl`, which zig doesn't know, so the wrapper drops it and passes zig's own target
# instead. zig cc also turns on UBSan for some objects and expects to link its own runtime for it; rustc links here,
# so sanitizers are off, as in a plain gcc build.
RUN printf '%s\n' '#!/bin/sh' \
      'for a in "$@"; do shift; case "$a" in --target=*) ;; *) set -- "$@" "$a" ;; esac; done' \
      'exec zig cc -target x86_64-linux-musl -fno-sanitize=all "$@"' > /usr/local/bin/x86_64-linux-musl-zigcc \
 && printf '%s\n' '#!/bin/sh' 'exec zig ar "$@"' > /usr/local/bin/x86_64-linux-musl-zigar \
 && chmod +x /usr/local/bin/x86_64-linux-musl-zigcc /usr/local/bin/x86_64-linux-musl-zigar
ENV CC_x86_64_unknown_linux_musl=/usr/local/bin/x86_64-linux-musl-zigcc \
    AR_x86_64_unknown_linux_musl=/usr/local/bin/x86_64-linux-musl-zigar

# rustc links: rust-lld with the self-contained musl CRT (rcrt1.o, libc.a, libunwind.a) shipped with the target,
# position independent and statically linked, so the binary is static-pie (ASLR). rust-lld honours `--strip-debug`
# (the release profile's default strip), so the symbol table stays. A GNU build ID (a hash of the output, so still
# reproducible) is added for matching debug files in Sentry.
#
# The builder image is Alpine, so on an amd64 machine the host triple IS the target triple, and cargo's target
# `linker` setting would also hit host build scripts and proc-macros (which must link with the system cc). Target
# RUSTFLAGS never reach host artifacts when `--target` is passed, so `-C linker=rust-lld` goes in the rustflags, and
# every cargo call below passes `--target`.
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=pie -C target-feature=+crt-static -C link-arg=--build-id=sha1"

WORKDIR /json-schema-rs

##########
# Recipe #
##########

FROM tools AS planner

COPY Cargo.toml Cargo.lock ./
COPY json_schema_rs json_schema_rs
COPY json_schema_rs_macro json_schema_rs_macro
COPY json_schema_rs_reverse_core json_schema_rs_reverse_core
COPY jsonschemars jsonschemars
COPY json_schema_rs_benchmark json_schema_rs_benchmark
COPY json_schema_rs_differential json_schema_rs_differential
COPY json_schema_rs_playground json_schema_rs_playground
COPY json_schema_rs_website json_schema_rs_website
RUN cargo chef prepare --recipe-path recipe.json

##########
# Binary #
##########

FROM tools AS binary_builder

ARG TARGET

# Dependencies only: this layer is reused until a manifest or Cargo.lock changes.
COPY --from=planner /json-schema-rs/recipe.json recipe.json
RUN cargo chef cook --release --target ${TARGET} --recipe-path recipe.json --package json-schema-rs-website \
      --bin json-schema-rs-website

COPY --from=planner /json-schema-rs/ ./
RUN rm recipe.json \
 && cargo build --release --target ${TARGET} --package json-schema-rs-website --bin json-schema-rs-website \
 && cp target/${TARGET}/release/json-schema-rs-website /server-bin

# Fail the build if the binary is not static: a dynamic one has an INTERP program header (a dynamic loader path).
RUN readelf -l /server-bin > /tmp/program-headers && \
    if grep -q INTERP /tmp/program-headers; then \
      echo "error: /server-bin is dynamically linked (has an INTERP header)" >&2; exit 1; \
    fi

########
# Wasm #
########

# The playground's core for the page's worker: wasm-bindgen's CLI must equal the crate's pinned wasm-bindgen. Its own
# stage rather than `tools`: the musl rustflags there would also reach the CLI's host build (host = target on amd64).
FROM --platform=$BUILDPLATFORM rust:1.100.0-alpine3.24 AS wasm_builder

ARG WASM_BINDGEN_VERSION=0.2.130

WORKDIR /json-schema-rs

RUN apk add --no-cache musl-dev make binaryen \
 && rustup target add wasm32-unknown-unknown \
 && cargo install --locked wasm-bindgen-cli@${WASM_BINDGEN_VERSION} \
 && rm -rf "$CARGO_HOME/registry"

COPY --from=planner /json-schema-rs/ ./
COPY Makefile .
RUN make website_wasm ADMIT=

#######
# CSS #
#######

FROM --platform=$BUILDPLATFORM node:26.7.0-alpine3.24 AS css_builder

RUN apk add --no-cache make \
 && npm install -g sass@1.103.1

WORKDIR /json-schema-rs
COPY Makefile .
COPY json_schema_rs_website/static/scss json_schema_rs_website/static/scss
RUN make website_css SASS=sass

#################
# Static assets #
#################

# The order is load-bearing: hashing reads the wasm, the bundler inlines the hash manifest, and the scripts are
# hashed once they exist.
FROM denoland/deno:alpine-2.9.5 AS static_builder

RUN apk add --no-cache make

WORKDIR /json-schema-rs
COPY Makefile .
COPY json_schema_rs_website/deno.jsonc json_schema_rs_website/deno.jsonc
COPY json_schema_rs_website/html json_schema_rs_website/html
COPY json_schema_rs_website/static json_schema_rs_website/static
COPY --from=wasm_builder /json-schema-rs/json_schema_rs_website/static/ json_schema_rs_website/static/
RUN make website_static
COPY --from=css_builder /json-schema-rs/json_schema_rs_website/bin/static/stylesheet/ \
     json_schema_rs_website/bin/static/stylesheet/
COPY --from=binary_builder /server-bin json_schema_rs_website/bin/json-schema-rs-website
RUN make website_assets website_js

##########
# Server #
##########

FROM alpine:3.24.1

WORKDIR /json-schema-rs-website

# Nothing is generated or renamed at startup, so this filesystem is never written to and the image can run
# read-only.
COPY --from=static_builder /json-schema-rs/json_schema_rs_website/bin/ ./

# Not root: the numeric id of `nobody`, so it works without an /etc/passwd entry check.
USER 65534:65534

# The site on 8080; Prometheus metrics on 9000 in production (webserver-base).
EXPOSE 8080

# Fleet rule: every server image declares its own health check (compose files add none). busybox wget is in the base.
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 CMD wget -q -O /dev/null "http://127.0.0.1:${WSB_PORT:-8080}/api/v1/health" || exit 1
ENTRYPOINT ["./json-schema-rs-website"]
