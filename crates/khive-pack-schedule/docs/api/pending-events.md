# Draining scheduled events through a host registry

An embedding host can fire its schedule store through its existing registry:

```rust,ignore
use khive_pack_schedule::pending_events::run_pending_events_on_registry;

let summary = run_pending_events_on_registry(&schedule_runtime, &registry, false).await?;
```

The runtime supplies the schedule store for discovery, claims, lease renewal,
receipts, recovery, recurrence, and finalization. The registry supplies the
admitted operation handlers, gate, and reminder delivery-failure audit store. They
can route to different backends; the drain never rebuilds a registry or server
from the schedule runtime.

A stored action is one registry dispatch. Its literal arguments receive the
schedule's namespace. The immutable creator provenance supplies its actor;
verified anonymous creators stay anonymous. Replay inherits no extra read
visibility or namespace ownership from the host. Internal subhandlers refuse
before dispatch, except `help: true`, which returns their description without
entering the handler. Reminders retain the ordinary `comm.send` default mailbox
path with `local` replay namespace and no explicit namespace argument.

The registry path uses the Runtime per-operation failure renderer. Known
pre-dispatch failures follow the existing one-shot retry policy; uncertain
outcomes remain indeterminate, while disposition-only uncertainty on a repeat
advances that repeat. Claims, renewable leases, missed-event policies, immutable
provenance checks, receipt recovery, and concurrent-update fences are unchanged.
Only the replay host's event store receives reminder delivery-failure audit rows.

## Adapting an existing request executor

Implement `pending_events::PendingEventReplay` and call
`run_pending_events_with_replay`. Its `replay_operation` receives one tool,
arguments, and the complete `RequestIdentity`, and returns that operation's
canonical entry. Its `event_store` returns the host's audit store, when available.

An executor that returns an envelope must extract its per-operation entry while
retaining its existing request path. A missing or malformed envelope returns
`ReplayUnavailable { message, payload }`; the drain preserves those diagnostics
in an indeterminate receipt. It must not invent a known failure when it lacks an
operation outcome. Canonical operation failures are returned as entries, not as
`ReplayUnavailable` errors. The MCP adapter remains responsible for its server
request executor and envelope.

`DrainSummary` distinguishes invocation, persisted outcome, finalization, fired,
advanced, retry-pending, indeterminate, missed, and race counts. `print_summary`
provides the existing JSON summary for command-line hosts. Neither registry entry
starts a timer or background daemon; the embedding host chooses when to call it.
