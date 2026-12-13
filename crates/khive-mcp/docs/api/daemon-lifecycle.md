# Daemon lifecycle — probe, recovery, forwarding (ADR-049)

`daemon` (`src/daemon.rs`) is the client side of the warm-daemon protocol: it
probes an existing `khived` daemon, spawns one if absent, recovers from a
stale/dead one, and forwards request frames over the daemon socket. This
document is the extended rationale for the concurrency and safety properties
that the inline doc comments summarize.

## Supervised startup (ADR-185 Amendments 1–4)

A supervisor launches the daemon through `kkernel supervisor launch`. The
launcher publishes a marker for its socket before replacing itself with
the daemon. Its four lines contain the supervisor job label, the launcher's
PID, the restart interval in whole seconds, and a fresh UUID v4 incarnation
claim. Unix exec preserves that PID. A client may ignore the fourth line;
the launcher uses it to distinguish a live job from a daemon whose PID was reused.
The interval must match the supervisor's restart policy. A legacy two-line
marker has a ten-second interval. A nonempty `KHIVE_SUPERVISOR_MARKER` overrides
the path for isolated tests; it is not a second ownership declaration.

Without that override, the default socket retains `~/.khive/khived.supervisor`,
including when `KHIVE_SOCKET` explicitly spells the default path. A private
socket appends `.supervisor-marker` to its complete pathname: `/tmp/x.sock`
uses `/tmp/x.sock.supervisor-marker`. Empty overrides are ignored. Launcher,
client, daemon claim checks, release and the local installer use this rule;
Launcher/client ownership locks remain `<marker>.lock`; the installer retains
the separate boot-lock protocol described below. A default supervisor's marker
therefore does not delay a private socket's startup. Path spellings are compared
without filesystem canonicalization; participants must agree on the rendezvous
spelling or explicit marker path.

Upgrade an older private supervisor that used the implicit global marker by
stopping the job first, releasing its old marker with the matching label and
an explicit old-path override, then restarting the upgraded launcher and clients.
An old global marker is never automatically removed or adopted. Mixed-version
private deployments can keep an agreed explicit marker path during upgrade.
Default deployments and explicit overrides keep their existing marker files.

With a marker and no responsive socket, a client waits for at most three
restart intervals from the start of its request. The bound applies to both
live and dead marker PIDs; rewriting the marker during a crash loop does not
renew the request's wait. The client checks the socket and marker again while
waiting. A responding daemon receives the request; removing the marker
restores ordinary automatic startup. An earlier caller deadline returns a
retryable starting error instead of starting another process.

If the bound expires while the marker remains and the socket still does not
answer, the client may bootstrap a daemon. It logs “supervisor present, daemon
absent” with the job, PID and liveness, marker age, and elapsed wait. This is
degraded supervision: the client-started daemon may hold the socket until the
next supervisor launch replaces it. A spawning client holds
`<marker>.lock` through its daemon's readiness wait; the launcher holds that
same lock through publication and exec. A client blocked on the lock returns
`supervised_daemon_starting` with `retryable: true` if its caller deadline or
the bounded lock wait ends before dispatch. The client cannot kill or replace
a responsive incumbent, bypass configuration checks, or replay an ambiguous
mutation. No permanent “not yours to start” refusal remains on this path. An
unreadable marker is still a claim; it is not treated as absent.

Degraded bootstrap starts a daemon only where none is alive. If the PID file
names a live daemon that does not answer and a marker (readable or not) claims
the rendezvous, the client sends no signal and returns
`supervised_daemon_unresponsive` (`not_committed`) naming the PID-file pid, the
marker's job and pid, and the marker path. Restarting that daemon is the
supervisor's job; a marker left behind by a removed supervisor must be removed
by hand before clients recover the rendezvous again.

Recovery also requires the socket and the PID file to belong to one
rendezvous. When exactly one of `KHIVE_SOCKET` / `KHIVE_PID` is set and the
socket does not answer, the request is refused with `rendezvous_split`
(`not_committed`) before any marker read, signal or spawn; the data names both
variables and both resolved paths. A socket that answers is forwarded to as
before. Set both variables for a private rendezvous, or neither.

The daemon records how each incarnation ended in `<pid file>.exit`:
`running pid=<p> started=<time>` after it claims the PID file, then
`exited pid=<p> reason=<signal SIGTERM|signal SIGINT|idle|error>
sender_pid=<n|unknown> at=<time>` when shutdown begins. The next boot logs the
previous line at WARN on `khive.boot`, or `recorded no exit (killed or crashed)`
when the record still says running, together with the effective descriptor
limit (`RLIMIT_NOFILE`).

The launcher probes the socket while holding the lock. If a same-uid
client-started khive daemon answers, the launcher asks for handover on the same
credential-bound socket connection. The daemon acknowledges and sends SIGTERM
to itself, then the launcher waits up to one restart interval for it to leave
before exec. Missing acknowledgement refuses the launch. The launcher never
signals a captured numeric PID or an unidentified or foreign-uid socket holder.

Only a launcher with the marker's own label can replace or release it. A
foreign label causes refusal without modifying the marker. Publication uses
a temporary file in the same directory and atomic rename. The daemon itself
never writes or removes the marker. A configuration refusal in the launcher
releases its own claim and exits successfully so the supervisor does not
restart it. On a deliberate stop, the deployment must first stop the job and
then run `kkernel supervisor release --label <job-label>`. A crash retains the
marker while the supervisor restarts the process.

The restart interval must allow for startup work: measure supervised
start-to-bind time and allow it to fit within two intervals. A marker's PID
alone cannot prove that the supervisor is healthy: a reused PID and a crash
loop are both bounded by the same client wait.

The temporary marker written by `make local` has three lines and follows the
same socket-derived path rule. It publishes atomically and rechecks its label
and PID before cleanup under the configured boot lock. That lock remains
distinct from the launcher's marker lock. The launcher's serialization guarantee
covers cooperating `supervisor launch` and `supervisor release` commands; this
path change does not extend that guarantee to the installer's separate protocol.

## Long-poll deadlines and one read replay (#3045)

For each request, MCP admission, local/daemon dispatch, and a socket exchange
without an inherited deadline use the greater of the configured read timeout
and the sum of effective `comm.inbox` waits plus five seconds. The five seconds
cover transport, scheduling, and response serialization beyond the intentional
wait. A single `wait_ms=30000` therefore receives 35 seconds under the default
30-second read timeout. Only values allowed by the handler's exported
`MAX_INBOX_WAIT_MS` contribute; invalid literal values do not extend the budget.
A chain's unresolved `wait_ms=$prev...` reserves that handler maximum. Summing
also covers batches that execute in bounded waves. The parser's 100-op cap
bounds the allowance to 3,005 seconds, or the larger configured timeout
(itself capped at 3,600 seconds). An earlier inherited caller deadline always
wins; nested dispatch cannot renew it.

The CLI forwarding adapter and MCP bridge permit **one full resend** after
EOF/reset loses a fully written request's response, only when every operation
is `Read` in the shared `classify_operation` table. This replaces Amendment 9's
two-resend, five-handler MCP opt-in. MCP additionally requires trusted
registration under the canonical owning pack; custom and mounted handlers
cannot inherit eligibility from a familiar name or speech-act category. CLI
forwarding uses the built-in classification before constructing a local
runtime. Empty, malformed, unknown, Write, and mixed requests never qualify;
`help`/`dry_run` do not change classification.

The resend follows a 100 ms delay. Its single window is one request allowance
plus that delay, capped by the original caller deadline and any active
reconnect deadline. The attempt consumes its allowance even if the socket is
missing. Cancellation prevents another attempt. Request identity, namespace,
pack fingerprint, and correlation id remain unchanged; results may reflect a
later snapshot and incidental audit/cache effects may repeat. This is not
exactly-once delivery. A failed resend never permits local dispatch or daemon
lifecycle recovery after the original full write.

Read timeouts remain nonretryable `ParseFailure`, as do malformed responses;
protocol/identity mismatch and explicit errors also stay terminal. A fully
written mutation with a lost response retains the existing ambiguity error.

Regression sources use the production Unix frame handler and CommPack schema:
two concurrent empty-inbox ceiling polls, including one injected response
loss, and a real committed send whose lost response must never be redispatched.
An async-only peer separately exercises MCP admission with manually advanced
Tokio time and an earlier outer deadline. These fixtures make no production
latency guarantee beyond the finite configured allowance.

## Local reader pools in forwarding clients

A Unix, file-backed MCP client that permits daemon forwarding selects one SQLite
reader per local store before opening its pools. This includes declared pack
backends and the direct events sidecar. The default daemon and an explicitly
daemonless client (`KHIVE_NO_DAEMON=1`) retain the normal CPU-based pool size,
clamped to one through eight readers. In-memory and non-Unix hosts retain their
existing sizing. A hosting application's explicit reader count takes precedence
over the forwarding default; no new CLI or environment setting is introduced.

This is a startup policy based on forwarding eligibility, not a connection probe:
the client still constructs its local stores and registry. They perform schema
and pack initialization and remain available for permitted local fallback, including
`save_to` requests. The bridge writes saved results after dispatch, whether the
operations ran locally or in the daemon. A client that later loses its daemon continues with the same one-reader
pools. Reads queue under the existing admission and timeout rules; there is no
pool rebuild, lazy store construction, or automatic growth. The ordinary daemon
fallback and refusal rules are unchanged.

## Recoverer lock — mutual exclusion across concurrent recoverers (#838)

`kill_and_respawn` kills a stale daemon and spawns a fresh one. It implements
**double-checked recovery**: a cheap bounded `probe_only` frame is sent under
the shared boot/recovery lock first, letting a client that finds the daemon
obviously alive return `Skipped` immediately without ever touching the
recoverer lock.

Before #838, a bare `Dead` reading on the initial probe fell straight into
`confirm_genuinely_dead` → kill → spawn with no linearization point across
concurrent recoverers — two clients racing from a genuinely dead daemon could
both classify `Dead` and both spawn a replacement. The fix acquires
`try_acquire_recoverer_lock_until` — a SEPARATE lock file from the daemon's
own boot lock — before `confirm_genuinely_dead` runs, and holds it through
kill + spawn. This makes recovery mutually exclusive across recoverers
without risking a deadlock against a booting daemon: the daemon itself never
acquires this lock, only `kill_and_respawn` does. A bounded, deadline-aware
acquisition (`RECOVERER_LOCK_TIMEOUT_MS` = 16000, generous enough to cover a
peer's full worst-case critical section) is used instead of an unbounded
`flock` so a second recoverer never blocks forever on a wedged first one.

A second lock file (rather than reusing the boot lock for the whole span) is
required because the daemon acquires the boot lock as the very first thing
it does on boot (`acquire_daemon_boot_guard`, see `kkernel::main`) — a client
holding that SAME lock across confirm-through-spawn would deadlock every
recovery attempt against the very child it just spawned and is waiting to
observe. `confirm_genuinely_dead` still uses the boot lock internally
(bounded, per-round) purely to detect quiescence; it never holds it across
the whole function. The recoverer lock is orthogonal — it excludes peer
recoverers from each other, not from the daemon.

Outcomes: `Alive`/`Timeout` (initial or confirmed) → `Skipped`, no kill
(NEVER-KILL-SLOW: a timed-out probe means the daemon may be alive but busy,
not dead). `LockContended` (confirm rounds could not establish quiescence) or
the recoverer lock itself timing out → `Uncertain`, no kill — same safe
behavior as `Skipped` but reported distinctly so it is never conflated with a
positive "confirmed alive" result. `Dead` (confirmed, recoverer lock held) →
kill + spawn → `Spawned`.

The test-only `RECOVERY_RACE_BARRIER` forces eight recoverers to reach the
classification-complete point at the same instant. Without it, normal Tokio
scheduling can let one recoverer finish before the others observe anything,
and a nominally parallel test can pass without exercising the lock race.

The recovery launcher is an explicit seam. Production closures still launch
`current_exe() mcp --daemon` and return the owned child handle unchanged. The
shared `daemon/test_harness.rs` fixture instead launches the real
`run_daemon` server in-process on a multi-thread Tokio runtime, so the test can
observe the server-side ownership fence. Its stable oracle is one responsive
daemon, one socket/PID rendezvous, and one successful `stats()` exchange after
quiescence. It deliberately does not require exactly one launch attempt: the
client releases its recovery lock before a launched daemon binds, so losing
attempts are legal as long as the server fence converges to one owner.
Because in-process candidates share a PID, the harness uses an explicit
fault-injection entry point that lets a responsive same-PID incumbent win;
ordinary startup retains its PID-reuse-safe behavior. A losing candidate still
cancels the runtime's process-wide component token, so this fixture deliberately
uses a component-free dispatcher and makes no component-lifecycle claim.

The companion eight-client ParseFailure test closes every connection only
after all real frames have been read. Every client must return the stable
ambiguous-forward error, while kill/spawn counters remain zero and the server
observes no follow-up connection. `scripts/ci.sh daemon-recovery-flake` runs
the paired scenarios 25 times on each CI operating system.

## `confirm_genuinely_dead` — closing the fork-to-flock gap (#758)

`spawn_daemon()` is fire-and-forget: `cmd.spawn()` returns as soon as the
child process exists, well before that child reaches its own
`acquire_daemon_boot_guard()` call. A bare identity probe taken in that gap
sees `NoSocket` and is classified `Dead` even though a replacement daemon is
legitimately on its way up. `confirm_genuinely_dead` retries
`quiesce_then_probe_identity` up to `DEAD_CONFIRM_ROUNDS` times, paced by
`DEAD_CONFIRM_POLL_MS`, and returns as soon as a peer's boot is observed
completing (`Alive`) or going slow (`Timeout`, NEVER-KILL-SLOW). Only
`Dead` once every round agrees.

`quiesce_then_probe_identity` blocks until no concurrent boot holds the
shared boot/recovery lock (bounded by `BOOT_QUIESCENCE_LOCK_TIMEOUT_MS` =
500ms), then re-probes daemon identity — successfully reacquiring-then-
dropping the lock proves neither a peer's kill+spawn nor a daemon's own cold
boot is currently mid-critical-section. Before #838 this used an unbounded
blocking `flock`, so `DEAD_CONFIRM_ROUNDS` bounded probe _count_ but not
elapsed _time_ — a wedged lock holder blocked recovery forever. A
deadline-elapsed or otherwise-failed acquisition returns the distinct
`ProbeOutcome::LockContended` rather than collapsing into `Timeout` (which
means something different: "the daemon itself answered slowly").

## Strict-mode fallback accounting (D2-R1/D2-R3, #947)

`is_daemon_strict_mode` elevates `Illegitimate`-
severity fallbacks (`ConfigMismatch`, `NamespaceMismatch`) from a WARN to an
error-level structured event plus `FALLBACK_STRICT_VIOLATIONS` (D2-R1), and
independently, `fallback_or_reject` rejects the request outright instead of
letting it complete through local dispatch. Together these make an
illegitimate mismatch impossible to miss AND make "strict mode active" a
sound proof that no request in the window was served off the local fallback
path — the daemon-engagement proof in Benchmark SPEC Amendment 1 §3 depends
on this. Every `FallbackReason` is rejected under strict mode, not just the
`Illegitimate` tier — that tier only governs the WARN vs ERROR log level
inside `record_fallback`, an orthogonal concern.

`KHIVE_DAEMON_STRICT` is a tri-state (ADR-049 Amendment 14 §2). An explicit
false value (`0`, `false`, `no`, `off`, any case) turns strict mode off; any
other non-empty value turns it on; unset or empty means strict exactly when a
daemon rendezvous (the resolved socket path or PID file) was on disk when the
request entered `forward_or_spawn`, or is on disk at the decision. The entry
reading is a task-local snapshot taken before recovery can remove a dead
daemon's socket and PID file. With no rendezvous either time, the quiet
`no_socket` fallback applies. `KHIVE_NO_DAEMON=1` remains the way to run
without a daemon.

`fallback_total()` derives its total by summing the five per-reason counters
on read rather than tracking a separate atomic, so total == sum-of-reasons is
a structural invariant instead of a timing-dependent one (two independent
`fetch_add`s could otherwise be observed momentarily out of sync).

The `daemon_fallback` event renders client and daemon configuration identifiers
as stable, full SHA-256 identifiers rather than the path- and topology-bearing
fingerprints used for the equality check. A configuration mismatch also carries
`config_mismatch_field`, naming the first differing fingerprint field without
emitting either field value. Its ordered vocabulary follows the production fingerprint:
`packs`, `db`, `embed`, `extra`, `fresh_tail`, `blob_hydration_bytes`, `backend`,
`outbound`, `git_write`, `backends`, then `pack_backends`. The wire equality check and
fallback decision still use the original full fingerprints.

The `khive_strict_daemon_fallback` marker on a strict-fallback rejection's
`McpError` (#947) lets `request()` in `server.rs` distinguish a refusal before
operation dispatch with local fallback rejected by strict mode from every other
daemon-forward `McpError` (protocol mismatch, oversized frame, ambiguous
post-write outcome), which stay RPC-level errors.

## Configuration mismatch diagnostics (#6542)

After a pack or engine configuration change, a running daemon can reject a
request because it still serves the old configuration. In strict mode, the
forwarding error and the final MCP failed-operation envelope retain
`reason=config_mismatch` and identify the daemon's reported PID when available.
The message instructs the operator to stop or restart that daemon, through its
supervisor if managed, and then retry.

The receiver supplies a numeric `daemon_pid` in the existing configuration
mismatch `error_detail` object. The client accepts only a positive integer that
fits in a u32. Missing or malformed metadata is reported as PID unavailable;
an older daemon may not send the field. The client does not infer a PID from
its own process or a PID file. The optional JSON member does not change the
protocol version, and older clients can ignore it.

The PID is explicitly described as **reported**. It is diagnostic information,
not kernel-authenticated ownership evidence. Use the supervising service to
restart a managed daemon; for a manually managed process, establish ownership
before stopping it. The configuration-refusal path itself performs no process
signal, socket/PID-file removal, or restart.

The final MCP message is constructed from local static text and the validated
numeric PID. Arbitrary peer error text, configuration field values and paths
are not copied into it. Single and parallel requests keep their failed-operation
entries with `not_committed`; a chain keeps its first failure and aborted tail.
Summary counts, status, strict-fallback markers and other refusal reasons retain
their existing behavior.

Explicit `KHIVE_DAEMON_STRICT=0` retains the existing local fallback for
configuration mismatch, including missing or incompatible served-configuration
echoes. Strict-mode refusal still records the existing fallback reason exactly
once, and explicit non-strict mode does not add a strict violation. This remedy
does not change the compatibility decision or authorize a new recovery attempt.

## Strict pack compatibility at stdio startup (#6662)

Before opening its Unix stdio transport, a strict server sends one probe-only
identity frame to the existing daemon, with a 500ms ceiling for the whole
exchange. An explicit configuration refusal with a valid current fingerprint
whose first differing field is `packs` refuses startup before MCP initialization,
tools discovery or the first request. Pack equality and the public configuration
fingerprint are unchanged; a narrower client cannot forward through a broader
daemon.

The refusal names the pack mismatch and tells the operator to use the daemon's
pack set, or a separate daemon with its own configuration and store for the
narrower set. It reuses the configuration-mismatch PID and stop/restart remedy
above. It copies no peer-provided text or configuration values. The probe runs no
verb and performs no daemon launch, signal, recovery or rendezvous-file cleanup.

Only positive pack-mismatch evidence adds a startup refusal. A missing, slow or
unreadable peer, an incompatible protocol, an unparseable fingerprint, and other
configuration differences retain the existing request-time checks. Explicit
non-strict mode and `KHIVE_NO_DAEMON` bypass this preflight. The existing strict
default based on an on-disk rendezvous still applies. This startup check is not a
per-operation fallback and does not increment fallback counters.

## Bridge executable replacement

The Unix stdio bridge snapshots its resolved executable path and device/inode
before configuration and database boot; filesystems without an inode use mtime.
Each request checks the installed file before admission, at most once per second
across requests. A replacement returns the protocol recovery error shape with
`reason: "executable_replaced"` and a retry instruction, then re-execs the saved
path through the existing post-flush hook. Missing files or failed metadata reads
only produce a debug log. Daemon and one-shot execution do not activate this guard.

Each resumed process captures its own image again, so repeated installations can
heal without changing the wire protocol version. The protocol mismatch trigger
and its resumed-generation loop-breaker remain separate and unchanged. The same
concurrent-flush limitation below applies to executable replacement.

## `trigger_bridge_self_heal` — concurrency accepted-risk note (#714)

Called from both `forward_or_spawn`'s `ProtocolMismatch` arms (first-attempt
and post-recovery-retry). `ProtocolMismatch` covers both directions: a daemon
behind this bridge and a daemon ahead of it. The second is the rebuilt-binary
case the re-exec exists for (the on-disk binary was swapped and the daemon
respawned from it while this process kept the old one); before it was routed
here, that direction returned the hard error on every request and never
re-exec'd. If the bridge is mid-flight on more than one
outstanding client request when the mismatch fires, only the request that
triggered this arm gets the ambiguous-error-then-resume treatment; any other
in-flight request loses its response the same way it would if the process
crashed — a pre-existing risk, not introduced by this change.
`fire_pending_self_heal` fires on the next successful flush of _any_
message, not specifically the mismatch response's own flush — on this
bridge's dominant single-request-at-a-time usage those are the same event,
but a genuinely concurrent second in-flight request could in principle flush
first. Strictly better than the pre-fix timer (which could fire before _any_
flush completed), and the same class of pre-existing risk, not a new one.

`SelfHealOnFlushTransport` wraps the transport (rather than the handler)
because `rmcp`'s own service loop enqueues a tool handler's response and
returns almost immediately, then performs the real write+flush on a
separately spawned task with no duration bound — the handler has no way to
await it directly. Wrapping the transport intercepts every flush completion
regardless of which task drives it.

## `forward_or_spawn` — the `None` contract (#644)

`None` asks the bridge to dispatch locally. It covers explicit daemon opt-out
(`KHIVE_NO_DAEMON`), a definitively absent/refused socket (`NoSocket`), and the
existing compatibility fallbacks permitted in non-strict mode. Those
compatibility decisions occur after reading the daemon's response; they are
distinct from an unknown transport outcome after a write. A connect error that
does not prove absence (`Unreachable`) returns `Some(Err)` immediately because
the client cannot know whether a healthy daemon is serving other processes.
`Some(Ok)` and `Some(Err)` both prevent local dispatch.
Under strict mode, the `NoSocket` case becomes `Some(Err(..))`
instead (see `fallback_or_reject`) — `KHIVE_NO_DAEMON` itself is unaffected,
since it is the caller's explicit, unconditional opt-out (nothing is ever
recorded or counted for it). In both modes, a `NoSocket` outcome whose daemon
launch preflight refuses the current configuration (for example an events
socket path over the platform limit) returns `Some(Err(..))` with `reason`
`daemon_launch_preflight` and `domain_disposition: "not_committed"`, before any
recovery wait: a daemon launched from that configuration would exit before
binding. Once the real frame IS fully written
(`ResponseTimeout`/`ResponseLost`/`ParseFailure`/`ProtocolMismatch`), this
returns a hard error immediately instead of killing/respawning/retrying or
falling back locally. The first three carry `reason` `daemon_slow` (with
`phase: "after_write"`), `daemon_connection_lost` and `parse_failure`, all with
`domain_disposition: "unknown"`; a boot-fence identity probe that times out
returns `daemon_slow` with `phase: "before_dispatch"` and `not_committed`.
The boot fence's wait for the boot/recovery lock ends at the request's
deadline and never runs past `BOOT_FENCE_LOCK_WAIT` (30 s); a lock still held
then returns the same `daemon_slow` refusal with `phase: "before_dispatch"`
and `not_committed`, so a stalled holder cannot block the client indefinitely
(#7546).

Connection classification is intentionally narrow (#1242): `ENOENT` and
`ECONNREFUSED` are `NoSocket`, preserving first-spawn and stale-socket
self-heal. `EACCES`, `EPERM`, and every other indeterminate connect failure
are `Unreachable`; they return the structured `daemon_unreachable` error and
perform zero lifecycle actions in both strict and non-strict mode.

## Cancellation after daemon admission (#2091, #2222)

The MCP bridge assigns every request attempt a nonzero `request_id` when the
caller omitted one. That id is carried by the daemon frame, echoed on its
response, and stamped into every operation's audit event. An explicit caller
value is preserved. This is correlation and observability, not a
cross-attempt idempotency key.

Cancellation is split at daemon admission. A token already cancelled before
admission starts no daemon or local dispatch. Once the owned forwarding task
has been spawned, dropping the outer handler only detaches from that task; it
does not close the socket or cancel the daemon exchange. A handler that remains
alive after a cancellation notification waits for and returns the daemon's
actual envelope, including every committed success and validation failure in a
partial batch. If the handler itself disappears, the task still reaches a
terminal daemon outcome and the request-id-correlated per-op audit rows remain
available. If forwarding returns `None` without writing a frame while the
request was cancelled, local fallback is refused so cancellation cannot start
fresh side effects.

This changes only cooperative MCP cancellation after admission. A process
crash or irrecoverable transport loss can still leave an outcome unknown and
must not be retried blindly.
