# khive-pack-schedule

The schedule pack for khive — time-triggered intent storage (`remind`,
`schedule`, `agenda`, `cancel`) over a dedicated `scheduled_event` note kind.

## Verbs

| Verb                | What it does                                                            |
| ------------------- | ----------------------------------------------------------------------- |
| `schedule.remind`   | Deliver a time-triggered reminder to your inbox                         |
| `schedule.schedule` | Schedule a future verb dispatch (a DSL string, validated at write time) |
| `schedule.agenda`   | List upcoming events; MCP also reports process-local ticker liveness    |
| `schedule.cancel`   | Cancel a scheduled event                                                |

`at` is an RFC 3339 timestamp; `repeat` accepts `daily` / `weekly` / `monthly`, an
interval from the previous trigger as `every:<N><s|m|h|d>` (for example `every:15m`),
or a five-field cron expression evaluated in UTC (for example `0 9 * * 1`). Creation
and the pending-events executor share one parser (`repeat.rs`), so anything else is
rejected at creation and accepted recurrence never degrades silently to one-shot
delivery. A recurrence fires no sooner than the daemon's next drain pass.

## Embedded hosts

Hosts can fire their schedules through their own admitted `VerbRegistry` using
`pending_events::run_pending_events_on_registry`. Claims and receipts use the
schedule runtime; actions and reminder failure audits use the host registry.
See [the drain API](docs/api/pending-events.md) for identity, gate, recurrence,
and existing-executor adapter behavior.

## Semantics

This pack creates and queries `scheduled_event` notes; the daemon or pending-event
runner evaluates their triggers. At fire time, `schedule.remind` delivers its
content to the creating actor's inbox through the same dual-write path as
`comm.send`. Use `schedule.schedule(action="comm.send(...)")` when the recipient
is a different actor. Both creation verbs mirror `created_by_actor` for display and
write an immutable, target-bound creator-provenance event before activating the note.
Generic actions replay under the actor derived from that event for gate checks, audit
attribution, and writes. Existing `scheduled_event` notes are schedule-managed: generic
KG `update` and note `merge` reject them, preventing payload, trigger, cadence, or lifecycle
rewrites from reusing the immutable actor binding. Replay cannot invoke internal
subhandlers. A legacy generic row without provenance fails
closed instead of being dispatched. `schedule.schedule`'s
`action` parameter
is a full verb-dispatch string (e.g.
`"schedule.remind(content=\"hello\", at=\"2099-06-01T09:00:00Z\")"`) that must
satisfy a stricter _replayable_ contract, validated at write time (issue
\#461): a single call (no chains, no `$prev` references) against an
exactly-registered, pack-prefixed verb name, with only literal argument
values and every one of that verb's own required arguments present. This is
stricter than plain `khive_request::parse_request`-level parseability — the
inner call must itself be independently valid, because `kkernel`'s
pending-events runner re-parses and re-dispatches the stored string
unmodified at trigger time. An `action` that fails any of these checks is
rejected before the event is stored, not at trigger time. Reading pending
events and dispatching at `trigger_at` is the execution environment's
responsibility (the ADR-119-supervised daemon component or an external cron / cloud
scheduler invoking the pending-event runner).

The runner records deterministic occurrence identity, a fresh invocation identity,
and a renewable lease before dispatch. Failed one-shots remain pending for recovery;
expired invocations without a durable outcome become indeterminate and are not replayed
automatically. See ADR-106 Amendment F for the receipt and crash-recovery contract.

On the MCP surface, the host decorates `schedule.agenda` with
`ticker.last_tick_at`. It is null until the current server process observes a daemon tick
and then advances on every tick, including empty agendas. The value is process-local and
never stored with schedule intent, so restarting the server resets it instead of exposing
a predecessor's heartbeat as current liveness. Direct `SchedulePack` registry dispatch has
no host loop to report and therefore returns the pack-only `{events, count, next}` result.

`schedule.agenda` applies inclusive RFC 3339 `from` and `to` bounds and orders pending
events by UTC trigger instant, stored timestamp text, then UUID. To continue past a full page, pass both
`after` and `after_id` from the returned `next` object, retaining the same time window.
Preserve the returned `after` text verbatim. The continuation excludes that exact
`(instant, stored timestamp text, UUID)` tuple and every earlier tuple,
so events sharing one trigger instant can span any number of pages. Missing half of
the pair, an invalid timestamp or an invalid UUID is refused.

Every nonempty page returns `next={after, after_id}` for its last event. This is a
position, not a promise that another row exists. Continue until an empty page returns
`next=null`. Calls without continuation keep their existing rows and ordering. Paging
does not pin a snapshot; concurrently created, fired or cancelled events can change
later pages.

Default Agent JSON preserves the continuation's original timestamp text and full
UUID, and keeps the empty-page completion fields. Event metadata keeps its usual
presentation.

To inspect scheduled events by state and creator, use the KG `list` verb:

```text
list(kind="scheduled_event", status="missed", created_by_actor="lambda:owner", updated_after="2026-09-01T00:00:00Z", after="")
```

Both filters apply before pagination and combine with existing note filters. Round-trip
`next_after` with the same filters until it is null. `status` accepts `provisioning`,
`pending`, `firing`, `fired`, `cancelled`, `missed`, or `failed`. Creator matching is exact
and case-sensitive; it accepts any non-blank display value, including another actor's,
without treating it as verified provenance or changing namespace visibility. There is
no implicit self-filter or wildcard. Omitted/null filters impose no constraint.

These parameters require `kind="scheduled_event"` or
`kind="note", note_kind="scheduled_event"`; other kinds reject them, apart from the
existing proposal `status` filter. Ordinary lists use visible namespaces; `key_prefix`
lists retain their primary-namespace scope. `created_after` and `updated_after` filter
row timestamps, not `missed_at`. Repeating missed occurrences rearm as `pending`, so
`status="missed"` selects terminal missed rows rather than all historical misses.

## Usage

`SchedulePack` requires only the `kg` pack (`REQUIRES = ["kg"]`) for the notes
substrate. `schedule.remind` additionally requires the `comm.send` delivery
capability at creation time; without it, the call fails before any
`scheduled_event` note is persisted. Include `CommPack` when creating reminders:

```rust
use khive_pack_kg::KgPack;
use khive_pack_comm::CommPack;
use khive_pack_schedule::SchedulePack;
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use serde_json::json;

let runtime = KhiveRuntime::new(RuntimeConfig::default())?;

let mut builder = VerbRegistryBuilder::new();
builder.register(KgPack::new(runtime.clone()));
builder.register(CommPack::new(runtime.clone()));
builder.register(SchedulePack::new(runtime));
let registry = builder.build()?;

registry
    .dispatch(
        "schedule.remind",
        json!({"content": "Ship the 0.4.0 release", "at": "2026-07-05T09:00:00Z"}),
    )
    .await?;
```

Over MCP: `request(ops="schedule.remind(content=\"Ship the 0.4.0 release\", at=\"2026-07-05T09:00:00Z\")")`.

## Where this sits

`khive-pack-schedule` sits alongside `khive-pack-gtd`, `khive-pack-memory`,
and `khive-pack-comm` in the pack layer, depending on `khive-pack-kg` for the
note substrate and on `khive-request` to validate `schedule.schedule`'s
DSL payload, registering into `khive-runtime`'s `VerbRegistry`, consumed by
`khive-mcp`. The pack can load without `khive-pack-comm`; only
`schedule.remind` requires a registered `comm.send` delivery verb. Governing ADR:
[ADR-040](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-040-communication-and-schedule-packs.md) (communication and schedule packs),
built on [ADR-017](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-017-pack-standard.md) (pack standard).

## License

Apache-2.0.
