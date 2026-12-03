---
description: Manage work with the GTD pack — capture tasks, process and triage the inbox, plan the week's commitments, review and unblock waiting work, and advance the queue through its lifecycle. Use whenever you create a task, check what to do next, process inbox items, do a weekly planning pass, or complete and cancel work.
---

# Manage work over GTD

khive GTD has nine verbs: `gtd.assign`, `gtd.next`, `gtd.tasks`, `gtd.transition`,
`gtd.complete`, `gtd.revisit`, the read-only `gtd.census` and `gtd.counts`, and explicit
`gtd.repair`.
Per-verb param detail is one call away: `request(ops="gtd.assign(help=true)")`.

Use `gtd.repair` only for explicit historical task corrections after inspecting exact
source values with `gtd.census(include_candidates=true)`. It previews by default;
`apply=true` writes each accepted row with a mandatory audit record. It does not
infer timestamp units or replace ordinary lifecycle transitions. See the
[repair contract](https://github.com/ohdearquant/khive/blob/main/crates/khive-pack-gtd/docs/api/task-repair.md).

Waiting and someday tasks can carry a revisit date. Set it on assignment or transition,
edit it in place with `gtd.revisit`, and find elapsed dates with `gtd.tasks(revisit_due=true)`.
The task stays parked until you act.

## The pattern

### 1. Capture: always set assignee at creation

```
request(ops="gtd.assign(title=\"write release notes\", priority=\"p1\", assignee=\"agent:docs\")")
```

Multiple agents write into the same namespace. Without `assignee`, a task is invisible to
`gtd.next` scoped queries and appears as noise to everyone else. Set it on every `gtd.assign`.
Default status is `inbox`, default priority is `p2`. Batch captures with the parallel DSL:

```
request(ops="[
  gtd.assign(title=\"reply to maintainer\", priority=\"p1\", assignee=\"agent:docs\"),
  gtd.assign(title=\"file quarterly report\", priority=\"p0\", due=\"2026-04-15\", assignee=\"agent:docs\")
]")
```

### 2. Process: clear the inbox before looking at next

```
request(ops="gtd.tasks(status=\"inbox\", assignee=\"agent:docs\", limit=25)")
```

Read each page as either a bare array or an object's `tasks` array.
`has_more: true` means repeat the same filters with `offset` increased by
the number of returned tasks. Collect all pages before changing statuses;
otherwise removing items from the filtered queue can shift later offsets.
Separate calls are not one snapshot, so concurrent changes can still move
page boundaries. A clamp or excluded-status object without `has_more`
is exhausted. A short-page loop must accept both shapes and compare against
the effective limit (1–200), not the requested limit.

For each inbox item, decide: `next` (committed, actionable), `active` (starting now),
`waiting` (blocked, name the blocker), `someday` (no commitment), `done` (already complete),
or `cancelled`. Batch the decisions once you have read the whole list:

```
request(ops="[
  gtd.transition(id=\"<id1>\", status=\"next\", note=\"clear next action\"),
  gtd.transition(id=\"<id2>\", status=\"waiting\", note=\"blocked on API review from Alex\"),
  gtd.transition(id=\"<id3>\", status=\"cancelled\", note=\"requirement dropped\"),
  gtd.transition(id=\"<id4>\", status=\"done\", note=\"already shipped last week\")
]")
```

`gtd.complete` accepts every non-terminal state because the lifecycle table permits each one
to move directly to `done` or `cancelled`. Use `gtd.transition` when the lifecycle move itself
needs a note or when moving among non-terminal states.

### 3. Surface actionable work

```
request(ops="gtd.next(assignee=\"agent:docs\", limit=20)")
```

`gtd.next` returns only ready `next` and `active` tasks by default, sorted by priority then
recency. Pass `include_blocked=true` to include blocked or structurally broken candidates
after ready work. Query results carry `dependency_state`, `actionable`, and `blocked_by`
diagnostics. If it is empty, the inbox has unprocessed items or everything is parked. Use
`gtd.tasks` for broader filtering:

```
request(ops="[
  gtd.tasks(status=\"active\", assignee=\"agent:docs\"),
  gtd.tasks(status=\"waiting\", assignee=\"agent:docs\")
]")
```

`gtd.next` is a bounded selection: it truncates at its effective limit
without `has_more`. A full result does not establish the queue's depth.
Follow `gtd.tasks` continuation when reviewing an entire status list.

### 4. Advance: transition as reality changes

Promote to active when you start real work:

```
request(ops="gtd.transition(id=\"<id>\", status=\"active\")")
```

Park a task when it is blocked:

```
request(ops="gtd.transition(id=\"<id>\", status=\"waiting\", note=\"blocked on benchmark data\")")
```

Unblock by transitioning back:

```
request(ops="gtd.transition(id=\"<id>\", status=\"next\", note=\"unblocked: Alex approved spec\")")
```

### 5. Complete with evidence, not narrative

```
request(ops="gtd.complete(id=\"<id>\", result=\"PR #198 merged, smoke tests green\")")
```

`gtd.complete` stamps `completed_at` and validates the terminal transition. Pass a PR number,
test output, or one concrete sentence as `result`. `done` and `cancelled` are terminal: no
further transitions. Reopened work means a new `gtd.assign`, not a reopen. Check
`audit_persisted` on the result: `false` means the task committed but the best-effort lifecycle
audit append must be reconciled.

### 6. Weekly planning pass

Read the first pages in one batch (active/next/waiting/someday), then follow
each list's continuation before making decisions in a second pass. These
reads are not a shared snapshot. For active: park or finish anything that has not moved in days. For next: keep
only what you will touch this week, defer the rest to someday. For someday: promote real
commitments, cancel what you would not pull forward. End by checking that `gtd.next` is small
enough to scan and concrete enough to act on.

## Anti-patterns

- **Omitting `assignee` at creation.** Unowned tasks are invisible to scoped queries and
  pollute every other agent's `gtd.next`.
- **Inflating priority.** p0 means today. Most work is p1 or p2. Overuse of p0 collapses the
  signal.
- **Completing without evidence.** `result="done"` tells no one anything. Include a PR, output
  snippet, or one concrete sentence.
- **Leaving stale active tasks.** `active` means in flight now. Work that has not moved in
  days belongs in `waiting`, `next`, `someday`, or `done`.
- **Planning on an unprocessed inbox.** Process first. Mixing captured noise with commitments
  produces a plan no one trusts.
- **Reading `gtd.tasks(status="inbox")` as the working queue.** The inbox is a capture bucket.
  Run the process step before treating any list as a plan.
