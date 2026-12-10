# Hub read-scope benchmark (#7305)

`runtime_hub_scope` measures service calls over an anchor with 1,000 or 10,000
outgoing neighbors, on one or three distinct in-memory SQLite backends. It adds
no production behavior. All measurement cells are pending owner-run evidence.

## Timing boundary and controls

The fixture uses fixed UUIDs and timestamps, equal edge weights and no model,
network, disk persistence, JSON serialization, pack dispatch or audit sink. It
uses the production backend-inventory constructor with an empty pack selection.
The primary owns the root and every edge. With one backend it also owns all
neighbor entities; with three backends every neighbor entity lives on the third,
and the second is empty. Thus the latter exercises the unresolved-ID screen on
both other backends, rather than registering three names for the same store.
This is a deliberate fallback-heavy placement, not an average production mix.

`neighbors` times `VerbRegistry::neighbors_for_kg_read` with enrichment disabled,
including anchor lookup, graph lookup, local screen and other-backend screen.
It returns exactly the hub degree. `traverse` times `KhiveRuntime::traverse` and
the final Runtime calls made by the KG traversal handler to screen other
backends. The tiny benchmark adapter follows that handler's sequence; it is not
a new production API or a full public-dispatch measurement.

Traversal retains the existing depth-one and 1,000 non-root result cap. Both
1,000- and 10,000-degree traversal cells therefore return 1,001 nodes including
the root. The larger fixture changes adjacency size, not that policy bound. A
fresh traversal work/time budget is constructed inside every measured call.
No cap is raised to produce a prettier benchmark.

Fixture creation, schema initialization, seeding and controls are outside the
timed loop. Every scenario verifies exact nonempty cardinality and IDs before
and after timing. Separate two-neighbor controls test hidden local and remote
records: the screen revisions omit the hidden record, while the historical
pre-screen run must retain it. Expired read deadlines must return storage errors,
not a fast empty success; the screened three-backend control also checks an
independent remote-screen refusal. These controls run before measurement.

Each timed iteration includes the current-thread Tokio `block_on` call, normal
SQLite work, result materialization and disposal. Ten samples, a 100 ms warmup
and a two-second measurement target match the style of the existing runtime
benchmarks. Shared dev-dependency features (`fault-injection`, `test-internals`,
DB/storage test support, Tokio test-util) remain enabled; no dependency changes
are needed. Setup and compilation wall time are not latency estimates.

## Pinned comparison

The screen first appears in `21d0bd42292a1fdca2ce051e34932b8904033e82`.
Its exact parent is `5c3fac4332042f75f4d8bf63581f173e7b4c8ad6`.
Current source preparation is pinned to
`94a60e64ca3b8d9b0cfbd48344ab93b8bee45a9a`.

Use the same benchmark driver and fixture bytes on all three revisions. The
current `hub_scope/screen.rs` also fits the first-screen revision. On the exact
parent only, substitute the supplied historical benchmark adapter, which returns
the runtime's traversal directly because that revision has no final screen API.
It sets the hidden-record control's historical expectation accordingly. The
production source of every revision stays unchanged. Preserve hashes of the
common fixture and both adapters with the result ledger.

The immediate parent/first-screen pair isolates the screen change; their Cargo
manifests and lockfile are identical. The parent/current pair answers the issue's
current-cost comparison but includes intervening changes and dependency drift.
Do not attribute all of its ratio to the screen. An optional #7359 tip observation
can use the same current adapter and stable Vec-returning neighbors method.

## Owner-run commands

Use isolated pinned checkouts, the matching benchmark-only overlay from the
source packet, and a fresh result/target directory for each revision. From each
checkout's `crates/`, with `$hub_target` naming that revision's dedicated path:

```sh
CARGO_TARGET_DIR="$hub_target" cargo bench -p khive-runtime --bench runtime_hub_scope -- --list
CARGO_TARGET_DIR="$hub_target" cargo bench -p khive-runtime --bench runtime_hub_scope -- --noplot
```

Require all eight listed and executed cases and successful controls. Zero cases,
missing scenarios, failed controls, or `--quick` output cannot count as qualified
measurements. Keep stdout/stderr, Criterion's full `criterion/` directory and
exact commands. Do not reuse stale results after a failed run.

Record the full source commit, overlay and fixture hashes, Rust toolchain, Cargo
features, OS, CPU, memory, power mode, configuration and execution order. Run on
one qualified host without competing workloads; repeat in reversed revision
order to detect warm-cache or host-order bias.

After successful runs, compare each before/after pair with the source collector:

```sh
python3 benches/hub_scope/compare.py \
  --before "$before_target/criterion" --after "$after_target/criterion" \
  --before-revision "$before_revision" --after-revision "$after_revision" \
  --output "$comparison_json"
```

The collector requires eight distinct scenarios, ten positive finite samples per
cell, and positive median estimates. It reports Criterion's median in milliseconds
and retains median confidence intervals and sample/iteration counts in JSON.
Its ratio is descriptive, not a performance gate or proof of causation. Record
both successful runs and any failed controls; no current measurements are
claimed by this source-only package.
