#!/usr/bin/env bash
#
# reverse_ab.sh [base ref] — the reverse codegen A/B (`make benchmark_reverse`): the
# `#[derive(ToJsonSchema)]` path on a base commit (default: HEAD, an A/A control with a clean
# tree) against the working tree, built side by side with the benchmark profile and measured in
# the same session, rounds alternating the sides (base, head, head, base, ...).
#
# What it measures:
#   - schema generation (the `reverse_derive` bench: the reverse codegen page's examples and the
#     stress models, each in three dialects), reported by `compare` with the quick benchmark's rule;
#   - the derive's expansion time (the macro's ignored `expansion_time` test: every derive in the
#     expansion golden's corpus, expanded per round), each run's fastest round per side, with the
#     same rule: a side is the median of its runs, and a change moved when it exceeds both 3% and
#     the two sides' spreads (sample standard deviations) together.
# Both need the base to have them (the commit that added this script or later).
#
# Layout (AB_DIR = target/reverse-ab):
#   base-src/      the base commit's tree (git archive), with the working tree's Cargo.lock
#   base-target/   its CARGO_TARGET_DIR (kept, so later builds are incremental)
#   run/{base,head}/  each side's executables, copied to paths of the same length
#   {base,head}/   criterion/<round>/ captures and expansion.txt (one line per round)
#   report.md      the comparison (also printed)
# The head side builds in the workspace's own target directory.
#
# Env knobs:
#   ROUNDS           rounds per side (default 5)
#   CRITERION_ARGS   criterion args per round (default: --warm-up-time 0.1 --measurement-time 0.3
#                    --sample-size 20 --noplot --nresamples 1)
#
# Heavy: run it through `make benchmark_reverse` (admit) or wrap it in admit yourself.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROFILE_CONFIG="${REPO_ROOT}/json_schema_rs_benchmark/profile.toml"
AB_DIR="${REPO_ROOT}/target/reverse-ab"
BASE_SRC="${AB_DIR}/base-src"
BASE_TARGET="${AB_DIR}/base-target"
RUN_DIR="${AB_DIR}/run"
ROUNDS="${ROUNDS:-5}"
CRITERION_ARGS="${CRITERION_ARGS:---warm-up-time 0.1 --measurement-time 0.3 --sample-size 20 --noplot --nresamples 1}"

BASE_REF="${1:-HEAD}"
BASE_SHA="$(git -C "${REPO_ROOT}" rev-parse --verify "${BASE_REF}^{commit}")"

# side_cargo <source root> <target dir> <subcommand> [cargo args...]: cargo on a side's workspace
# with the benchmark profile (the working tree's profile.toml for both sides).
side_cargo() {
    local root="$1" target="$2" subcommand="$3"
    shift 3
    CARGO_TARGET_DIR="${target}" cargo "${subcommand}" --manifest-path "${root}/Cargo.toml" \
        --config "${PROFILE_CONFIG}" --profile benchmark "$@"
}

# executable <name>: the path of the executable whose cargo JSON message (on stdin) names it.
executable() {
    grep -o '"executable":"[^"]*"' | grep "$1" | tail -n 1 | cut -d '"' -f 4
}

# extract_base: the base commit's tree in BASE_SRC, unless it is there already. tar stamps every
# file with the extraction time (-m), so cargo never mistakes another base's build for this one.
extract_base() {
    if [[ "$(cat "${BASE_SRC}/.ab-base-sha" 2>/dev/null || true)" != "${BASE_SHA}" ]]; then
        rm -rf "${BASE_SRC}"
        mkdir -p "${BASE_SRC}"
        git -C "${REPO_ROOT}" archive "${BASE_SHA}" | tar -x -m -C "${BASE_SRC}"
        printf '%s\n' "${BASE_SHA}" > "${BASE_SRC}/.ab-base-sha"
    fi
    if ! cmp -s "${REPO_ROOT}/Cargo.lock" "${BASE_SRC}/Cargo.lock"; then
        cp "${REPO_ROOT}/Cargo.lock" "${BASE_SRC}/Cargo.lock"
    fi
}

# build_side <side> <source root> <target dir>: build the side's bench and the macro's test
# binary and copy them to RUN_DIR/<side>/.
build_side() {
    local side="$1" root="$2" target="$3" bench expansion
    bench="$(side_cargo "${root}" "${target}" bench -p json-schema-rs-benchmark \
        --no-default-features --features reverse --bench reverse_derive --no-run \
        --message-format=json | executable reverse_derive)"
    expansion="$(side_cargo "${root}" "${target}" test -p json-schema-rs-macro --lib --no-run \
        --message-format=json | executable json_schema_rs_macro)"
    if [[ -z "${bench}" || -z "${expansion}" ]]; then
        echo "!! ${side}: the bench or the macro's test binary did not build" >&2
        exit 1
    fi
    mkdir -p "${RUN_DIR}/${side}"
    cp "${bench}" "${RUN_DIR}/${side}/reverse_derive"
    cp "${expansion}" "${RUN_DIR}/${side}/expansion"
}

# run_side <side> <round>: one round of the side's bench and expansion timing.
run_side() {
    local side="$1" round="$2"
    # shellcheck disable=SC2086 # CRITERION_ARGS is a list of words.
    CRITERION_HOME="${AB_DIR}/${side}/criterion/${round}" \
        "${RUN_DIR}/${side}/reverse_derive" --bench ${CRITERION_ARGS} >/dev/null
    "${RUN_DIR}/${side}/expansion" expansion_golden::expansion_time --ignored --exact \
        --nocapture --test-threads 1 | grep -o 'expansion_time_ns .*' >> "${AB_DIR}/${side}/expansion.txt"
}

echo "==> base ${BASE_SHA} (${BASE_REF}) vs the working tree"
extract_base
echo "==> building the base"
build_side base "${BASE_SRC}" "${BASE_TARGET}"
echo "==> building the head"
build_side head "${REPO_ROOT}" "${REPO_ROOT}/target"
echo "==> building compare"
COMPARE="$(cargo build --manifest-path "${REPO_ROOT}/Cargo.toml" -p json-schema-rs-benchmark \
    --no-default-features --bin compare --release --message-format=json | executable compare)"

# A proc-macro crate's test binary links the toolchain's libstd dynamically.
SYSROOT_LIB="$(rustc --print target-libdir)"
export LD_LIBRARY_PATH="${SYSROOT_LIB}${LD_LIBRARY_PATH:+:${LD_LIBRARY_PATH}}"
export DYLD_LIBRARY_PATH="${SYSROOT_LIB}${DYLD_LIBRARY_PATH:+:${DYLD_LIBRARY_PATH}}"

rm -rf "${AB_DIR}/base/criterion" "${AB_DIR}/head/criterion"
mkdir -p "${AB_DIR}/base" "${AB_DIR}/head"
: > "${AB_DIR}/base/expansion.txt"
: > "${AB_DIR}/head/expansion.txt"
for round in $(seq 1 "${ROUNDS}"); do
    echo "==> round ${round}/${ROUNDS}"
    if (( round % 2 == 1 )); then
        run_side base "${round}"
        run_side head "${round}"
    else
        run_side head "${round}"
        run_side base "${round}"
    fi
done

REPORT="${AB_DIR}/report.md"
"${COMPARE}" --base "${AB_DIR}/base" --head "${AB_DIR}/head" --tool jsonschemars \
    --base-label "${BASE_SHA:0:7}" --output "${REPORT}"

# Each line: expansion_time_ns <items> items <round ns>...; a run counts its fastest round.
awk -v threshold=0.03 '
    function fastest(    i, m) { m = $4; for (i = 5; i <= NF; i++) if ($i < m) m = $i; return m }
    function median(a, n,    i, j, t) {
        for (i = 1; i <= n; i++) for (j = i + 1; j <= n; j++) if (a[j] < a[i]) { t = a[i]; a[i] = a[j]; a[j] = t }
        return (n % 2) ? a[(n + 1) / 2] : (a[n / 2] + a[n / 2 + 1]) / 2
    }
    function spread(a, n,    i, mean, s) {
        if (n < 2) return 0
        for (i = 1; i <= n; i++) mean += a[i]; mean /= n
        for (i = 1; i <= n; i++) s += (a[i] - mean) ^ 2
        return sqrt(s / (n - 1))
    }
    FNR == 1 { file++ }
    file == 1 { b[++nb] = fastest(); bi = $2 }
    file == 2 { h[++nh] = fastest(); hi = $2 }
    END {
        if (nb == 0 || nh == 0) { print "\n!! expansion_time: no runs captured"; exit 1 }
        sb = spread(b, nb); sh = spread(h, nh); mb = median(b, nb); mh = median(h, nh)
        limit = threshold * mb; if (sb + sh > limit) limit = sb + sh
        d = mh - mb
        verdict = (d > limit) ? "slower" : ((-d > limit) ? "faster" : "unchanged")
        printf "\n## Derive expansion time\n\n| items (base / head) | base ns | head ns | change | verdict |\n|---|---|---|---|---|\n"
        printf "| %s / %s | %.0f ± %.0f | %.0f ± %.0f | %+.2f%% | %s |\n", bi, hi, mb, sb, mh, sh, 100 * d / mb, verdict
    }
' "${AB_DIR}/base/expansion.txt" "${AB_DIR}/head/expansion.txt" | tee -a "${REPORT}"
