# ADR-016: Request DSL

**Status**: accepted\
**Date**: 2026-05-23\
**Authors**: khive maintainers\
**Amended**: 2026-09-22, [operation attribution is the complete contract, with no argument
capture](#amendment-1-2026-09-22-operation-attribution-is-the-complete-contract-with-no-argument-capture)
(#2049).\
**Amended**: 2026-09-22, [parallel units of linear chains, `[chain, chain]`](#amendment-2-2026-09-22-parallel-units-of-linear-chains-chain-chain) (#890).

## Context

Agents call khive verbs. The wire format that carries those calls must satisfy
several constraints:

1. **Compact for LLM consumption.** Every token an agent burns on syntax is a
   token it can't spend on reasoning. The wire format must be as dense as JSON
   allows while staying parseable.
2. **Batch- and chain-capable.** Agents frequently want to "do these N things
   together" or "do X then use its result for Y." The wire format must express
   both without forcing N round trips.
3. **One MCP tool, not N.** Adding a tool per verb (or per verb-pack combination)
   creates a discovery burden. Agents shouldn't memorize 40 tools; they call one
   tool with a structured argument.
4. **Transport-agnostic.** The same wire format works over MCP stdio today,
   HTTP later, and FFI in between. The parser does not belong to any one
   transport.
5. **Pack-extensible vocabulary.** Loaded packs add verbs (e.g., GTD adds
   `assign`/`next`/`complete`/`tasks`/`transition`). The DSL accepts any
   registered verb without code changes to the parser.

## Decision

### One MCP tool: `request`

khive exposes exactly one MCP tool, named `request`. It accepts a string
argument that the parser turns into one or more verb invocations:

```text
mcp/tools/list  → returns one tool: request
mcp/tools/call  → request(ops="<dsl-string>")
```

There are no per-verb tools. There is no `create_entity` tool, no `link` tool,
no `merge` tool. Every verb the runtime knows about is reachable through
`request`. Verb selection happens inside the DSL string.

The tool's description lists the currently-registered verb catalog so MCP
clients can discover what's available without trial and error. The list is
generated from the `VerbRegistry` at server startup, reflecting the loaded
packs.

### Three syntactic forms

The DSL accepts three input shapes. All three produce the same parsed
intermediate representation:

**Single operation** (no batching, no chaining):

```text
verb(arg=value, arg=value)
```

**Parallel batch** (operations run independently, results in input order):

```text
[verb1(...), verb2(...), verb3(...)]
```

**Sequential chain** (operations run in order, with `$prev` substitution):

```text
verb1(...) | verb2(arg=$prev.id) | verb3(arg=$prev.field)
```

Mixing `,` and `|` in one request is rejected as a parse error. A parallel
batch cannot contain a chain; sub-chain bracketing is not part of this DSL.
For example, this combined shape is invalid:

```text
[create(kind="concept", name="Independent A"),
 create(kind="concept", name="Independent B"),
 create(kind="concept", name="Dependent") |
   link(source_id=$prev.id, target_id="<existing-uuid>", relation="extends")]
```

Split it into exactly two `request` calls: one parallel call for the
independent operations, and one sequential call for the dependency:

```text
request(ops='[create(kind="concept", name="Independent A"), create(kind="concept", name="Independent B")]')
request(ops='create(kind="concept", name="Dependent") | link(source_id=$prev.id, target_id="<existing-uuid>", relation="extends")')
```

The two calls above are independent and may be issued in either order. `$prev`
is scoped to the second call's chain; it never carries across request calls.

> **Amendment 2 supersession:** the paragraph and example above describe the pre-amendment
> grammar. [Amendment 2](#amendment-2-2026-09-22-parallel-units-of-linear-chains-chain-chain)
> adds one bracketed form, `[chain, chain]`, in which each comma-separated unit may itself
> contain `|`. The combined shape shown above as invalid is valid under that one bracketed form.
> Every other mix of `,` and `|` remains a parse error: an unbracketed comma list containing `|`, nested
> brackets, or a chain whose operand is itself a bracketed list.

**JSON form** is canonical for programmatic input that produces structured objects
more easily than string templating:

```json
[{"tool": "verb1", "args": {...}}, {"tool": "verb2", "args": {...}}]
```

**JSON form does not support `$prev` substitution.** JSON form always runs in
parallel (`ExecutionMode::Parallel`). Any argument value that is exactly
`"$prev"`, starts with `"$prev."`, or starts with `"$prev["` — including inside
nested arrays or objects — is rejected at parse time with
`DslError::PrevRefInJsonForm { arg_name }`. To use `$prev` substitution, use the
function-call DSL with the `|` chain operator.

Function-call form is canonical for LLM-generated input (denser tokens). Both
forms produce the same `ParsedRequest` AST for non-chain ops.

### Argument value grammar

Argument values use JSON literal syntax inside the function-call form:

| Type                   | Example                                       |
| ---------------------- | --------------------------------------------- |
| String                 | `"hello world"` (double-quoted)               |
| Number                 | `42`, `3.14`, `-1e6`                          |
| Boolean                | `true`, `false`                               |
| Null                   | `null`                                        |
| Array                  | `[1, 2, 3]`, `["a", "b"]`                     |
| Object                 | `{"key": "value", "nested": {...}}`           |
| Reference (chain only) | `$prev`, `$prev.field.path`, `$prev[N].field` |

String escapes follow JSON: `\\`, `\"`, `\n`, `\t`, `\r`. Other backslash
sequences are literal. Unlike strict JSON, a double-quoted value in the
function-call form may also contain a literal newline, carriage return, or
tab byte verbatim (not just the backslash-escaped form); the parser rewrites
those bytes to their JSON escape before decoding, so multi-paragraph content
round-trips without requiring callers to pre-escape line breaks. This
exception is limited to exactly those three bytes: every other raw
U+0000-U+001F control character inside a function-call quoted value remains
a parse error, same as strict JSON. The JSON form (`ops="[{\"tool\":...}]"`)
keeps strict JSON string rules: raw control characters there remain a parse
error, per the JSON spec.

#### `$prev` reference grammar

`$prev` references are valid only in chain (`|`) mode. In Single and Parallel
forms they are rejected at parse time with `DslError::PrevRefOutsideChain`.

Reference syntax:

- `$prev` — the whole prior result.
- `$prev.field` and `$prev.field.nested.path` — dot-separated field path.
- `$prev[N]` and `$prev[N].field` — zero-based array index, then optional path.
- Mixed: `$prev.items[0].id` — field, then index, then field.

Array indices must be non-negative integers. Negative indices, non-numeric
content, and unclosed brackets are parse errors for the unquoted form and are
treated as literal strings (not promoted) for the quoted form.

#### Quoted `$prev` strings (CC-3)

A string argument like `"$prev.id"` is treated identically to the unquoted
token `$prev.id` — both produce `ArgValue::PrevRef { path: "id" }`. This
applies to dotted paths and bracket-index paths.

To pass the **literal** string `$prev.id` as a value (not a reference), escape
the leading `$` in the DSL source:

```text
get(id="\\$prev.id")   # delivers the string "$prev.id" to the handler
```

The DSL source `"\\$prev.id"` deserializes to `\$prev.id` (one backslash). The
parser strips the backslash and stores `ArgValue::Value("$prev.id")`. The
handler receives the clean literal string.

Quoted bracket-index strings (`"$prev[N].field"`) are subject to the same
index-validity rules as unquoted refs: only non-negative integers. Malformed
bracket content (negative, non-numeric, missing `]`) is NOT promoted to
`PrevRef` — it is stored as a literal string value.

All arguments are named. Positional arguments are not supported — verbs evolve
over time, and positional binding fragilely couples to argument order.

#### UUID arguments — direct identity and short-prefix resolution

UUID parameters use two semantically different forms:

| Form          | Pattern                                       | Example                                |
| ------------- | --------------------------------------------- | -------------------------------------- |
| Complete UUID | A complete spelling accepted by the parameter | `a1b2c3d4-e5f6-7890-abcd-ef1234567890` |
| Short prefix  | 8+ undashed hex that is not a complete UUID   | `a1b2c3d4`                             |

A complete UUID directly names one globally unique record; its lookup is not a
namespace search. Which alternate complete spellings are accepted is
parameter/parser-specific; accepted forms normalize to the lowercase dashed
form in strict identifier responses. In particular, 32 undashed hexadecimal
characters are a complete compact UUID, not a short prefix. A short prefix is a resolution request, not a direct
identifier. The lookup scope belongs to the consuming parameter: operations
governed by ADR-007's by-ID contract resolve without a namespace filter (Rule
2), while other resolvers may search only in the caller's primary namespace.
In either scope:

- Exactly one match → resolves to the full UUID, op proceeds.
- Multiple matches → `RuntimeError::AmbiguousPrefix { prefix, matches: Vec<Uuid> }`,
  the op fails (the batch is not aborted in parallel mode; chain mode aborts).
- Zero matches → `RuntimeError::NotFound { kind, id }`, same fail-isolation rule.

For parameters that declare prefix support, the resolver scans the substrates
accepted by that parameter in deterministic order. Calls that need
disambiguation should pass the full UUID. Parameters whose semantics require an
explicit stable reference or exact correlation key declare full-UUID-only input
in `help=true` and reject prefixes with the consequence explained in the error.

Every `help=true` response carries one shared `identifier_resolution` object
describing these semantics. A full-UUID-only parameter declares that constraint
and explains why prefix resolution would be unsafe. ADR-045 specifies the output
counterpart: a response field consumed by a full-UUID-only parameter remains
canonical in Agent mode so it can be submitted again unchanged.

### Parallel semantics

Operations separated by `,` inside `[...]` dispatch concurrently. The runtime
issues all of them through the `VerbRegistry` simultaneously and collects
results. Results return in input order (not completion order).

Per-op success or failure is independent. The request envelope reports success
when the parse succeeded; individual ops may succeed or fail without aborting
their siblings:

```json
{
  "results": [
    { "ok": true,  "tool": "create", "result": { ... } },
    { "ok": false, "tool": "link",   "error": "endpoint validation failed: ..." },
    { "ok": true,  "tool": "update", "result": { ... } }
  ],
  "summary": { "total": 3, "succeeded": 2, "failed": 1 }
}
```

The caller inspects each op's `ok` discriminant. There is no all-or-nothing
mode in v1; transactional batches are deferred (see Open Questions).

### Chain semantics

Operations separated by `|` run **sequentially**. Each op waits for the prior
op to complete before dispatching. `$prev` substitution happens at dispatch
time, after the prior op's result is known.

```text
create(kind="entity", entity_kind="concept", name="FlashAttention")
  | link(source_id=$prev.id, target_id="abc-123", relation="extends")
  | update(kind="entity", id=$prev.target_id, description="...")
```

`$prev` resolves to the immediately preceding op's full result JSON.
`$prev.field` and `$prev.field.nested.path` perform dot-path extraction on the
prior result. If a referenced field doesn't exist, the chain aborts with a
typed substitution error whose message includes `"Available top-level fields: [...]"`
— listing the keys actually present in the prior result — to aid debugging.

Bare `$prev` (no path) resolving to a map or array is also an error: the
dispatcher detects the case and emits a substitution error with the available
field names before passing the value to the handler, preventing confusing
downstream type errors.

**Typed parser errors added in v0.2.2:**

| Error                                      | When emitted                                          |
| ------------------------------------------ | ----------------------------------------------------- |
| `DslError::PrevRefOutsideChain { pos }`    | `$prev` in Single or Parallel form                    |
| `DslError::PrevRefInJsonForm { arg_name }` | `$prev` string in JSON-form arg (top-level or nested) |
| `DslError::UnsupportedVerbNesting { pos }` | Verb name with more than one dot (e.g. `a.b.c`)       |

**Chain abort behavior**: If any op fails (or any `$prev` substitution fails),
remaining ops in the chain are NOT dispatched. They appear in the response with
`aborted: true`:

```json
{
  "results": [
    { "ok": true, "tool": "create", "result": { "id": "..." } },
    { "ok": false, "tool": "link", "error": "target not found: abc-123" },
    { "ok": false, "tool": "update", "aborted": true }
  ],
  "summary": { "total": 3, "succeeded": 1, "failed": 1, "aborted": 1 }
}
```

Committed ops are NOT rolled back when a later op aborts. Chains do not provide
implicit cross-op transactions. If atomicity matters, the verb itself must be
atomic (single-backend curation operations from ADR-014 are atomic within their
backend).

### Maximum operations per request

A single `request` carries at most **100 operations** (parallel batch or chain).
This bounds memory and prevents accidental million-op requests from blocking
the runtime.

100 is well past observed agent usage (typical: 5–20 ops). If real usage hits
the limit, raise it; if it never does, the bound is correct.

The parser rejects oversized requests with `DslError::TooManyOps { max: 100,
got: N }` before any verb dispatch happens.

### Parser crate: `khive-request`

The DSL parser lives in its own crate, `khive-request`. Every transport (MCP,
future HTTP gateway, FFI, CLI) parses the same shape. The parser must not
belong to any one transport — it's shared infrastructure.

```text
crates/khive-request/  parses verb-dispatch DSL
  src/lib.rs            ParsedRequest, ParsedOp, ExecutionMode, parse_request
                        DslError, MAX_OPS constant
```

`khive-request` has zero runtime dependencies — it produces a typed
`ParsedRequest` and returns. It does not validate verb names against any
registry, does not check argument types, does not resolve `$prev`. Those are
runtime concerns; the parser produces a pure-syntax representation.

```rust
pub struct ParsedRequest {
    pub ops: Vec<ParsedOp>,
    pub mode: ExecutionMode,
}

pub struct ParsedOp {
    pub tool: String,
    pub args: serde_json::Map<String, serde_json::Value>,
}

pub enum ExecutionMode {
    Single,    // one op, no batching
    Parallel,  // `,` batch
    Chain,     // `|` chain
}

pub fn parse_request(input: &str) -> Result<ParsedRequest, DslError>;
```

The parser is hand-written recursive descent for the function-call form; JSON
form parses via `serde_json` and converts. Parse errors carry input positions
and expected-token hints.

Parse failure remains outside the per-operation response envelope because no
`ParsedRequest` — and therefore no authoritative operation count or tool name
— exists. The MCP surface returns RPC-level `invalid_params` with
`data.reason = "parse-error"`; the MCP bridge performs this parse preflight
before warm-daemon forwarding because the daemon's historical error channel is
string-only. The operator-facing `kkernel exec` CLI mirrors that boundary on
its JSON stdout channel with a dedicated invocation error:

```json
{
  "error": {
    "code": "invalid_params",
    "message": "<parser error>",
    "reason": "parse-error"
  },
  "invocation": { "started": false }
}
```

That CLI object deliberately has no `results` or `summary`; a synthetic tool
name would violate the operation-count invariant below and make a malformed
multi-line input indistinguishable from a real one-op dispatch failure.
Parsing the selected inline/JSONL carrier also precedes `--expect-actor` and
strict attributed-actor checks, so those gates cannot mask a malformed
invocation with a different refusal token.

### Dispatch pipeline

After parsing, the dispatch pipeline runs:

```text
1. khive-request::parse_request(input) → ParsedRequest
2. For each op: VerbRegistry lookup (ADR-003)
3. For each op: NamespaceToken passed through to handler (ADR-007)
4. For each op: handler validates args, calls runtime/coordinator
5. Parallel mode: all ops dispatch concurrently
   Chain mode: ops dispatch sequentially, $prev substitution between ops
6. Results collected in input order
7. Response envelope: results + summary
```

Cross-backend dispatch (when a verb's effective backend isn't fixed by the
caller) is handled by the SubstrateCoordinator (ADR-003) after verb lookup.
The DSL doesn't carry backend selection — that's a runtime concern.

### Verb registration is pack-driven

Verbs are not hardcoded in the parser or the MCP server. Each pack registers
its verbs with the `VerbRegistry` at runtime startup (ADR-003, ADR-017). The
registry maps verb names to handler functions.

When the MCP server starts, the registry is final and the verb catalog is
serialized into the `request` tool description for client discovery.
Mid-process verb changes are not supported in v1.

Unknown verb names at dispatch time return
`{ ok: false, tool: "<name>", error: "unknown verb: <name>; registered: [...]"
}` for that op. The request does not abort because of one unknown verb —
sibling ops still attempt.

### Wire shape

MCP `request` tool params:

```json
{ "ops": "<dsl-string>" }
```

The argument name is `ops` for historical reasons (originated when only
parallel batches existed). It carries any of the three syntactic forms.

Response envelope:

```json
{
  "results": [
    { "ok": true,  "tool": "<verb>", "result": <verb-specific-value> },
    { "ok": false, "tool": "<verb>", "error": "<message>" },
    { "ok": false, "tool": "<verb>", "aborted": true }
  ],
  "summary": { "total": N, "succeeded": K, "failed": M, "aborted": A }
}
```

After parsing succeeds, `results.length == summary.total == input ops count`.
Order preserves input order regardless of parallel completion order.

#### Transport-owned per-operation advisories (2026-08-09 amendment)

A successful per-operation envelope MAY carry an `advisories` array beside
`result`:

```json
{
  "ok": true,
  "tool": "stats",
  "result": { "entities": 42 },
  "advisories": [
    {
      "code": "audit_persistence_skipped_read_only",
      "severity": "warning",
      "component": "audit_event_store",
      "reason": "read_only_backend",
      "message": "operation completed, but its dispatch audit event was not persisted because the audit backend is read-only"
    }
  ]
}
```

`advisories` is transport-owned metadata about delivery or execution context;
it is not part of the verb-owned canonical `result`, does not change `ok` or
the batch summary, and MUST NOT be injected into `result`. Advisory objects
have stable `code`, `severity`, `component`, `reason`, and `message` fields.
Presentation and output-format transforms apply only to `result`, so callers
receive advisory objects unchanged. Frame-budget degradation preserves the
array even if an oversized `result` is replaced by a typed
`response_frame_budget_exceeded` error. That replacement changes `ok` to false
and refreshes the batch summary; a discarded result is never reported as a
successful empty response. This is never a pace-and-retry condition — an
identical reissue exceeds the identical budget identically — so `retryable`
is always `false`; the surface has no published `retry_after_ms`/backoff/
breaker policy for this failure class to offer under the general retry
contract. The entry instead carries `recoverable`, naming what the caller
can actually do: `reduce_result_size` for an `Assertive` verb with no
persisted side effect of its own (narrow the request and reissue it), or
`read_outcome` for every other verb — it already committed its effect (or,
for an unregistered verb name, cannot be proven not to have), so the entry
also carries `executed: true` and the caller should read the outcome back
rather than reissue the call. A short, audited list of `Assertive` verbs
that schedule a persisted write on every dispatch (for example a serve
ledger or telemetry event) is excluded from `reduce_result_size` the same
way. This decision is made after the whole request has run — in a chain,
every later operation has already executed by the time a frame-budget
omission is applied to an earlier entry, so a later entry reports its real
outcome and the omission itself is never a chain-abort trigger.

The first governed advisory is
`audit_persistence_skipped_read_only` (ADR-028 Amendment A2). It appears on
successful non-help operations when the configured audit backend is
read-only. Failed, aborted, and help-introspection entries do not carry it.

### Gate enforcement

Per ADR-003, gate enforcement is part of the agent-binary (`khive-mcp`)
dispatch path. The gate sits between the parser and the runtime:

```text
parse → for each op: gate.check(verb, args, namespace_token) → dispatch
```

Gate denial returns a per-op error with the gate's denial message. The request
itself parses and runs; ops the gate denies appear as `ok: false` with a
distinguishable error category.

`kkernel` runs without the gate (operator context, ADR-003). The same DSL
parses and dispatches in `kkernel mcp`, but with `AllowAllGate` installed.

### Future frontends

`khive-request` is the substrate for additional input formats. Planned
frontends layer on top of the DSL parser:

- **LNDL (Lion Natural Directive Language)**: human-friendly natural-language
  parsing layer that compiles to the same `ParsedRequest`. Not in v1.
- **Bash-style positional**: shell-style invocations that desugar to the
  function-call form. Speculative; no current use case.
- **CLI flag form**: `khive create --kind=entity --name=...` for `kkernel`
  one-shot invocations. Planned, not v1.

All future frontends produce the same `ParsedRequest` shape. The runtime
doesn't care which parser produced the AST.

## Rationale

### Why one MCP tool (not many)?

40 tools means 40 schemas to maintain, 40 description blobs in the
`tools/list` response, 40 ways for clients to misinterpret the API. One tool
with a structured DSL means one schema, one description, one client-side
discovery surface.

The cost is the DSL — clients have to know how to construct it. The benefit is
that adding a verb requires no MCP surface change; the verb appears in the
catalog by virtue of pack registration.

### Why function-call syntax (not JSON-first)?

For LLM-generated input, function-call form is materially denser than
equivalent JSON. `link(source_id="a", target_id="b", relation="extends")` vs
`{"tool": "link", "args": {"source_id": "a", "target_id": "b", "relation":
"extends"}}` — same intent, half the tokens.

LLMs also produce function-call patterns natively (it's how they invoke tools
in most agent frameworks). Function-call DSL meets them where they already are.

JSON stays available for programmatic clients.

### Why named arguments only?

Verb signatures evolve. Adding an optional argument to `create` shouldn't break
existing callers. Positional binding ties callers to argument order and
position-of-default-values. Named arguments are forward-compatible.

The token cost is negligible — LLM-emitted DSL already uses named arguments
naturally.

### Why parser as its own crate?

Multiple transports (MCP, future HTTP, FFI, CLI) parse the same shape. Putting
the parser inside `khive-mcp` forces every transport to either depend on
`khive-mcp` (which itself depends on the entire MCP stack) or reimplement the
parser. Both are bad.

`khive-request` has zero runtime dependencies. Transports depend on it without
pulling in unrelated machinery. The parser's contract is pure syntax → AST.
Validation lives in the runtime.

### Why parallel mode is best-effort (not all-or-nothing)?

In most cases, an agent issuing 10 parallel ops wants partial-success
visibility. If op 3 fails because a target was deleted, ops 1, 2, 4-10
shouldn't be penalized. Per-op error reporting is the natural shape.

If a caller needs strict atomicity, the right tool is a verb that runs the
sequence as a single unit (e.g., `merge_entity` is one atomic curation
operation, not a batch of `update + delete`). Pseudo-atomic batches across
arbitrary verbs are misleading — they suggest atomicity the runtime can't
deliver across multiple backends or capabilities.

### Why chain mode aborts but doesn't roll back?

Chains express "do A then do B with A's result." If A succeeds but B fails,
the user knows that A's effect is persisted. Implicit rollback would mean
either (a) chains are pseudo-transactions across arbitrary verbs (false for
the same reasons as above), or (b) hidden side effects when B fails that the
caller didn't ask for.

Explicit abort + persisted prior-ops is honest. The caller sees what happened
and decides how to recover.

### Why 100 ops max?

Bounded resources. 100 is well past observed usage. If the limit hits in
production, it gets raised; the constant lives in one place
(`khive-request::MAX_OPS`).

### Why verbs are pack-registered (not parser-known)?

The parser shouldn't know what verbs exist. If it did, adding a verb would
require parser changes — which means a `khive-request` release, which means
coupling unrelated crates. Pack-registered verbs are looked up at dispatch
time against the runtime's `VerbRegistry`. The parser produces strings; the
registry resolves them.

## Alternatives Considered

| Alternative                        | Why rejected                                                                               |
| ---------------------------------- | ------------------------------------------------------------------------------------------ |
| Per-verb MCP tools                 | 40+ tools to maintain; massive `tools/list` response; no batch composability.              |
| JSON-only wire format              | Token-inefficient for LLM-generated input; function-call form is denser.                   |
| Positional arguments               | Brittle as verbs evolve; named args are forward-compatible.                                |
| Parser inside `khive-mcp`          | Couples non-MCP transports to MCP-stack dependencies.                                      |
| All-or-nothing parallel batches    | Misleading atomicity claim; rollback across multiple backends/capabilities isn't possible. |
| Implicit chain rollback            | Hidden side effects when later ops fail; not honest.                                       |
| Higher op limit (1000+)            | Premature; observed usage is well under 100.                                               |
| Verbs in a parser-known closed set | Couples parser to runtime release cycle.                                                   |
| YAML/TOML wire format              | More parser surface; LLMs don't natively emit either; JSON literal values cover all cases. |

## Consequences

### Positive

- One MCP tool — minimal discovery surface, no per-verb tool maintenance.
- Function-call DSL is LLM-dense; chain syntax matches "do A, then B with A's
  result" thinking.
- Parser is transport-agnostic — same DSL works over MCP, future HTTP, FFI.
- Pack-registered verbs appear in the catalog without parser changes.
- Per-op error reporting gives callers fine-grained recovery.
- 100-op limit prevents accidental DoS without restricting normal use.

### Negative

- Clients must construct the DSL string (or use JSON form). Adds a
  client-side parser dependency or a string-templating responsibility.
  Mitigated: the JSON form is always available; client libraries can wrap
  the DSL.
- Parallel mode is best-effort, not transactional. Callers must check per-op
  results.
  Mitigated: that's the only honest shape; transactional batches are deferred
  pending a real use case.
- Chain abort leaves committed prior ops in place. Callers must reason about
  partial state.
  Mitigated: documented; in most patterns the prior op's effect is desired
  anyway.

### Neutral

- LNDL and other natural-language frontends are deferred; they compile to the
  same `ParsedRequest` when they ship.
- The `ops` parameter name is historical; clients name it consistently.
- Verb catalog in tool description regenerates at startup based on loaded
  packs.

## Implementation

- `crates/khive-request/src/lib.rs`:
  - `parse_request(input: &str) -> Result<ParsedRequest, DslError>`
  - `ParsedRequest`, `ParsedOp`, `ExecutionMode` types
  - Hand-written recursive-descent parser for function-call form
  - JSON form via `serde_json::from_str` + conversion
  - `MAX_OPS: usize = 100`
- `crates/khive-mcp/src/server.rs`:
  - Single `#[tool] request(ops: String)` exposed
  - Dispatches parsed ops through `VerbRegistry` (ADR-003)
  - Parallel mode: `join_all`
  - Chain mode: sequential await + `$prev` substitution
  - Response envelope: `results` + `summary`
- `crates/khive-mcp/src/tools/request.rs`: tool param struct and schema.
- `crates/khive-mcp/src/server.rs`: dynamic catalog injection from `VerbRegistry`
  (`build_verb_catalog`, `KhiveMcpServer::verb_catalog`).
- `crates/khive-runtime/src/registry.rs`: `VerbRegistry` — registration,
  lookup, catalog enumeration.

## References

- ADR-003: System Architecture — `VerbRegistry`, dispatch model, gate
  enforcement, binary boundary.
- ADR-007: Namespace — `NamespaceToken` flows through dispatch into every
  handler.
- ADR-008: Query Layer Separation — `khive-query` parses GQL/SPARQL (a
  different kind of input); `khive-request` parses the verb-dispatch DSL.
- ADR-014: Curation Operations — verbs that the DSL invokes (update, merge,
  delete).
- ADR-017: Pack Standard — how packs register verbs with the `VerbRegistry`.

## Amendment 1 (2026-09-22): operation attribution is the complete contract, with no argument capture

**Status**: Accepted.

Originating issue(s): #2049

Every audit event produced within an operation's scope carries that operation's zero-based
lexical position in the parsed request (`op_index`) and one closed provenance value,
`literal` or `resolved` (`ref_resolution`): `resolved` means at least one argument of that
operation consumed a `$prev` reference; `literal` means none did. Position is assigned from
source order at parse time, not from dispatch or completion order, so an operation that
finishes out of order is still attributed to its written position. This pair is carried on
every carrier the runtime produces for that operation's scope, including the gate-audit and
domain-event carriers, and public event `list`/`get` expose the same pair unchanged. Several
audit or domain rows may share one operation's index; the pair identifies which operation
produced a row, not a uniqueness constraint on rows.

This is the complete attribution contract. It does **not** identify which parameter carried
a reference, the reference's path, or any argument's value, and it does **not** let a caller
or a reader compare two operations' argument envelopes for equality. A capability that needs
per-argument identification or cross-request argument equality is a separate product
requirement and needs its own ADR; it is not satisfied by, and must not be retrofitted onto,
`op_index`/`ref_resolution`.

A pre-dispatch parse failure, or a chain tail aborted by an earlier failure, produces no
operation-scoped audit event for the operation that never ran (see "Chain abort behavior"
above). A row produced outside any request's operation scope (a legacy row written before
this contract, or a row from a direct, non-request write path) carries both fields absent,
never a synthesized `0`/`literal` default; absence is preserved, not backfilled.

## Amendment 2 (2026-09-22): parallel units of linear chains, `[chain, chain]`

**Status**: Accepted.

Originating issue(s): #890

### Grammar

```text
request := chain | "[" chain ("," chain)* "]"
chain    := operation ("|" operation)*
```

A comma inside the outer brackets separates independent **units**; a pipe inside one unit
sequences that unit's operations exactly as plain chain mode already does. Nested brackets, a
chain whose operand is itself a bracketed list, a dangling pipe, an empty unit, and an
unbracketed comma list that also contains a pipe remain parse errors. The existing JSON form
is unchanged: it is always a flat list of independent operations, and a `"$prev"`-shaped
string inside it is still rejected per `DslError::PrevRefInJsonForm`.

### Parsed representation and execution

The parser produces one source-ordered list of leaf operations plus a nonempty partition of
that list into contiguous, non-overlapping ranges: `Single` has one range of length one,
`Chain` has one range covering every leaf, and the new `Parallel`-of-`Chain`s shape has one
range per bracketed unit. For `[a(), b() | c(), d() | e()]`, the leaves are indexed 0–4 in
source order and the unit ranges are `[0,1)`, `[1,3)`, `[3,5)`. `op_index` (Amendment 1) is
assigned from this same global, source-ordered leaf list; no new event schema is needed.

Each unit owns its own `$prev`: the first leaf of a unit cannot reference `$prev`, and no
unit may reference another unit's result. Units dispatch concurrently, each leaf within a
unit sequentially, exactly as plain chain mode does today.

### Failure scope

A failed leaf aborts only the later leaves of its own unit, reported `aborted: true` exactly
as in plain chain mode. Every other unit continues, subject only to the request-wide
concurrency and budget limits below. A leaf already committed before its unit's abort is not
rolled back. This is the same "abort but don't roll back" rule the base ADR already states
for a plain chain.

### Static write-key conflict preflight

The existing static write-key extraction (used today only to detect conflicts between
sibling leaves of a flat parallel batch) is applied per unit and then across units: a
statically known write key may repeat any number of times **within** one unit, because a chain's own
leaves are already ordered. But if the same statically known key appears in **different**
units, every affected unit is refused in full, before any of its leaves dispatch, with the
refusal on each affected unit's first entry naming the conflicting global leaf positions.
Units that share no statically known key run normally.

This preflight is deliberately incomplete and stays that way: it sees only statically
extractable write keys, not `$prev`-resolved or otherwise dynamic targets, and it is not a
serializability guarantee. Two units whose targets are both unresolved at parse time, or
resolve to the same row only at dispatch time, are not caught by this preflight and race
under their own verbs' existing transaction, compare-and-set, or uniqueness contracts; a
caller that needs those two writes ordered puts them in one chain instead of two units.

### Concurrency and response budget

At most eight units are concurrently active per request, matching the existing eight-slot
parallel-batch limit; a unit occupies one slot until it finishes and has at most one leaf in
flight at a time. There is no per-unit multiplication of the eight-slot limit. The existing
100-operation cap (`DslError::TooManyOps`) counts total leaf operations across every unit,
not the count of outer units. The existing per-request inline response byte budget
(`BATCH_RESPONSE_BUDGET_BYTES`) is one aggregate budget shared by the whole request, not a
private budget per unit; once it is exhausted, no new leaf is admitted anywhere in the
request, including a continuation of an already-active unit, while leaves already in
flight are allowed to finish and their actual disposition is recorded. A never-started leaf
past that point is reported `response_budget_exceeded`/`not_committed`, and its unit's
remaining tail is aborted; a completed write whose response could not be retained under the
budget is still reported committed, with its `domain_result` omitted per the existing
bounded-response convention, and is never reported `not_committed` for that reason alone.

### Response accounting

Results are returned as one flat, leaf-ordered list regardless of which unit completes first.
Each entry carries its global `op_index` (Amendment 1) plus additive `unit_index` and
`step_index` fields locating it within its unit; no nested per-unit envelope replaces the
flat leaf list. `summary.total` counts leaf operations; `succeeded` counts `ok: true`
entries; `aborted` counts never-run dependent tail entries; `failed` counts the remainder;
`total = succeeded + failed + aborted` as today. `status` remains `success` only when
`failed` and `aborted` are both zero and is `partial` otherwise, including when no leaf in
the request succeeded. This amendment adds no new top-level status value.

### What this amendment does not change

Single-operation and plain flat-batch requests keep their existing parse, dispatch, and
response shape unchanged; every existing test asserting the pre-amendment rejection of an
unbracketed comma-plus-pipe mix, a dangling separator, or a nested batch continues to hold.
This amendment adds no cross-unit isolation guarantee, no recursive nesting beyond one level
of brackets, and no change to any verb's own per-item limits.

## Amendment 3 (2026-11-14): optional compact discovery catalog

**Status: Accepted 2026-11-14 (#6630).** Refs #6604. This qualifies the request tool's discovery
catalog presentation; it changes no callable verb or request argument.

`kkernel mcp --catalog-verbosity full|compact` selects the presentation for that
MCP server instance. `full` is the default and preserves the complete request-tool
description byte-for-byte for the same catalog. Rust callers may select the same
mode through `KhiveMcpServer::with_catalog_verbosity`; existing constructors use
`full`. The setting changes neither runtime configuration identity nor daemon
forwarding, and has no environment-variable or TOML binding.

`compact` retains the exact enabled public callable set required by
[ADR-023](ADR-023-declarative-pack-format.md), including mounted verbs. It emits
one sorted row per verb, retaining every contributing pack and an exact
`verb(help=true)` pointer. Each contribution uses its first nonempty description
line with normalized whitespace, capped at 160 Unicode scalar values including
any shortening ellipsis. Empty descriptions use a help-available placeholder.
A fixed line before the entries identifies the compact presentation, explains
first-line summaries and marked shortening at that limit, and directs callers
to `verb(help=true)` for the full text.

Only the catalog embedded in `tools/list` changes. In compact mode, the rest of
the request-tool description, including ops syntax, response shape, and bridge
control note, is emitted in full. `verb(help=true)` and `verbs`
retain full descriptions; argument definitions, dispatch, pack selection, and mounted
catalog refresh and refusal behavior remain unchanged. Acceptance exercises
actual MCP discovery and calls, default/full byte equality, complete compact
names and contributors, disclosure and truncation boundaries, full help, both
parsed single- and multi-backend construction paths, and mounted refresh failure.

## Amendment 4 (2026-12-02): optional pack index discovery catalog

**Status: Accepted 2026-12-12 (#7130).** Like Amendment 3, this qualifies only the
request tool's discovery catalog presentation; it changes no callable verb,
request argument, or help text. It serves row K21 of the user friction list
(#7119), whose acceptance reads: "Initial discovery stays compact with several
packs while listing how a client can find available verbs. A client can still
retrieve the full parameter and result help for a selected pack verb." The
default does not change, so a client whose server is started without the new
value still receives the full catalog; the ask is met only where a server is
started with `index`. Changing the default is a separate decision and is not
made here. In `index` mode, the base text's statement that the tool's
description lists the verb catalog reads instead: the description lists the
loaded packs and the call that lists a pack's verbs.

### Why

Both presentations Amendment 3 accepts grow with the number of verbs: `full`
prints every description, and `compact` prints one row per verb. Measured on
main at 53f5a759 with a host built by `build_server` (`--no-embed`), reading the
`request` tool description from an actual `tools/list`:

| Packs loaded                | Verbs | `full` description | `compact` description |
| --------------------------- | ----- | ------------------ | --------------------- |
| default set, 14 packs       | 177   | 84,696 bytes       | 37,466 bytes          |
| every linked pack, 17 packs | 209   | 109,711 bytes      | 43,813 bytes          |

In every row 4,913 bytes are the text before the catalog heading (ops syntax,
response shape, bridge control note), the same in both modes; the catalogs
themselves are 79,748 and 32,518 bytes for the default set and 104,763 and
38,865 bytes for every linked pack. A client that reads the tool description at
connection pays this before its first call, and `compact` still adds about 186
bytes for each verb a pack ships.

### Decision

`kkernel mcp --catalog-verbosity` takes a third value, `index`. `full` stays
the default and keeps Amendment 3's byte-for-byte guarantee; `compact` is
unchanged. `KhiveMcpServer::with_catalog_verbosity` accepts the new value and
existing constructors still use `full`. As in Amendment 3, the setting changes
neither runtime configuration identity nor daemon forwarding, and has no
environment-variable or TOML binding.

In `index` mode the catalog under the heading is:

1. One fixed line: `Index catalog: one row per pack with the number of verbs it
   serves here. verbs(pack="<pack>") lists a pack's verbs with their
   descriptions; <verb>(help=true) returns one verb's full help.`
2. One row per pack that serves at least one advertised verb, sorted by pack
   name: `<pack>: <n> verbs — verbs(pack="<pack>")`, with `verb` when `n` is 1.

`n` counts exactly the verbs `full` and `compact` list under that pack: enabled
public verbs, with verbs disabled under
[ADR-023](ADR-023-declarative-pack-format.md) and subhandlers left out; mounted
verbs under the pack their mount names, which covers routed computer packs; and
a verb contributed by two packs counted under each. The rows and their counts
equal the `pack_counts` that `verbs()` returns, less the packs whose count is 0.

Only the catalog changes. The text before the heading is emitted in full and
is byte-identical across `full`, `compact` and `index`. `verbs` with or without
`pack` and `category`, `verb(help=true)`, dispatch, the unknown-verb error,
pack selection and the server instructions are unchanged. A mounted catalog
refresh renders the index from the refreshed snapshot, and a refresh failure
behaves as Amendment 3 describes.

The cost is one round trip: a client in `index` mode sees no verb names until
it calls `verbs(pack=...)`. That is why `index` is opt-in and the default is
not changed.

### Size bound

The index grows with the number of packs and the length of their names, never
with verbs. A row is `2 × name + digits(n) + 28` bytes (27 when `n` is 1),
counting the em dash as 3 bytes and the line break. For every pack linked into
this build (16 rows; `workspace` serves no verb here) the rows come to 640
bytes and 828 with the fixed line and its line break; these figures are
computed from the row form above, and the implementing change measures them.

The bound: in `index` mode, with every pack linked into the build loaded, the
catalog under the heading is at most 1,536 bytes, so the whole description is
at most the text before the heading plus the heading plus 1,536 bytes. Adding
verbs to a pack changes the index only by the width of its count.

### Acceptance

- Actual MCP discovery and calls in `index` mode, on both parsed single- and
  multi-backend construction paths.
- Default and explicit `full` remain byte-equal; the text before the heading is
  byte-equal in all three modes.
- Index rows equal `verbs()`'s nonzero `pack_counts`, name for name and count
  for count, with a disabled verb and a subhandler absent from the counts and a
  pack whose verbs are all disabled absent from the rows.
- A fixture pack served with k verbs and with k + m verbs renders index
  catalogs of equal length when the width of the count does not change.
- Mounted verbs are counted under their pack, a refresh updates the count, and
  a refresh failure keeps Amendment 3's behaviour.
- The 1,536-byte bound holds with every linked pack loaded, and the measured
  size is recorded in the implementing change.
- `verbs(pack=...)` and `verb(help=true)` return the same results as in `full`.
- An unknown `--catalog-verbosity` value is refused before the host opens, and
  the refusal names `full`, `compact` and `index`.

## Amendment 5 (2026-12-12): `index` is the default catalog of `kkernel mcp`

**Status: Accepted 2026-12-12 (#7845).** This changes only which catalog `kkernel mcp` serves when
`--catalog-verbosity` is not given. Amendment 4's three renderings and their
guarantees are unchanged.

### Context

Amendment 4 kept `full` as the default because a client in `index` mode sees no
verb names until it calls `verbs(pack=...)`. The other side of that trade is
the size every client reads at connection: by Amendment 4's table, 84,696 bytes
for the default 14 packs and 109,711 bytes with every linked pack; the default
set's catalog alone is 79,748 bytes for 177 verbs, about 450 bytes a verb. The index stays within 1,536 bytes
under the heading whatever the verb count. One round trip to
`verbs(pack=...)` costs less than that read on every connection, so the
default moves to `index` from 1.0.

### Decision

- `kkernel mcp` with no `--catalog-verbosity` serves `index`.
  `--catalog-verbosity full` serves the complete catalog, byte for byte what the
  default served before this amendment. `compact` is unchanged.
- `CatalogVerbosity::default()` is `Index`, the same as the command.
- Server constructors that take no verbosity keep `full`, as Amendment 4 states,
  so a Rust caller's output does not change; `with_catalog_verbosity` selects
  any mode.
- The setting still changes neither runtime configuration identity nor daemon
  forwarding, and still has no environment-variable or TOML binding.
- The release notes carry an upgrade note that names
  `--catalog-verbosity full`.

### Acceptance

- With no option, the parsed single- and multi-backend hosts and the
  `kkernel mcp` coordinator host serve a request tool descriptor byte-equal to
  the one `--catalog-verbosity index` serves, and different from `full`.
- A server built by a constructor that takes no verbosity serves a descriptor
  byte-equal to explicit `full`.
- `verbs()` returns the same result in every mode.
- The changelog's upgrade notes name `--catalog-verbosity full`.
