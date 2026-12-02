# ADR-225: Verified Reviewer for Proposal Decisions

- **Status:** Proposed
- **Date:** 2026-12-02
- **Grounding commit:** `63d65db3ef4f9628f5f1f25888932b74b4a99b4e`
- **Relates to:** [ADR-127](ADR-127-authenticated-actor-and-grant-primitive.md) (the authenticated actor)

It does not change the status of any other record.

## Context and scope

`review` takes its reviewer from `token.actor().id` (`handle_review`, `crates/khive-pack-kg/src/handlers/proposal.rs`).
On ordinary dispatch that is the request's attribution, which the caller supplies. Only
`VerbRegistry::dispatch_as` with a `VerifiedActor` marks the token verified, and `NamespaceToken::verified_actor()`
(`crates/khive-runtime/src/config.rs`) answers only then. A review writes its reviewer into the `proposal_reviewed`
event and moves the proposal's status, and the apply worker applies a proposal whose status is `approved` and whose
reject count is zero (`crates/khive-pack-kg/src/apply_worker/worker.rs`, `maybe_apply_with_report`). So on a
deployment whose transport authenticates its callers, an approval still counts from any name a caller writes into
attribution. The self-approval check compares that same name with the proposer, which `propose` also takes from
attribution, and it exempts `local`, so the anonymous actor approves its own proposals. `withdraw` takes its actor the
same way.

`comm.quiet` already gates on the verified actor: when `quiet_operator` is set, it refuses any caller whose
`verified_actor()` is not that operator (`crates/khive-pack-comm/src/handlers/quiet.rs`). This record applies the same
kind of rule to proposal decisions.

Scope: `propose`, `review` and `withdraw` in the kg pack. This record adds no authenticating transport. A deployment
turns the setting on when its transport already supplies verified actors. At this commit no transport in this
repository calls `dispatch_as`; outside tests its only occurrence is its definition
(`crates/khive-runtime/src/pack/dispatch.rs`). So only an embedding host that calls `dispatch_as` can satisfy the
setting. The stdio and daemon transports cannot, and on a daemon started with the setting on every proposal and every
decision is refused.

## Decision

1. **A setting, off by default.** `RuntimeConfig` gains `review_requires_verified_actor: bool`, default `false`, read
   from the key `review_requires_verified_actor` of a new closed `[kg]` table in the configuration file; any other key
   in `[kg]` is refused. The daemon configuration identity gains a segment for it, empty when the value is `false`, so
   a daemon started with one value is not reused by a caller that expects the other. With the setting off, behaviour
   is unchanged.
2. **With it on, a proposal comes from a verified actor.** `propose` refuses a caller whose `verified_actor()` is
   `None` with `permission_denied`, naming the setting. The stored proposer is the verified id.
3. **The proposal records whether its proposer was verified.** `ProposalCreatedPayload` gains
   `proposer_verified: bool`, written on every proposal with the setting on or off, and the open-proposal projection
   that `review` reads keeps it beside the proposer. A stored event or projection row without it reads as `false`.
4. **With it on, every decision that changes a proposal needs a verified actor.** `review` with decision `approve`,
   `reject` or `request_changes`, and `withdraw`, refuse a caller whose `verified_actor()` is `None` with
   `permission_denied`, naming the setting and the decision, before any event is written. The recorded reviewer or
   withdrawer is the verified id. A `comment` is still accepted from an unverified caller; it changes no status.
5. **With it on, only a verified proposal can be approved.** An `approve` of a proposal whose `proposer_verified` is
   `false` is refused with `permission_denied`, naming the setting, before any event is written, whoever the reviewer
   is. `reject` and `request_changes` of such a proposal stay allowed to a verified reviewer, and `withdraw` stays
   allowed to a verified actor whose id is the stored proposer, so an operator can clear proposals made before the
   setting was turned on.
6. **Self-approval compares verified identities, with no exemption.** With the setting on, an `approve` whose verified
   reviewer equals the stored proposer is refused, `local` included. With it off, today's check and its `local`
   exemption stand.
7. **The event says whether the reviewer was verified.** `ProposalReviewedPayload` gains `reviewer_verified: bool` on
   every review, with the setting on or off, so a reader of the log can tell an authenticated decision from an
   attributed one. A stored event without the field reads as `false`.
8. **Apply is unchanged.** The apply worker still applies on status `approved` with no rejection. With the setting
   on, a proposal reaches that status only through a verified approval of a verified proposal, so no second check is
   added there. At the grounding commit a review is the only way into `approved`: the only production writer of a
   `proposal_reviewed` event is `handle_review` (`crates/khive-pack-kg/src/handlers/proposal.rs`, line 435), whose
   new status comes from `review_decision_effect` (`crates/khive-pack-kg/src/projection_worker/mod.rs`, line 31, which
   maps `approve` to `approved`), and `maybe_apply_with_report` (`crates/khive-pack-kg/src/apply_worker/worker.rs`,
   line 171) applies only a row whose status is `approved` with no rejection. The worker's one other write of
   `approved` returns a row it had moved from `approved` to `applying` when that apply fails.

## Consequences

- A deployment whose transport supplies no verified actors leaves the setting off; at this commit that is every
  transport this repository ships. Turning it on there refuses every proposal and every decision, and each refusal
  names the setting.
- Turning the setting on does not re-judge a proposal already `approved`. An `open` proposal made before it was turned
  on cannot be approved afterwards; it can be rejected, sent back with `request_changes`, or withdrawn by its proposer.
- The setting is per deployment. A namespace cannot opt in alone.

## Acceptance

Each arm names its must-fail control, stated before the run.

1. Off. An `approve` through ordinary dispatch with attribution `agent:a` on a proposal by `agent:b` moves it to
   `approved`, as today, and its event carries `reviewer_verified: false`; the proposal's `proposal_created` event
   carries `proposer_verified: false`; `local` approving its own proposal still succeeds. Control: none needed beyond
   the existing proposal tests, which pass unchanged.
2. On, unverified. The same `approve` through ordinary dispatch is refused with `permission_denied` naming
   `review_requires_verified_actor`; the proposal stays `open`, and no `proposal_reviewed` event is written. `reject`,
   `request_changes`, `withdraw` and `propose` are refused the same way. A `comment` is accepted and changes no
   status. Control: read `token.actor().id` in place of `verified_actor()`; the `approve` arm goes red.
3. On, verified. Through `dispatch_as` with verified `gateway:b`, an `approve` of a proposal made through `dispatch_as`
   by verified `gateway:a` moves it to `approved`; the proposal carries `proposer_verified: true`, the event records
   reviewer `gateway:b` with `reviewer_verified: true`, and the apply worker applies the proposal.
4. Unverified proposer. A proposal by `agent:a` made with the setting off is reviewed with the setting on. An `approve`
   through `dispatch_as` by verified `gateway:b` is refused with `permission_denied` naming the setting, the proposal
   stays `open`, and no `proposal_reviewed` event is written. A `request_changes` by verified `gateway:b` on a second
   such proposal is accepted, and a `reject` by verified `gateway:b` on a third moves it to `rejected`. Control: skip
   the `proposer_verified` check; the `approve` arm goes red.
5. Self-approval. With the setting on, an `approve` through `dispatch_as` by the verified proposer is refused, and so is
   verified `local` approving a proposal proposed by verified `local`. Control: keep the `local` exemption; the second
   arm goes red.
6. Configuration. `[kg] review_requires_verified_actor = true` parses and sets the field; another key in `[kg]` is
   refused; two configurations that differ only in this key have different daemon identities, and the key absent or
   `false` leaves the identity unchanged. Control: drop the identity segment; the identity arm goes red.
7. Replay. A stored `proposal_reviewed` event without `reviewer_verified` reads as `false`, and a stored
   `proposal_created` event without `proposer_verified` reads as `false`.
