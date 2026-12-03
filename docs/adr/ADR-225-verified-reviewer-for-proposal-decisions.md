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
(`crates/khive-runtime/src/pack/dispatch.rs`). A token is marked verified only by `dispatch_with_authority` with
`actor_verified` true, and its only such caller is `dispatch_as` (`dispatch.rs`, line 1431); ordinary dispatch passes
`false` (line 717). The scheduled-request replay in `khive-mcp` (`dispatch_request_replay_as`) passes its creator as
an ordinary `RequestIdentity`, so its token is not verified either. So only an embedding host that calls
`dispatch_as` can satisfy the setting. The stdio and daemon transports cannot, and on a daemon started with the
setting on every proposal and every
decision that changes a proposal's status is refused.

## Decision

1. **A setting, off by default.** `RuntimeConfig` gains `review_requires_verified_actor: bool`, default `false`, read
   from the key `review_requires_verified_actor` of a new closed `[kg]` table in the configuration file; any other key
   in `[kg]` is refused. The daemon configuration identity gains a segment for it, empty when the value is `false`, so
   a daemon started with one value is not reused by a caller that expects the other. With the setting off, behaviour
   is unchanged.
2. **With it on, a proposal comes from a verified actor.** `propose` refuses a caller whose `verified_actor()` is
   `None` with `permission_denied`, naming the setting.

   Whatever the setting, a call whose `verified_actor()` is `Some` stores that id as the proposer, reviewer or
   withdrawer, and the `*_verified` value it writes (Decisions 3 and 7) is true exactly for such a call. A verified
   call cannot carry a second, attributed name: `verified_actor()` reads the same actor field as `token.actor()`
   (`crates/khive-runtime/src/config.rs`, line 288), and `dispatch_as` sets that field from its `VerifiedActor`
   argument and ignores any `actor` key in the parameters (the runtime test
   `dispatch_as_ignores_actor_key_in_params`). So a true value always sits beside the verified id it describes, and
   Decision 8 can rely on the value alone.
3. **The proposal records whether its proposer was verified.** `ProposalCreatedPayload` gains
   `proposer_verified: bool`, written on every proposal with the setting on or off. The open-proposal projection
   (`proposals_open`) gains the column `proposer_verified INTEGER NOT NULL DEFAULT 0`, written when the row is
   inserted. The insert computes it from the call's own token, never from a value the caller supplies: `1` only when
   `verified_actor()` is `Some` and equals the stored proposer. This holds for the public `on_proposal_created` as well
   as for `propose`. A stored event without the field reads as `false`, and a row written before the column existed
   carries `0`. The event's `proposer_verified` is a record for readers of the log, and no check reads it.
   `on_proposal_created` takes no payload, so a caller that writes its own `proposal_created` event can store a value
   there that the column does not share; every check in this record reads the column.
4. **With it on, every decision that changes a proposal needs a verified actor.** `review` with decision `approve`,
   `reject` or `request_changes`, and `withdraw`, refuse a caller whose `verified_actor()` is `None` with
   `permission_denied`, naming the setting and the decision, before any event is written. The recorded reviewer or
   withdrawer is the verified id. `withdraw` also requires that verified id to equal the stored proposer: the rule
   that holds today, compared on the verified id instead of the attributed one. A `comment` is still accepted from an
   unverified caller; it changes no status.
5. **With it on, only a verified proposal can be approved.** An `approve` of a proposal whose `proposer_verified` is
   `false` is refused with `permission_denied`, naming the setting, before any event is written, whoever the reviewer
   is. `reject` and `request_changes` of such a proposal stay allowed to a verified reviewer, and `withdraw` stays
   allowed to its proposer under the rule in Decision 4. So a proposal made before the setting was turned on can
   still be cleared: an `open` one by a verified reviewer's `reject`, and an `open` or `approved` one by its proposer's
   `withdraw`. No other actor can withdraw it. For a row whose `proposer_verified` is `0` the stored proposer is an
   attributed name, and `withdraw` matches the caller's verified id against that name alone. The comparison is of
   strings: verified ids and attributed names share one space, so it rests on the deployment issuing verified ids
   that its unverified callers did not write as attribution, and nothing in the store checks that. The most such a
   match allows is a `withdraw`, which stops a proposal and writes nothing to the graph. Each of these is a
   decision under Decision 4, so it needs a transport that supplies verified actors, as every decision does while
   the setting is on. An `approved` row whose proposer never calls as a verified actor stays `approved`, and under
   Decision 8 it is never applied while the setting is on.
6. **Self-approval compares verified identities, with no exemption.** With the setting on, an `approve` whose verified
   reviewer equals the stored proposer is refused, `local` included. With it off, today's check and its `local`
   exemption stand.
7. **The event says whether the reviewer was verified.** `ProposalReviewedPayload` gains `reviewer_verified: bool` on
   every review, with the setting on or off, so a reader of the log can tell an authenticated decision from an
   attributed one. A stored event without the field reads as `false`. The projection gains the column
   `approval_verified INTEGER NOT NULL DEFAULT 0`. Each statement that moves a proposal to `approved` on a review
   (`proposals_update_pending_review_status`, and `proposals_update_review_status` behind the public
   `on_proposal_reviewed`) writes it in the same statement, computed from the call's own token: `1` only when
   `verified_actor()` is `Some` and equals the payload's reviewer, `0` otherwise. The payload's `reviewer_verified`
   is not trusted. `reviewed_and_emit` and `on_proposal_reviewed` are public and take a payload the caller builds, so
   each refuses with `invalid_input`, before anything is written, a payload whose `reviewer_verified` differs from
   the value its token gives. On those two calls the recorded reviewer is the payload's, which the caller writes;
   the token decides only whether that reviewer counts as verified. A row approved before the column existed carries
   `0`. Both values, here and in Decision 3, are checked once, against the token of the call that writes them. Nothing
   re-verifies a stored value, and a replay of the log reads each event's value as it was written.
8. **With it on, apply needs both values true, in the process that applies.** The apply worker reads
   `proposer_verified` and `approval_verified` with the row it already reads (`proposals_read_projection`). With the
   setting on, a row whose status is `approved` and whose `proposer_verified` or `approval_verified` is `0` is not
   applied: before the pre-apply claim the worker writes a `ProposalApplied` event with result `Failed` and an error
   naming the setting, as it does today for a
   changeset it refuses before commit, so the status stays `approved` and nothing is written to the graph. With the
   setting off, apply is unchanged. The setting is read by the process that applies, so this guarantee covers applies
   made by a process with the setting on, and no other: a process with it off that opens the same store approves and
   applies as it does today (see Consequences). With the setting on, Decisions 4 and 5 make every new approval
   through `review` carry both values true. They do not govern a direct call of the public `reviewed_and_emit` or
   `on_proposal_reviewed`: such a call by a token that is not verified as the payload's reviewer still moves the row
   to `approved`, with `approval_verified` `0` under Decision 7, and this check refuses that row. Otherwise the check
   refuses only rows approved before the setting was turned on, by a process with the setting off, or before the
   columns existed. At the grounding commit such a row can still be
   `approved` after the switch: the only production call to `maybe_apply_with_report` is inside the approving
   `review` (`crates/khive-pack-kg/src/handlers/proposal.rs`, line
   465), and an apply that fails leaves the row `approved` (the pre-commit refusals in
   `crates/khive-pack-kg/src/apply_worker/worker.rs`, lines 175 to 233, and the return from `applying` at line 297).
   No production code applies that row again today, because `review` refuses a proposal that is already `approved`
   (`proposal.rs`, line 389). The check keeps the rule true for any later caller of the worker, without depending on
   that. The writers of `approved` at the grounding commit, from a search of `crates/*/sql` and `crates/*/src` for the
   status and for `EventKind::ProposalReviewed`: the two review statements named in Decision 7; `handle_review`
   (`proposal.rs`, line 435), the only production code that builds a `proposal_reviewed` event and the only production
   caller of either statement; `on_proposal_reviewed` (`crates/khive-pack-kg/src/projection_worker/mod.rs`, line 79),
   public and called only from tests; `proposals_revert_to_approved`, which returns a row from `applying` after a
   failed apply and leaves both columns as they were; and the namespace move (`crates/khive-db/src/namespace_move.rs`),
   which rewrites only the `namespace` column. None of them can raise either column to `1` without a verified
   decision, because Decisions 3 and 7 compute both values from the call's token.

## Consequences

- A deployment whose transport supplies no verified actors leaves the setting off; at this commit that is every
  transport this repository ships. Turning it on there refuses every proposal and every decision that changes a
  proposal's status, and each refusal names the setting; a `comment` is still accepted.
- Turning the setting on does not change the status of a proposal already `approved`, and such a proposal does not
  apply while the setting is on unless both of its values are true. Such a row whose apply did not complete, if it
  was approved through ordinary dispatch or written before the columns existed, is refused at apply and stays
  `approved`; its proposer can withdraw
  it, as a verified actor, through a transport that supplies verified actors. An `open` proposal made before the
  setting was turned on cannot be approved afterwards; it can be rejected, sent back with `request_changes`, or
  withdrawn by its proposer.
- The setting is per process, and a namespace cannot opt in alone. The daemon identity segment (Decision 1) stops a
  caller from reusing a daemon started with the other value, but nothing stops a second process with the setting off
  from opening the same store, and that process approves and applies unverified decisions as today. This record
  adds no marker in the store. A deployment that turns the setting on runs every process that opens the store with
  it on; until it does, the guarantee in Decision 8 holds only for the processes that have it.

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
8. Approved before the switch. With the setting off, a proposal by `agent:a` that creates one entity is approved by
   `agent:b` through ordinary dispatch with `max_new_entries` 0, so its apply is refused before commit and it stays
   `approved`. With the setting on, the apply worker is called on it directly with no cap (`max_new_entries` `None`,
   here and in every direct call of this arm): it writes a `ProposalApplied` event
   with result `Failed` naming `review_requires_verified_actor`, the status stays `approved`, and the entity does not
   exist. A second proposal by verified `gateway:a`, approved through `dispatch_as` by verified `gateway:b` with the
   setting off and left `approved` the same way, is applied when the worker is called with the setting on. A row
   inserted with the two columns at their defaults is refused like the first. Control: remove the check from the
   worker; the first arm applies the entity and goes red.
9. Withdraw. With the setting on, a `withdraw` through `dispatch_as` by verified `gateway:b` of a proposal whose stored
   proposer is `agent:a` is refused, and the proposal keeps its status. A `withdraw` through `dispatch_as` by verified
   `agent:a` of the `approved` row from arm 8 moves it to `withdrawn`. Control: drop the comparison with the stored
   proposer; the `gateway:b` withdraw then succeeds, and the arm goes red.
10. Verified call with another name, setting off. Through `dispatch_as` by verified `gateway:a`, with an `actor` key
    of `agent:x` in the parameters, a `propose` stores proposer `gateway:a` with `proposer_verified: true`. A review of
    it through `dispatch_as` by verified `gateway:b`, with `actor` `agent:y` in the parameters, records reviewer
    `gateway:b` with `reviewer_verified: true`, and the row's `approval_verified` is `1`. Neither `agent:x` nor
    `agent:y` appears in the events or the row. Control: store the parameters' `actor` in place of the token's; the
    arm goes red.
11. Caller-built payload. Through the public `on_proposal_reviewed` with an unverified token, an `approve` payload
    whose `reviewer_verified` is `true` is refused with `invalid_input`, and the row keeps its status and an
    `approval_verified` of `0`; `reviewed_and_emit` refuses it the same way. With a token verified as the payload's
    reviewer, the same payload is accepted and the row reads `1`. Control: copy the payload's value into the column;
    the first call is accepted and the arm goes red. With the setting on, take a proposal by verified `gateway:a` that
    creates one entity, as in arm 8. An `approve` payload for it whose `reviewer_verified` is `false`, sent through the
    public `on_proposal_reviewed` with an unverified token, is accepted, and the row moves to `approved` with
    `approval_verified` `0`. The apply worker, called on it directly with no cap, writes a `ProposalApplied` event with
    result `Failed` naming `review_requires_verified_actor`; the status stays `approved` and the entity does not exist.
    Control: remove the check from the worker; this part applies the entity and goes red.
