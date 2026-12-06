# Measure printed-form replay

Issue [#7313](https://github.com/ohdearquant/khive/issues/7313) asks for measurements before
changing replay validation. This harness changes no production behavior. It constructs a real
printed form with `forms.load`, exports it, then measures the existing validators and complete
`forms.replay` calls. It contains no timing threshold or stored benchmark result.

From the repository root, first run the small fixture and refusal control:

```sh
cargo test --manifest-path crates/Cargo.toml -p khive-pack-forms --release --lib handlers::write::replay_measurement_tests::measurement_fixture_roundtrips_and_exercises_each_replay_guard -- --exact --nocapture
```

This must select **one** test. It checks the exported version-2 shape and full fresh-store
roundtrip, then independently corrupts necessity, premise edges and printed origin and verifies
that each corresponding real validator refuses.

Run the ignored measurement test on an otherwise quiet machine, preserving the log. Compilation
is outside every reported interval:

```sh
cargo test --manifest-path crates/Cargo.toml -p khive-pack-forms --release --lib handlers::write::replay_measurement_tests::measure_printed_form_replay -- --ignored --exact --nocapture --test-threads=1 > forms-replay-baseline.log 2>&1
python3 crates/khive-pack-forms/scripts/summarize-replay-measurement.py forms-replay-baseline.log > forms-replay-baseline.json
```

The second command refuses incomplete output, a zero-test success, duplicate/missing samples or
an unexpected configuration. Retain the original log alongside its summary and record the exact
source commit, Rust toolchain, CPU/OS, power mode and concurrent workload. A successful compile
or a list of test names is not a measurement.

## Fixed workload and timing boundaries

The Cartesian product has **32, 128 and 512 printed items** and **8, 32 and 128 printed rules**:
nine shapes. Items span 32 lines per page. Two fields, two choice values and one declared subject
stay fixed. Every rule has a distinct printed text, one explicit grouped/scoped choice-value
premise and one item conclusion. Thus every rule exercises subject-node validation, the value's
containing-field edge check and agreement with its premise edges. These are valid printed rules,
not advisory learned rules or unresolved predicates that could skip work.

Each item and rule adds one node and two edges. The largest shape stays below the ordinary
2,000-operation canonical write limit. The harness asserts the actual exported node/edge count
against `ATOMIC_MAX_OPS_DEFAULT`; it never raises or bypasses the limit. It also asserts that the
decision log is empty. Actual node/edge counts and serialized JSON byte length are emitted from
the real export, not assumed or checked into the repository as generated fixtures.

For each shape:

- The three existing guards run twice to warm up. Five samples then each time ten calls of
  `replay_necessity::check`, `replay_premises::check` and `rule_origin::replay` separately, and ten
  calls of the whole three-guard sequence in production order. Inputs pass through `black_box`;
  every result must succeed. Reported raw times are per batch; the summary divides by ten.
- One complete public replay warms up the full path, followed by three timed replays. **Every
  replay uses a new empty in-memory store.** Runtime/schema construction and request cloning are
  outside the timer. Dispatch, authorization, namespace loading, all three guards, node/edge and
  content-key validation, staging, atomic publication and synchronous post-commit work are inside.
- Every replay must return the exact node/edge/log counts. After stopping its timer, the harness
  exports the fresh store and compares the **entire document** with the original. Missing rules,
  dropped edges or altered properties cannot appear as a faster successful result. Export and
  comparison time are not charged to replay.

Output has one configuration row, nine shape rows, 45 validation rows and 27 full-replay rows,
prefixed `forms_replay_measurement`. Setup/load/export time, store teardown and any asynchronous
work remaining after the reply are not measured. No external database or network service is used.

## Read the results before optimizing

Compare rule counts while holding item count fixed, then item counts while holding rule count
fixed. The actual `N`, `E` and leaf count are printed because adding rules also increases the
document. `premises_ns_per_leaf_node_edge` normalizes the measured premise time by
`leaves * (nodes + edges)`; it is a diagnostic comparison, not proof of an asymptotic bound.
The complete replay samples include work outside the three isolated validators. Their medians
must not be subtracted as though they were intervals from one execution.

For an optimization, rerun the unchanged fixture and commands on that exact revision under the
same environment, saving a separate final log and summary. Every full-state comparison must still
pass; compare the nine corresponding rows and retain the raw ranges. Do not declare a speedup
from formatting checks, a zero-test run or a different fixture. Test source alone does not
complete #7313: it requires real measurements and their interpretation.

## Premise-index comparison

The premise validator now builds one replay-local index for subject declarations, raw containing
field edges and grouped dependency targets. It initializes only after the first grouped rule's
format, groups and owner checks. Documents without grouped rules do not build it. Structurally
valid inputs use one node/edge indexing pass plus the rule/leaf walk, with O(N + E) auxiliary
storage. No index survives the call.

If an index input is malformed, validation falls back to the original ordered scans. This keeps
the prior first refusal, including conditional subject and dependency field checks, and does not
claim linear work for malformed inputs. Containment keeps its raw JSON string comparison;
dependency text keeps its existing trimming. Repeated grouped targets and pending summaries
retain their order and duplicate semantics.

Run the direct paired compatibility and lookup-work controls before comparing measurements:

```sh
cargo test --manifest-path crates/Cargo.toml -p khive-pack-forms --locked --lib handlers::replay_premises::tests:: -- --nocapture
```

This selector must run **two** tests. The paired oracle retains the pre-index validator and
compares complete refusal strings. The work control counts actual premise-lookup node/edge
visits for growing rule counts; the indexed path must visit each node and edge once, while the
old path supplies the repeated-scan positive control. These controls do not measure elapsed time
or replace the unchanged release-profile roundtrip and nine-shape measurement above.
