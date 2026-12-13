# khive-mcp

The khive MCP server library — a single `request` tool that parses the verb-dispatch
DSL and routes each operation through a `VerbRegistry`.

This crate ships no binary of its own; [`kkernel`](https://crates.io/crates/kkernel)'s
`mcp` subcommand is the frontend that builds a `KhiveMcpServer` from CLI args and serves
it. `khive-mcp` owns the server type, the transports it can be served over, the pack
force-linking, and the daemon protocol — `kkernel` owns argument parsing entry and process
lifetime.

## Features

- **One tool, `request`** — `RequestParams { ops, presentation, format, save_to, .. }` is
  the entire MCP-visible surface (ADR-016); its outer envelope is closed to undeclared
  fields, while verb-specific schemas live in packs
- **Pluggable transports** — `Transport` trait + `TransportRegistry`; ships `StdioTransport`,
  open for more (e.g. Streamable HTTP) via `TransportRegistry::register`
- **Daemon-aware dispatch** — `compute_config_id` fingerprints a resolved `RuntimeConfig`
  plus captured serving policy (packs, db target, embedders, fresh-tail policy,
  backend routing, outbound policy) so a thin client only forwards to a warm daemon
  (ADR-049) when the fingerprints match;
  otherwise it falls back to local dispatch when non-strict. In strict mode, a
  confirmed pack mismatch refuses Unix stdio startup before MCP initialization
  and tools discovery, with the daemon configuration remedy
- **Result sinking** — `RequestParams::save_to` writes results as JSONL and returns a
  manifest (`path`, `rows`, `per_column_null_counts`, `schema_fingerprint`, `checksum`,
  `summary`, optional `failures`, and `served_by`) instead of inlining a large result set.
  The bridge writes the file after daemon or local execution; `served_by` identifies
  the execution path. MCP destinations must be under `KHIVE_SAVE_TO_ROOT` (default
  `~/.khive/exports`). Strict daemon mode refuses an unavailable daemon. Daemon
  replies are limited to 8 MiB; an oversized reply fails after execution without
  publishing the file. Daemon protocol version 9 requires matching bridge and
  daemon versions.
- **Cross-backend coordinator seam** — `CoordinatorService` is a trait khive-mcp defines
  and `kkernel` implements, avoiding a dependency cycle for multi-backend link/traverse

## Project serving at boot

Configured serving builders prepare project stores once, after the existing main-store
boot work and admission checks. The runtime owns the prepared project serving; both
single- and multi-backend servers attach it automatically. A second preparation on that
runtime refuses before opening another project or writing another anchor.

Registry-only constructors remain available without opening project files. A server
constructed with project entries configured must complete project preparation before
starting a transport; otherwise boot refuses instead of silently serving every selector
as unknown. The same check guards direct MCP initialization and tool requests. Forwarding clients skip project preparation and this local-serving check.
A project root without entries needs no installs. Rejected entries remain logged and
omitted, and failed installs remain listed as unserved.

An explicitly supplied `with_projects` selector is preserved when `with_runtime` later
attaches a runtime. Ordinary serving builders use the runtime's prepared serving for both
the graph selector and the projects pack.

## Usage

```rust
use khive_mcp::server::KhiveMcpServer;
use khive_runtime::{KhiveConfig, RuntimeConfig};

let runtime = khive_mcp::serve::build_single_backend_runtime(
    RuntimeConfig::default(),
    &KhiveConfig::default(),
)
.await
.expect("schema, attachment cutover, and runtime boot");
let server = KhiveMcpServer::new(runtime).expect("known packs, deps satisfied");
```

`KhiveMcpServer::new` builds the server from `runtime.config().packs`; `with_packs` takes
an explicit pack list instead. Both fail fast with `PackRegError` (naming the unknown pack
or missing dependency) rather than silently dropping packs. Once built, `serve_stdio(self)`
consumes the server and serves over stdio — the path `StdioTransport::serve` and `kkernel
mcp` both call.

The stdio reader caps each raw JSON-RPC line at 8,454,144 bytes by default,
enough for a fully escaped 1 MiB `ops` string plus envelope overhead. Set
`KHIVE_MCP_STDIO_MAX_LINE_BYTES` to an integer from 1 through 67,108,864 to
override it. Invalid values fail startup. An overlong line gets a JSON-RPC
parse error as soon as it crosses the cap; the server discards through that
line's newline and continues with the next request. The cap includes the
newline byte when present.

Production callers must obtain that runtime from the async host builders. They inventory
secondaries, install the shared bounded hydrator, and finish the resumable V21 attachment/GC
cutover before exposing a server. Direct `KhiveRuntime::from_backend` plus
`KhiveMcpServer::new` is only for tests or a caller that has independently proved the backend is
exact-current; it does not run the application-assisted migration.

Those Phase-4b builders must not be deployed until the Phase-4a GC compatibility
release has converged across every process sharing the database/blob root and
all pre-Phase-4a processes are drained. Phase 4a makes no schema/data change; it
only refuses transactional GC unless it sees an exact completed V21 epoch.
Before cutover, every Phase-4a application-serving/read-write process must also
be quiesced or unable to access the database. A GC-only worker's completed-V21
compatibility is not general serving compatibility; start Phase-4b serving only
after exact-current topology validation.

The Phase-4b boot APIs are async source changes:
`build_server{,_with_explicit_namespace}`,
`build_registry_for_multi_backend{,_with_db_anchor}`, and
`build_server_multi_backend{,_with_db_anchor}` must now be awaited.

## Uncertain email delivery

When an SMTP body attempt has no established final outcome, the outbox records a
`delivery_unknown` hold on the original outbound message. It preserves the current
message and prior attempt history, removes its retry deadline and continues with
other eligible messages. Once that hold is stored, ordinary outbox passes skip it;
the hold does not claim delivery, rejection or a recipient receipt.

The sender can inspect the hold's reason and time on the message. Generic updates,
including JSON-null patches, cannot clear the transport-owned hold fields. This
does not add an operator release command or eliminate repeats when the process
stops before storing the hold, the write fails, or another worker is already sending.
See [ADR-122 Amendment 5](../../docs/adr/ADR-122-email-outbound-delivery.md#amendment-5-2026-11-15-hold-email-with-unknown-smtp-delivery).

## Where this sits

`khive-mcp` depends on `khive-db`, `khive-runtime`, `khive-storage`, `khive-request`, and
every first-party pack crate (`khive-pack-kg`, `-gtd`, `-memory`, `-brain`, `-comm`,
`-schedule`, `-knowledge`, `-session`) so their `inventory::submit!` verb registrations link
into any binary that depends on this crate. The agent, telemetry and web packs are optional
features (`pack-agent`, `pack-telemetry`, `pack-web`) that are off by default. `kkernel` is that
binary: its `mcp` subcommand
parses `khive_mcp::args::Args`, builds the runtime and pack registry, and calls into
`khive_mcp::serve::run`.

Governed by [ADR-016](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-016-request-dsl.md)
(the `request` tool contract) and [ADR-049](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-049-khived-daemon.md)
(the warm daemon protocol this crate's client/daemon config-fingerprint matching supports).

## License

Apache-2.0.

The selected configuration can disable built-in automatic embedding during MCP serving;
see [automatic embedding](docs/api/automatic-embedding.md) for serving and maintenance
resolver behavior.

## Project embeddings

[Project embedding configuration](docs/api/project-embeddings.md) explains model
sharing for `embed = true`, independent vector storage, and the memory cost of
older installations. Every project must state its embedding setting.
