# khive-mcp Design

Function-specific technical reference docs (coordinator dispatch contract)
live in [`docs/api/`](api/); save-sink rationale lives in
[`docs/save-sink.md`](save-sink.md). This document covers ADR-driven design
decisions and rationale.

## ADR Compliance

### Request DSL — Single `request` Tool (ADR-016)

- The MCP server exposes exactly one tool named `request`. All verbs are dispatched
  through it using the function-call DSL or JSON form.
- The DSL supports three execution modes: Single, Parallel (batch), and Chain
  (`|`-separated with `$prev` substitution).
- `run_parsed` in `server.rs` is intentionally kept as a single match expression
  over the three execution modes. Splitting the branches would scatter the
  contract invariants (summary shape, aborted semantics, `$prev` substitution
  ordering) across files, making them harder to review as a unit.
- Response envelope shape: `{"results": [...], "summary": {"total": N, "succeeded": K, "failed": M, "aborted": A}, "status": "success" | "partial"}`.
- `status` is `"partial"` when `summary.failed` or `summary.aborted` is non-zero;
  callers must not infer full success solely from the absence of an RPC-level error.
- Per-op failures do not abort siblings in Parallel mode; they do abort remaining
  ops in Chain mode (reported as `{"ok": false, "aborted": true, "domain_disposition": "not_committed"}`).
- Every failed per-op entry carries `domain_disposition` beside `ok: false`, with
  exactly `committed`, `not_committed`, or `unknown`. Non-aborted entries carry the
  same value at `error.domain_disposition`; both are emitted by `failure_entry`
  from the canonical dispatch/error provenance. Error strings or caller-supplied
  metadata cannot establish a committed outcome. Frame-budget omission preserves
  the disposition and counts the extra entry field in its serialized-byte budget.
  A committed domain mutation whose required audit append failed remains a failed
  op; callers must inspect its disposition before considering a retry (#2951).
- `comm.read` and `comm.mark_read` are state-mutating acknowledgements, not
  dependencies on sibling delivery operations. In Parallel mode they may commit
  even when a sibling `comm.send` or `comm.reply` fails. Callers that need the
  acknowledgement conditioned on delivery must use a Chain, or use `comm.reply`
  for the common deliver-first/read-mark-second flow.
- Every MCP attempt receives one request-group correlation id before dispatch.
  A caller-supplied `request_id` wins; otherwise the bridge mints an opaque
  nonzero value that the daemon echoes and every per-op audit row records.
- Once warm-daemon forwarding is admitted, cancellation cannot replace the
  daemon outcome with a bare RPC error. The socket exchange runs in a detached
  task, and a still-live handler waits for the real success/partial envelope.
  Dropping the handler does not drop the exchange; the correlated audit rows
  remain the observable terminal record. Cancellation before admission starts
  no daemon or local work.
- Invalid DSL (parse/lex failure) is preflighted before warm-daemon forwarding
  and returns an RPC-level `invalid_params` error; its error data carries
  `reason: "parse-error"` on both local and daemon-available paths. Per-verb
  failures retain the canonical `{ok: false, error: ...}` fields and may add a
  sibling stable `reason` classification. The closed vocabulary is documented
  once in `crates/kkernel/docs/usage.md`.

### Channel polling during shutdown

Email and Telegram poll loops select the in-flight transport read against the daemon's
shutdown token. Cancellation drops a pending poll immediately instead of waiting for the
network timeout. An abandoned email page cannot advance its durable checkpoint or bootstrap
floor; an abandoned Telegram request cannot acknowledge an offset. Polling after restart
retries from the last committed progress, with stable external IDs preserving deduplication.

This cancellation boundary surrounds polling only. A batch already being ingested retains
its existing durable-ingest and progress-commit sequence. Outbound sends retain their own
delivery and acknowledgement rules.

### Pack Standard — Vocabulary, Visibility, and Schema Plans (ADR-017)

- Subhandler verbs are operator-only and are blocked at the MCP wire boundary.
  Exception: `help=true` is short-circuited in `VerbRegistry::dispatch` before
  reaching the pack, so introspection passes through.
- Pack-auxiliary schema plans are applied at server startup (before any handler
  runs) so that pack tables are present. Single- and multi-backend constructors
  propagate a pack-named boot refusal if a required schema plan fails. Read-only
  backends validate declared column additions through a reader; missing or
  incompatible columns refuse boot without applying SQL or acquiring a writer.
- `register_embedders` is called on every pack after the registry is built so
  custom embedding providers are available before the first `remember`/`recall`.

### Attachment Cutover Boot Gate (ADR-121, ADR-160 D4)

- Phase-4b host boot assumes the mandatory deployment gate has already passed:
  the separately released Phase-4a GC epoch gate has converged everywhere that
  shares the database/blob root, and every pre-Phase-4a process has been drained
  and restart-fenced. Every Phase-4a application-serving/read-write process is
  also quiesced or unable to access the database during cutover. Phase 4a itself
  leaves V20 schema/data untouched; only its GC-only worker is narrowly
  compatible with exact completed V21.
- Single- and multi-backend constructors are async host choke points. They keep
  serving closed until the coordinated V21 attachment migration is complete.
- Multi-backend boot opens and deduplicates all databases, prepares and
  inventories secondaries first, and only then prepares main. Any legacy or
  current attachment row on a secondary is an actionable boot error.
- Main cutover resolves one shared `BlobHydrator`, acquires the same canonical
  database ownership used by transactional blob GC, stages legacy `content`
  roles, authenticates every moodboard bundle/event/FANN pair even when that
  pack is disabled, publishes `fann-network`, and finalizes V21.
- Pending/incomplete state is durable and resumable. No runtime, request, or GC
  surface is exposed until finalization drops `entities.content_ref` and installs
  attachment-only claim fences. The Phase-4b serving fleet starts only after
  exact-current topology validation.

### Dynamic Pack Loading (ADR-027)

- `builtin_pack_names()` is sourced from `PackRegistry::discovered_names()` so
  the list always reflects whichever pack crates are linked into the binary.
- Loaded-pack selection resolves once at startup with precedence `--pack` →
  `KHIVE_PACKS` → `[runtime].packs` → the built-in production set.
- The `initialize` instructions keep those two sets apart: `get_info` names the
  registry's own `pack_names()` as loaded, and names `builtin_pack_names()`
  minus those as linked-but-selectable. Merging them advertised packs whose
  verbs the same string's catalog did not contain and whose calls are refused.
  A configured mount is in `pack_names()` and never in the link-time inventory,
  so it reads as loaded, which is what it is.
- Pack registration fails fast on unknown names or unsatisfied dependencies —
  a misconfigured `KHIVE_PACKS` is a boot error, not a silent degradation.
- `pack.rs` force-references one public symbol per pack crate so the linker
  includes their `inventory::submit!` constructors in the final binary.

### Multi-Engine Retrieval — Edge Endpoint Rules and Embedder Registration (ADR-031)

- After the registry is built, `install_edge_rules` aggregates pack-declared
  edge endpoint rules into the runtime so `validate_edge_relation_endpoints`
  can consult the combined ruleset.
- `call_register_embedders` is invoked after registry construction, before any
  verb dispatch, to wire custom embedding providers from each pack.

### Authorization Gate and Audit Persistence (ADR-018)

- The authorization gate from `runtime.config().gate` is threaded into the
  registry. Gate decisions are hard-enforcing — a `Deny` result blocks pack
  dispatch and returns `PermissionDenied`.
- Production runtime audit persistence uses `builder.with_runtime_event_store(&runtime)`.
  The raw sink is bound at `build()` with the final default namespace, preserving
  each resolved request's actor and namespace. `builder.with_event_store` is reserved
  for explicitly trusted custom sinks that preserve supplied attribution. A
  token-scoped `runtime.events(&token)` sink would overwrite per-request attribution
  with the construction token; see
  [ADR-162](../../../docs/adr/ADR-162-unified-event-plane-ownership.md).
- An initialization failure for the configured runtime audit sink now refuses
  registry construction and daemon startup, replacing the former warning-only
  continuation without a sink. Correct the reported main/events storage
  initialization error, including path/access, schema, writer admission, locking or
  I/O failures, then restart. Sink initialization is not a remote endpoint readiness
  or future-write guarantee: Unix socket mode constructs its client without
  connecting. Explicit read-only mode retains its audit advisory; metadata-only
  construction does not open the sink. Dispatch-time append error handling is unchanged.

### Write-Key Conflict Detection (ADR-038)

- Before parallel/single dispatch, operations targeting the same write key in
  the same batch are detected and receive per-op error entries.
- Non-conflicting ops in the same batch execute normally.
- `results.length == summary.total` is preserved (the response envelope contract
  is never violated by conflict detection).

### Presentation Transforms (ADR-045)

- Presentation transforms are applied per-op AFTER dispatch, at the response
  envelope boundary. Chain `$prev` substitution uses canonical (verbose) handler
  output — the transform runs only on the final result, not on the intermediate
  value passed to the next op.
- `AlwaysVerbose` verbs (as declared by the verb registry policy) override the
  caller's requested presentation mode.
- Error envelopes are never transformed — only successful `result` fields.
- Known presentation mode strings: `"agent"` (default, token-efficient),
  `"verbose"` (full canonical shape), `"human"` (same as verbose at runtime).

### Daemon — Warm Pack Registry (ADR-049)

- The `daemon.rs` module provides the client side: `forward_or_spawn` connects
  to a warm daemon, auto-spawns it on first use, and maps responses to MCP
  error types. Ordinary fallback paths return `None` so the caller dispatches
  locally. Strict mode (#947; `KHIVE_DAEMON_STRICT=1`, or unset while a daemon
  socket or PID file is on disk, ADR-049 Amendment 14) turns a recordable
  fallback into a caller-visible per-op error instead of completing it locally;
  `KHIVE_NO_DAEMON` remains an intentional local path. A `save_to` request uses
  the same dispatch policy, and the bridge writes the response to the sink.
- The daemon is bound to `~/.khive/khived.sock`. Namespace mismatches trigger
  local-dispatch fallback.
- `warm_all` is called in a background task after the daemon socket is bound so
  ANN indexes and pack in-memory state are warmed before serving requests.
- `DaemonDispatch` is implemented on `KhiveMcpServer` so the runtime daemon
  server can call back into the MCP server's local dispatch path.

### Fail-Fast Pack Validation (ADR-014)

- Pack registration is fail-fast: unknown names or unsatisfied dependencies
  abort construction and return the original runtime so callers can recover.
  The `PackRegError` type carries the runtime for this reason.

### Result depth guard — stack-overflow defense (`server.rs`)

Handler results (e.g. `traverse`/`context`) are not bounded by the DSL
parser's syntax-tree guard, so a pathologically deep result could overflow
the stack via recursive `Value::clone`, JSON serialization, or the agent-mode
presentation transform — all of which recurse natively over `Value`.
`result_within_depth_limit` MUST be called on the raw value coming straight
out of coordinator/registry dispatch, before any of those operations touch
it; it delegates to `khive_request::value_nesting_within_limit`, which walks
an explicit worklist instead of native recursion, so the check itself cannot
overflow the stack on the same input it is screening.

`chain_aggregation_depth_reject` is the second, defense-in-depth check
applied to a dispatched op's full result envelope in chain mode. By the time
it runs, `dispatch_op`'s own `chain_ok_envelope_or_depth_error` has already
screened the same `result` field, so this should never trip in practice —
but if a future refactor bypasses that earlier guard, the rejected envelope
must still be discarded iteratively rather than dropped natively, or the
recursive `Drop` this branch exists to prevent happens anyway on the way out
of scope.

### Bench embedder — feature hashing (`bench_embedder.rs`)

`FeatureHashProvider` is a bench-only deterministic embedder, never compiled
into release/publish builds, registered under the `all-minilm-l6-v2` name so
it overrides the real lattice provider for that slot without changing
`compute_config_id`. `hash_embed` tokenises → maps each token to a (dimension,
sign) pair via FNV-1a → accumulates → L2-normalises. Lexically similar texts
share tokens and therefore accumulate signal in the same dimensions with the
same sign, producing correlated vectors — this lets a benchmark exercise the
vector/ANN/fusion legs rather than treating embeddings as pure noise (as the
previous whole-text FNV avalanche did).

## Consistency Notes

- The `schemars` description on `RequestParams.ops` references "ADR-016" inline;
  this is user-facing schema documentation and has been left as-is to avoid
  breaking schema consumers. The description text is surfaced in MCP client
  tool discovery.
- The `get_info` server instructions string and the `request` tool description
  both contain references visible to MCP clients. These are runtime-generated
  strings, not compile-time doc comments, and serve as discoverability hints
  for agent consumers of the MCP server.
- `adr-dsl-packs H3` referenced in `server.rs` is an internal tracking label
  for a specific UX improvement (field hints in `$prev` substitution errors);
  it maps to the DSL hardening work associated with the pack DSL design.
