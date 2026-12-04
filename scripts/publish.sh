#!/usr/bin/env bash
set -euo pipefail

# Publish khive crates to crates.io in dependency order.
# Each crate waits for the previous to propagate on the index.
#
# Usage:
#   ./publish.sh          # preflight (default) — see scope below
#   ./publish.sh --live   # actual publish
#   NO_VERIFY=1 ./publish.sh --live
#                         # actual publish with `cargo publish --no-verify` per
#                         # crate, for a machine that only packages and uploads
#                         # after `cargo publish --dry-run --locked --workspace`
#                         # verified every crate at the same commit elsewhere
#   KHIVE_PUBLISH_SEMVER_CHECKED_AT=<commit> ./publish.sh --live
#                         # skip the SemVer gate on this machine because it
#                         # already ran at exactly this commit elsewhere; the
#                         # value must be HEAD's full sha and the tree clean,
#                         # otherwise the gate runs as usual
#
# Preflight scope (default mode):
#   `cargo package --list --allow-dirty` is run per crate, then
#   `cargo check --workspace` once. This validates, for every crate
#   in the publish chain:
#     - Cargo.toml parses, package metadata is well-formed
#     - The `include` / `exclude` patterns resolve to a non-empty file set
#       (catches missing files, accidental excludes, license drift)
#     - The whole workspace compiles against current path deps
#
#   It does NOT run `cargo publish --dry-run`. Run one crate at a time,
#   that command resolves each crate's khive dependencies against the live
#   crates.io index, so after a workspace bump (e.g. 0.1.2 → 0.1.3) the
#   second crate fails: `khive-score 0.1.3` is not in the index until it
#   has been published. The workspace form,
#   `cargo publish --dry-run --locked --workspace`, packages every crate
#   and verifies each against the others' packaged sources, so it passes on
#   a bumped tree. It needs network access to the index and fails offline.
#   That run, at the commit being published, is what NO_VERIFY=1 above
#   relies on; `--live` then publishes one crate at a time with the 30s
#   index wait between each.
#
# Prerequisites:
#   cargo login                                 (one-time crates.io token setup)
#   cargo install cargo-semver-checks --locked  (SemVer release gate — see below)

LIVE_MODE=false
if [[ "${1:-}" == "--live" ]]; then
    LIVE_MODE=true
    echo "=== LIVE PUBLISH ==="
else
    echo "=== PREFLIGHT (metadata + tarball file list + workspace check; pass --live to publish for real) ==="
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/publish_guard.sh
source "$SCRIPT_DIR/lib/publish_guard.sh"
VERIFY_MODE=$(publish_verify_mode "${NO_VERIFY-}")
if $LIVE_MODE && [[ "$VERIFY_MODE" == no-verify ]]; then
    echo "    NO_VERIFY=1: each crate is published with --no-verify (no verification build on this machine)"
fi

cd "$SCRIPT_DIR/../crates"

# Dependency order: each crate only depends on crates above it.
CRATES=(
    khive-lion-core      # copied kernel; no khive-* dependencies
    khive-types
    khive-score
    khive-quant
    khive-fs             # no khive-* dependencies; dep of khive-vamana and khive-db, publish first
    khive-vamana
    khive-fold
    khive-wire-protocol # no khive-* dependencies; shared native frame contract
    khive-storage
    khive-text          # khive-bm25 depends on it (normal dep); the old dev-dep cycle is gone
    khive-bm25
    khive-fusion
    khive-db
    khive-capability     # needs khive-db and khive-storage (above); no workspace crate depends on it
    khive-hnsw
    khive-query
    khive-gate
    khive-gate-rego
    khive-channel          # no khive-* deps; transport abstraction; dep of khive-runtime
    khive-request        # needs khive-types only; versioned dev-dep of khive-runtime, so publish first
    khive-retrieval      # needs khive-fusion/score/types (all above); dep of khive-runtime, so publish first
    khive-changeset      # needs khive-types (above); dep of khive-runtime, so publish first
    khive-runtime
    khive-vcs-adapters
    khive-rule-evaluator # pure rules; needs khive-types and khive-changeset (above), used by kkernel
    khive-graph-diff     # needs khive-types (above); pure graph-state diff
    # khive-merge — excluded from workspace (ADR-043 forward-deployed, ahead of khive-vcs)
    khive-pack-formal    # needs khive-runtime + khive-types (both above); dev-dep of khive-pack-kg, so publish first
    khive-pack-kg
    khive-subject        # runtime, KG and Formal are development dependencies
    khive-vcs            # needs khive-pack-kg (normal dep) + khive-runtime/storage/types (all above)
    khive-pack-agent     # needs khive-runtime/storage/types + dev-dep khive-pack-kg (all above)
    khive-pack-blob      # needs khive-runtime/storage/types (all above); dep of khive-mcp, dev-dep of khive-pack-git/exec
    khive-pack-tool      # needs khive-runtime/storage/types (all above); dep of khive-pack-exec/git
    khive-pack-exec      # needs khive-pack-tool + dev-deps khive-pack-blob/kg (all above)
    khive-pack-git       # needs khive-pack-exec/tool + khive-runtime/storage + dev-deps khive-pack-kg/blob (all above)
    khive-pack-code      # needs khive-runtime/storage + khive-pack-kg (all above)
    khive-pack-gtd
    khive-brain-core
    khive-pack-brain
    khive-pack-telemetry
    khive-pack-memory
    khive-pack-comm
    khive-pack-schedule
    khive-pack-knowledge
    khive-pack-session   # needs khive-pack-kg + khive-runtime/storage/types (all above)
    khive-pack-workspace # needs khive-pack-kg/gtd/git/session (all above)
    khive-pack-charter   # needs khive-runtime/storage/types (all above); dep of khive-mcp/kkernel
    khive-pack-forms     # needs khive-changeset/runtime/storage/types (all above); dep of khive-mcp/kkernel
    khive-pack-operation # needs khive-runtime/storage/types (all above); dep of khive-mcp/kkernel
    khive-pack-projects  # needs khive-pack-kg + khive-runtime/storage/types (all above); dep of khive-mcp/kkernel
    khive-pack-template
    khive-pack-moodboard   # needs khive-runtime/storage/types (all above); dep of khive-mcp/kkernel
    khive-channel-email    # needs khive-channel (above); optional dep of khive-mcp
    khive-channel-telegram # needs khive-channel (above); optional dep of khive-mcp
    khive-mounts         # needs khive-runtime/storage/types (all above); dep of khive-mcp/kkernel
    khive-pack-web       # needs khive-db/runtime/storage/types (all above); dep of khive-mcp/kkernel
    khive-mcp
    khive-repo-showcase    # needs khive-types (above); normal dep of kkernel, so publish first
    kkernel
)

DELAY=10  # seconds to wait for crates.io index between publishes

# Preflight guard (#1069): fail loud if any publishable workspace member is
# missing from CRATES. Closes the gap #1068 hit — khive-channel-telegram was
# added to the workspace but never wired into the publish ladder, invisible
# until `make publish-dry` failed at the SemVer gate. Runs in preflight and
# live alike, before any real publish work.
echo ""
echo "--- Publish ladder guard (CRATES membership vs cargo metadata) ---"
METADATA_JSON=$(mktemp)
SEMVER_LOG=""
cleanup_publish_temp() {
    rm -f "$METADATA_JSON"
    if [[ -n "$SEMVER_LOG" ]]; then
        rm -f "$SEMVER_LOG"
    fi
}
trap cleanup_publish_temp EXIT
cargo metadata --no-deps --format-version=1 >"$METADATA_JSON"
if ! check_crates_ladder "$METADATA_JSON" "${CRATES[@]}"; then
    exit 1
fi
echo "    CRATES ladder OK (${#CRATES[@]} publishable workspace members all present)"

# SemVer gate (ADR-066 §3 release-gate component, relocated from per-PR #216).
# cargo-semver-checks compares each publishable crate's public API against its
# crates.io baseline and fails if a breaking change ships under a non-breaking
# version bump. This runs at the publish boundary — where the version actually
# bumps — because mid-cycle on a fixed dev version the check is permanently red
# (which is why it is NOT a per-PR CI gate). Runs in preflight and live alike so
# `make publish-dry` validates SemVer before any real publish. The shared exclude
# list covers pre-1.0 surfaces still moving under active development, including
# some crates that already have a crates.io baseline. Its full policy lives in
# scripts/lib/semver_excludes.txt (#568).
echo ""
# The gate rebuilds every crate's rustdoc against its crates.io baseline. When it
# already ran at this exact commit on another machine (the release dry run), the
# publishing machine may skip it by naming that commit; see semver_gate_mode.
PUBLISH_HEAD=$(git rev-parse --verify -q HEAD || true)
PUBLISH_TREE=dirty
if [[ -n "$PUBLISH_HEAD" ]] && PUBLISH_STATUS=$(git status --porcelain) && [[ -z "$PUBLISH_STATUS" ]]; then
    PUBLISH_TREE=clean
fi
SEMVER_GATE_MODE=$(semver_gate_mode "${KHIVE_PUBLISH_SEMVER_CHECKED_AT-}" "$PUBLISH_HEAD" "$PUBLISH_TREE")
if [[ "$SEMVER_GATE_MODE" == skip ]]; then
    echo "--- SemVer gate skipped: it already ran at this commit ($PUBLISH_HEAD) on another machine (KHIVE_PUBLISH_SEMVER_CHECKED_AT) ---"
else
    if [[ -n "${KHIVE_PUBLISH_SEMVER_CHECKED_AT-}" ]]; then
        echo "    KHIVE_PUBLISH_SEMVER_CHECKED_AT does not name a clean checkout of HEAD (${PUBLISH_HEAD:-no git HEAD}, tree $PUBLISH_TREE); running the SemVer gate"
    fi
    echo "--- SemVer gate (cargo-semver-checks vs crates.io baseline) ---"
    if ! command -v cargo-semver-checks >/dev/null 2>&1; then
        echo "ERROR: cargo-semver-checks is required for the publish SemVer gate." >&2
        echo "       Install it:  cargo install cargo-semver-checks --locked" >&2
        exit 1
    fi
    SEMVER_CHECKER_VERSION=$(cargo-semver-checks --version 2>&1)
    RUSTC_VERSION=$(rustc --version)
    if ! python3 "$SCRIPT_DIR/lib/semver_gate.py" check-version "$SEMVER_CHECKER_VERSION"; then
        echo "       Upgrade with: cargo install cargo-semver-checks --locked --force" >&2
        exit 1
    fi
    echo "    Toolchain: $SEMVER_CHECKER_VERSION; $RUSTC_VERSION"
    SEMVER_EXCLUDE_ARGS=()
    while IFS= read -r crate; do
        [[ "$crate" =~ ^[[:space:]]*(#|$) ]] && continue
        SEMVER_EXCLUDE_ARGS+=(--exclude "$crate")
    done <"$SCRIPT_DIR/lib/semver_excludes.txt"
    SEMVER_LOG=$(mktemp)
    set +e
    set -o pipefail
    CARGO_TERM_COLOR=never cargo semver-checks check-release --workspace "${SEMVER_EXCLUDE_ARGS[@]}" 2>&1 | tee "$SEMVER_LOG"
    SEMVER_STATUS=${PIPESTATUS[0]}
    set +o pipefail
    set -e
    if ((SEMVER_STATUS != 0)); then
        case "$SEMVER_STATUS" in
            100)
                echo "ERROR: SemVer API violations reported (checker exit 100)." >&2
                ;;
            101)
                echo "ERROR: cargo-semver-checks could not complete (checker exit 101)." >&2
                echo "       This is a checker/toolchain/build/network failure, not a clean API result." >&2
                echo "       Toolchain: $SEMVER_CHECKER_VERSION; $RUSTC_VERSION" >&2
                ;;
            *)
                echo "ERROR: cargo-semver-checks failed with unexpected exit $SEMVER_STATUS." >&2
                ;;
        esac
        exit "$SEMVER_STATUS"
    fi
    python3 "$SCRIPT_DIR/lib/semver_gate.py" summarize "$SEMVER_LOG"
fi

for crate in "${CRATES[@]}"; do
    echo ""
    if $LIVE_MODE; then
        echo "--- Publishing $crate ---"
    else
        echo "--- Preflight $crate ---"
    fi

    # Check if this version is already on crates.io — skip if so.
    VERSION=$(cargo metadata --format-version=1 --no-deps 2>/dev/null \
        | python3 -c "import sys,json; pkgs=json.load(sys.stdin)['packages']; print(next(p['version'] for p in pkgs if p['name']=='$crate'))" 2>/dev/null || echo "0.1.0")
    if cargo search "$crate" 2>/dev/null | grep -q "^${crate} = \"${VERSION}\""; then
        echo "    $crate $VERSION already on crates.io — skipping"
        continue
    fi

    if $LIVE_MODE; then
        if [[ "$VERIFY_MODE" == no-verify ]]; then
            cargo publish -p "$crate" --no-verify
        else
            cargo publish -p "$crate"
        fi
        echo "    Waiting ${DELAY}s for crates.io index propagation..."
        sleep "$DELAY"
    else
        # Validate Cargo.toml + tarball file list without touching the
        # registry; see comment at top for why `cargo publish --dry-run`
        # is unusable for workspace bumps.
        cargo package -p "$crate" --list --allow-dirty >/dev/null
        echo "    $crate $VERSION packaging metadata + file list OK"
    fi
done

echo ""
if $LIVE_MODE; then
    echo "=== All ${#CRATES[@]} crates published ==="
else
    # Final workspace check covers what per-crate `cargo publish --dry-run`
    # would have covered (compile against current path deps).
    echo "--- Workspace compile check ---"
    cargo check --workspace --all-targets >/dev/null
    echo "    workspace check OK"
    echo ""
    echo "=== Preflight complete. Run './publish.sh --live' to publish for real ==="
fi
