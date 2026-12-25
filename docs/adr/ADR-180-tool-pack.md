# ADR-180: Tool Pack: Capability Registry, Ontological Discovery and Use Policy

- **Status**: Accepted (2026-09-09, implemented by the tool pack)
- **Date**: 2026-09-08
- **Extends**: [ADR-002](ADR-002-edge-ontology.md) (edge ontology; the registry reuses `project`,
  `concept` and the `implements` edge),
  [ADR-023](ADR-023-declarative-pack-format.md) (pack verb surface, visibility and composition, the file keeping its original name; the handlers below
  are declared there and are wire surfaces)
- **Relates to**: [ADR-007](ADR-007-namespace.md) (registry, policy and grants are namespace scoped),
  [ADR-096](ADR-096-warm-daemon-per-request-identity.md) (per-request identity: the actor a
  decision is evaluated for), the knowledge pack
  (`knowledge.suggest` is the shape agents already call; this record gives tools the same shape)

## Context

An agent runtime that sits on khive has no way to ask the store what it may call. Tool discovery in
today's harnesses is per session and flat: a list of names with schemas, no provenance, no
side-effect class, no policy, and nothing that survives the session. Approval is a prompt to a human
in the loop, answered once and forgotten. Skills, plugins, MCP tools and khive's own verbs are four
lists in four formats.

The knowledge pack already solves the retrieval half for documents: a caller describes a need and
gets ranked, composable hits. Tools differ from documents in three ways that justify a pack rather
than a document type: a tool carries a callable contract, a tool call has a side-effect class that
policy keys on, and tools are best found through what they do (a capability) rather than what they
are called.

## Decision

One pack, `tool`, riding on the kg pack. Nothing new in the entity taxonomy.

**Registry.** A registered object is a `project` entity of `entity_type` `tool`, `skill`, `plugin`
or `verb`, tagged `tool-registry` and its kind, with properties `schema` (the callable contract),
`source` (`mcp:<server>`, `khive:<pack>`, `skills:<dir>`), `side_effect` (`read`, `write`, `egress`,
`irreversible`), `trust` (`first_party`, `marketplace`, `external`) and `registered_at`. A
capability is a `concept` entity of `entity_type` `capability`, tagged `tool-capability`, and a
registered object points at each capability it implements with an `implements` edge. Names are
unique per namespace; re-registering an existing name returns the existing object and links any
new capabilities without changing its properties. `tool.register(name, kind, description, schema, source, side_effect, trust, capabilities, tags)` creates the object; `kind` defaults to `tool`, `side_effect` to `write` and `trust` to `external`.

[Amendment 10](#amendment-10-2026-11-14-correcting-an-existing-registration) qualifies
the existing-name behavior of `tool.register`; `tool.ingest` keeps the original behavior.

**Discovery.** `tool.suggest(query, limit, kind, actor)` runs two arms and merges them: hybrid
search over the registry, and hybrid search over capability concepts expanded through their
`implements` edges to the objects that implement them, scored at nine tenths of the concept hit.
Every hit carries `via` (the capabilities it was reached through) and the caller's `decision`
(below), so the answer is at once "what exists" and "what I may call". `tool.describe(tool)` and
`tool.list(kind, limit, offset)` read the registry; `tool.ingest(source, ...)` bulk registers
khive's own loaded verbs (source `khive`, one capability per pack, side effect `read` for
assertive verbs and `write` otherwise) or an MCP `tools/list` payload (source `mcp`, `server`,
`tools`).

**Policy.** `tool.policy(actor, tool, decision, note)` stores a rule; `actor` and `tool` are exact
labels, trailing-`*` prefixes or `*`. `tool.check(tool, actor)` resolves in this order: an active
grant for that actor and tool name gives `allow`; else the most specific matching policy wins,
ties broken `deny` over `ask` over `allow`; else the default is `allow` for `side_effect` `read`
and `ask` for everything else, and `ask` for a name that is not registered. The answer names its
source (`grant`, `policy` or `default`) and the row id.

**Approval.** `tool.request(tool, actor, scope, reason, notify)` returns the decision when it is
already `allow` (fast path, no row); otherwise it inserts a request row with status `requested`
and, when `notify` names an actor and the comm pack is loaded, mails that actor through
`comm.send`. `tool.grant(id, expires_in_s, note)` moves `requested` or `denied` to `granted`,
`tool.deny(id, note)` moves `requested` or `granted` to `denied`, `tool.revoke(id, note)` moves
`granted` to `revoked`; any other transition is refused with the current status in the message.
The decider is the calling actor and must differ from the actor that requested the row: a requester granting its own request is refused with the status and the requester named. `tool.requests(status, actor, tool, limit)` and
`tool.policies(actor, limit)` list. Requests and policies live in two pack-owned tables,
`tool_grants` and `tool_policy`, created by the pack's schema plan; when the general grants
primitive lands, the request rows migrate onto it and this record is amended to say so.

The fast path is amended for one kind of row by
[ADR-181 Amendment 13](ADR-181-exec-verb-sandboxed-run.md#amendment-13-2026-10-21-an-outbound-network-declaration-on-exec-registrations)
(proposed, Decision item 7): for a registered row carrying `network`, a request inserts a row
unless the decision is already `allow` from a grant. Every other row keeps the fast path.

## Acceptance

1. `tool.register` of a new name creates one `project` entity with the four properties and the two
   tags; a second call with the same name returns `created: false` and the same id.
2. Registering with `capabilities` creates missing `capability` concepts once and one `implements`
   edge per pair; `tool.describe` lists them.
3. `tool.suggest` for a need phrased in capability words returns an object registered under a
   different name, with the capability in `via`; the same object registered without the capability
   is not returned by that phrasing (mutation control).
4. `tool.check` on an unregistered name returns `ask` from `default`; on a registered `read` tool,
   `allow` from `default`; with a `deny` policy on `*`, `deny` from `policy` with the policy id; with
   a more specific `allow` policy on the exact name, `allow`.
5. `tool.request` on an `ask` tool inserts one `requested` row; `tool.grant` flips it and
   `tool.check` then answers `allow` from `grant` with that id; after `tool.revoke`, `ask` again.
6. A grant with `expires_in_s` in the past is not active: `tool.check` ignores it.
7. `tool.deny` on a `revoked` row is refused with the current status in the message.
8. `tool.ingest(source="khive")` registers every loaded verb of visibility `verb` under
   `khive:<pack>` with one capability per pack, and a second run reports them all as `existing`.
9. `tool.grant` by the actor that requested the row is refused and the row stays `requested`; the same
   row requested by another actor is granted.

## Known rough edges

Re-registration does not update properties; pattern matching is prefix only; the request mail is
best effort and reported in `notified`; capability expansion reads up to fifty implementers per
concept; the grants table is pack-local until the grants primitive exists. These are listed for the
audit pass, not hidden.

The re-registration limitation is addressed by Amendment 10 for `tool.register`.

## Amendment 1 (2026-09-10): a grant resolves on the registry row, not on the name

The Approval section keys a grant on `(actor, tool)` where `tool` is the registered name, and the
`tool_grants` table stores that name as a string. A name is a label whose meaning is supplied by the
registry row it resolves to, so a grant written that way approves whatever that name means at check
time rather than what the decider saw. Issue #2547 closed the nearest path to changing a registered
meaning in place, and #2545 put the resolved registry row on the exec receipt. This
amendment closes the remaining gap on the decision side.

1. **A granted row pins the object it approved.** `tool.grant` records, on the row it flips, the id
   of the registry entity the name resolves to at that moment and a digest over that row's policy
   inputs: `source`, `side_effect`, `trust` and `schema`, canonically serialized. The digest is not
   over the whole entity: name, description, tags, capabilities and `registered_at` are outside it,
   so linking a capability or editing a description does not invalidate a grant. `tool.request` does
   not pin; the request records what was asked for, and only the decision binds.

   Item 1's input set is amended for one property by [ADR-181 Amendment 13](ADR-181-exec-verb-sandboxed-run.md#amendment-13-2026-10-21-an-outbound-network-declaration-on-exec-registrations) (proposed):
   `network` joins the pinned inputs when the row carries the key, and a row without it keeps these
   four inputs byte for byte. [ADR-181 Amendment 14](ADR-181-exec-verb-sandboxed-run.md#amendment-14-2026-10-21-the-executables-bytes-the-macos-build-and-the-resolver-socket-for-networked-runs)
   (proposed) adds `executable_digest` under the same rule, on rows that carry `network`.

2. **`tool.check` resolves an active grant by id.** A `granted` row is active when it has not
   expired, its pinned id equals the id the name resolves to now, and its pinned digest equals the
   digest of that row now. A row failing either comparison is not active and the resolution
   continues to policy and then default, exactly as if no grant existed. The answer's `source` stays
   `grant` only when a grant decided it.

3. **A grant on a name with no registry row is unpinned and ends at first registration.**
   `tool.check` answers `ask` for an unregistered name, so a request and a grant can both be written
   before the name exists. Such a row records a null id and a null digest and is active only while
   the name remains unregistered. The first `tool.register` of that name makes it inactive; it is not
   silently promoted onto the new row, because nobody approved that row.

4. **Why the pin rather than trusting the refusal.** The registry rows are opaque to the generic
   entity verbs today, which makes the pinned digest stable in ordinary operation. That is a property
   of one refusal, not of the grant. The pin states the decision's own assumption, so a later
   relaxation, a restore from a backup, or a second writer inside the owning pack shows up as a grant
   that stops being active rather than as a grant that quietly approves something else.

### Acceptance

10. `tool.grant` on a request for a registered name stores the registry id and a non-null digest;
    `tool.check` then answers `allow` from `grant` with that row id.
11. With the grant active, updating the row's `description` through the owning pack leaves the
    decision `allow` from `grant` (the digest excludes description). Changing `side_effect` makes the
    same check answer from `policy` or `default` instead, and the grant row stays `granted`.
12. A grant written against an unregistered name answers `allow` from `grant`; registering that name
    makes the same check answer `ask`, and a second grant against the now-registered row answers
    `allow` again with the new row id (mutation control: the two grants differ only in the pin).
13. A `granted` row whose pinned id points at a different registered object is inactive: the check
    answers from policy or default, and restoring the correct id on that same row answers `allow`
    from `grant` again.

## Amendment 2 (2026-09-11): the grant digest and the exec receipt canonicalize by the same function

**Status**: Proposed.

Amendment 1 item 1 says the digest covers `source`, `side_effect`, `trust` and `schema`
"canonically serialized", and stops there. That phrase names a property, not a function, and
`schema` is a caller-supplied JSON object whose serialization has more than one defensible form.
The tree already carries four implementations of this property and none is shared. A grep at one ref,
which is a reading and not a census: a recursive key-sorting `canonical` in `khive-mounts`
(`src/catalog.rs`) feeding a `blake3` digest over a four-field tool definition including both
schemas, `pub(crate)` and so unreachable from anywhere else; a recursive canonical writer private to
the moodboard pack, serving checkpoint digests; an exec-side convention stated in prose ("entries
sorted by path, compact JSON") with the bytes assembled by hand at the point of hashing; and a
public `canonical_json` in `khive-vcs` that is specific to archives.

A grant and an exec receipt therefore describe the same registry row through two independent
serializers. If they differ by key order, by whitespace, or by how they render a number that has
more than one representation, the two digests over one unchanged row disagree, and the disagreement
presents as a pin mismatch that cannot be reproduced from the data: the row is intact, the grant is
unexpired, and `tool.check` falls through to policy for a reason nothing in the record explains.

1. **One function, named.** The canonical serialization used by the grant digest is the same
   function the exec receipt uses. It lives in a crate both sides already depend on, is public, and
   states its rules as a contract rather than by example: object keys sorted, no insignificant
   whitespace, and a stated position on non-finite numbers and on duplicate keys, since both are
   reachable from a caller-supplied `schema`.

   The catalog implementation named above is the nearest existing answer and the first thing to
   read: it already digests a four-field definition carrying caller-supplied schemas, order
   insensitively, and its own test pins that property. Promoting it is a real move rather than a
   restatement, because `pub(crate)` is exactly what makes it unreachable from the exec side. A new
   function is written only if promotion cannot serve both callers, and the reason is stated when it
   is. Whether the catalog pin then calls the promoted function is an implementation detail, on the
   one condition that its digest bytes do not move.

2. **Why Amendment 1's acceptance cannot catch this.** Arms 10 through 13 each vary the registry row
   and compare a digest against a digest computed the same way, so they hold whatever the function
   is, including two different functions on the two sides. Every one of them stays green under the
   defect this amendment exists to prevent. That is the reason the constraint needs an arm of its
   own rather than a sentence.

### Acceptance

14. A grant and an exec receipt taken over one registry row agree on the `schema` bytes, compared as
    bytes and not as parsed values. Mutation control, stated before running: pointing either side at
    its own serializer turns this arm red and leaves arms 10 through 13 green, which is the whole
    claim of item 2.
15. Two `schema` objects differing only in key order produce the same digest; two differing in any
    value produce different digests. Both arms named before running, since a serializer that dropped
    the value would satisfy the first alone.
16. A round trip on the shared function: parse, serialize, re-parse, serialize, and require byte
    equality.

## Amendment 3 (2026-09-11): a policy is correctable, and a correction that changes nothing is refused

**Status**: Accepted (2026-09-22), including item 1a.

The Decision says `tool.policy(actor, tool, decision, note)` "stores a rule" and leaves the table's
lifecycle unstated. Implemented, it is append-only with no inverse: every call mints a fresh row,
`tool.revoke` takes a grant id rather than a policy id, and the base `delete` verb does not resolve
a policy id. Two rows for one `(namespace, actor, tool)` triple therefore coexist, and the ranking
in `tool.check` is by specificity then decision, so the correcting row loses to the row it was
written to correct whenever the two are equally specific (#2597).

The cost is that a `deny` is permanent through the served surface. A mistyped actor pattern on a
real verb is unrecoverable without direct database access, which is the thing this pack exists to
stop anyone needing.

The failure worth naming separately is not the ranking, it is the silence: writing the correcting
row returns `ok` and a fresh row id, and the decision does not move. Nothing in that response says
the append had no effect. **A write verb whose success is indistinguishable from a no-op is worse
than a refusal**, because a refusal is information and this is not.

1. **`tool.policy` is an upsert on `(namespace, actor, tool)`.** A triple has at most one live row.
   A second call for the same triple replaces the earlier row's `decision` and `note` and refreshes
   `updated_at`, keeping the row's `id` and its original `created_at`. This is how an operator
   already thinks about a policy table, and it removes the unbounded growth that made the
   resolution behaviour in #2596 worth fixing in the first place.

   The `id` is stable on purpose: `tool.check` names the row it decided from, and an audit that
   re-reads that id later must find the rule that is in force, not a tombstone beside a newer row
   carrying the same meaning.

1a. **Changing a deny names the live row.** When the live decision is `deny` and an upsert
changes it, `tool.policy` requires `replaces=<live row id>`. A missing or mismatched id refuses
and names the live row. Supplying an id that is not the current live row also refuses for other
corrections or an absent triple. The id remains stable across successful corrections; this is
explicit acknowledgment of the rule being changed, not a revision counter. Changing only the
note on a deny does not require `replaces`.

2. **Superseded rows are kept, not overwritten in place.** The replaced `decision`, `note` and the
   actor that wrote them are appended to a `history` array on the row, newest last, each entry
   carrying its own timestamp and author. The table stays a record of what was decided while the
   live row stays single. Nothing in the decision path reads `history`; it exists for the reader
   who asks why a rule says what it says.

3. **`tool.policy_delete(actor, tool)` retires a rule.** Exact labels only, matching the stored
   `actor` and `tool` strings rather than pattern-matching against them, because a delete that
   matched by pattern could retire rules the caller did not name. Deleting a triple with no live
   row refuses and says so rather than reporting success over an empty effect.

   This is a separate verb rather than an overload of the base `delete`, which does not resolve a
   policy id and would have to learn a pack's table to do so.
   Retirement retains the row and its history: `tool.policies` returns `deleted_at` and
   `deleted_by`, while decision lookup excludes retired rows. A later write to the same triple
   creates a new live row rather than erasing the retired record.

4. **Ties still break `deny` over `ask` over `allow`.** Recency is deliberately NOT the tiebreak.
   Choosing `deny` on a tie is right for an _ambiguous_ pair, and the defect this amendment fixes
   is that a correction was never ambiguity: the operator stated a newer intention for the same
   triple, and the surface had no way to express it. Item 1 gives them that way. Reversing the tie
   for the ambiguous case as well would trade a known safe default for one nobody asked for.

   The equal-specificity tiebreak between two _different_ patterns is unchanged and is
   `created_at ASC, id ASC`, so a decision is reproducible from the data (#2596).

5. **A write that changes nothing refuses.** If an upsert would leave the live row's `decision`
   **and** its `note` exactly as they were, the verb refuses with `policy_unchanged`, naming the row
   id and the decision already in force. This is the arm that closes the silent no-op, and it holds
   even after item 1 makes the ordinary correction work, because an operator can still write a rule
   that is already in force and believe they changed something.

   The test is both fields, not the decision alone. A note is how an operator records why a rule
   says what it says, and keying the refusal on the decision would make a note-only correction
   impossible to write without first flipping the decision to something untrue and back. So a
   changed note is a change: the row's `note` is replaced and `updated_at` moves. The superseded
   note joins `history` under item 2 like any other superseded value, carrying the decision that was
   in force beside it, so the record still reads as one sequence rather than two.

Existing append-only triples are consolidated without changing their decision: the row that
already wins by `deny` over `ask` over `allow`, then `created_at ASC, id ASC`, keeps its id and
remains live. Other rows are retained as retired records and folded into that row's history with
`reason: legacy_consolidation` and `consolidated_at`, distinguishing upgrade work from a user's
correction. Reapplying the schema plan does not append the same history again.

## Acceptance for Amendment 3

17. Write `deny` for a triple, then `ask` for the identical triple with `replaces` naming the deny: `tool.policies` lists ONE row,
    `tool.check` answers `ask`, and the `policy_id` it names is the id the first write returned.
18. That row's `history` has one entry carrying the earlier `deny`, its note and its author.
19. Write `deny` with a note for a triple, then the identical `deny` and the identical note again:
    refused with `policy_unchanged` naming the live row id, `tool.policies` still lists one row, and
    no `updated_at` movement. This is the anti-no-op arm and it is the reason item 5 exists.
20. Write `deny` with a note, then the same `deny` with a DIFFERENT note: accepted, not refused. The
    row keeps its id and its `decision`, its `note` is the new one, `updated_at` moves, and `history`
    gains one entry carrying the superseded note beside the decision in force at the time. This is
    the arm that separates "nothing changed" from "the decision did not change", and without it item
    5 would make a note-only correction unwritable.
21. `tool.policy_delete` on a live triple removes it, `tool.check` falls through to the next
    matching rule or to the default, and the source it names changes accordingly.
22. `tool.policy_delete` on a triple with no live row refuses; it does not report success.
23. `tool.policy_delete` with a pattern that would match several stored rules retires only an exact
    stored match, and refuses when none exists. Control: two rules, `svc:*`/`t.x` and
    `svc:a`/`t.x`, and deleting `svc:*`/`t.x` leaves the second untouched.
24. Two rules of equal specificity but different patterns still resolve by `created_at ASC, id ASC`,
    unchanged by this amendment, and the tie still carries `deny` over `ask` over `allow`.
25. Mutation control, stated before running: making the upsert insert a second row instead of
    replacing turns arms 17 through 20 red and leaves 21 through 24 green. That separation is what
    proves the single-live-row property is what those arms test, rather than the ordering.

Additional acceptance for item 1a and upgrade:

- A deny followed by an allow for the same triple without `replaces` refuses and still decides deny.
  The correct live id permits the correction and retains the deny in history; any other id refuses.
- A populated legacy store containing a deny and a later allow, or two allows, keeps the same
  `tool.check` decision and deciding row id after consolidation. Choosing the newest row instead
  must fail these arms.

## Amendment 4 (2026-09-11): a policy row can name what it is about

**Status:** Proposed; not signed, not implemented.

A policy row answers for every call an actor makes to a tool. There is no way to write "this actor
may push in this repository" without also writing "this actor may push anywhere", because the row
has nowhere to put the repository. The only place the word scope appears today is on
`tool.request(tool, actor, scope, reason, notify)`, where §Approval defines it as free text stored
with the request, so it records what was asked for and decides nothing.

An operator installing rules for a bounded demonstration has two choices today, and both are wrong:
write the unscoped allow and grant more than was intended, or write nothing and have the surface
answer `ask` for work that was authorized. This amendment adds the missing column rather than
asking operators to pick.

1. **`tool_policy` gains a nullable `scope`**, in the same pattern language the row already uses for
   `actor` and `tool`: `*`, a trailing-`*` prefix, or an exact string. The proposal calls for the
   column in the pack's own `CREATE TABLE` and a migration for existing databases. Assign the
   migration number with the implementation.

2. **A row without a scope means exactly what it means today.** It is consulted for every call. That
   is the property that makes this amendment additive: a table with no scope anywhere decides every
   question the way it did before the column existed, including the ordering of ties.

3. **A row with a scope is consulted only when the call carries a scope its pattern matches.** A
   call that names no scope is decided by the unscoped rows alone. Scope therefore narrows and can
   never widen: there is no way to write a scoped row that grants something to a call which named
   nothing, which is the failure mode that matters on an authorization surface.

4. **The call carries it.** `tool.check(tool, actor, scope, namespace)` takes the scope the caller is
   acting in and echoes it back in the answer, so a reader of a decision can see which question was
   asked. `tool.request` already takes a scope and now uses it for the pre-check it performs before
   recording a request. Nothing infers a scope from arguments the caller did not send.

5. **Scope is a fourth addend in the existing specificity sum**: absent 0, `*` 1, a trailing-`*`
   prefix 2, exact 3. So a scoped row beats an unscoped one for the same actor and tool. It does
   NOT rank below actor and tool, and saying it did would describe a precedence the ordering does
   not have: `select_deciding_policy` orders by the SUM of the ranks, and a sum of comparable
   weights has no dimension precedence. A row with `actor *` and an exact scope sums higher than a
   row with an exact actor and no scope, so the broader-actor row wins. That is a real consequence
   and it is accepted here rather than described away, because the alternative is a lexicographic
   ordering over actor then tool then scope, which would also stop `lambda:*` with an exact tool
   from tying an exact actor with `tool.*`, and that is a change to today's behaviour for unscoped
   rows that does not belong in this amendment. Acceptance arm 34 pins the crossing case so the
   behaviour is asserted rather than assumed. The closed decision ranking, deny over ask over
   allow, and the `created_at ASC, id ASC` tiebreak are untouched.

6. **Row identity is the quadruple.** Amendment 3 makes a policy correctable by upserting on the
   triple `(namespace, actor, tool)`; with a scope in the table that identity is
   `(namespace, actor, tool, scope)`. A scoped row and an unscoped row for the same actor and tool
   are two different rules, not one overwriting the other, and an operator narrowing an existing
   broad rule writes a second row rather than losing the first.

   The reason is the hazard on the other branch, and it is worth stating rather than leaving as a
   rule. If identity stayed the triple, installing a scoped row would silently REPLACE the unscoped
   row for that pair. That is a live authorization change arriving disguised as an insert: the
   operator wrote something narrow, something broad disappeared, and nothing in the call gives them
   a reason to look. Keying on the quadruple means every row stored before this amendment keeps its
   identity and its meaning with `scope` null, so Amendment 3's triple becomes a strict subset of
   this rule rather than something this amendment broke.

7. **A grant's scope is unchanged and still decides nothing.** It remains what §Approval says: free
   text recorded with the request. This is deliberate and it is the one asymmetry this amendment
   leaves in the pack. The grant path is consulted before policy, so making a grant's scope binding
   would change what rows already marked `granted` allow, which is a migration of live authorization
   state rather than an addition to the surface. It is named here as the next question, not solved
   here.

8. **A run names no scope.** `exec.run` evaluates policy without one, so a run is decided by the
   unscoped rows. A sandboxed run is not acting "in" a scope the pack can name today, and inventing
   one at the call site would make the same widening this amendment forbids.

### The open question this amendment does not answer

A scoped row only decides something if the CALL carries a scope. `tool.check` and `tool.request`
take one because a caller can supply it, but most real traffic does not arrive that way: the git
write verbs consult policy on the caller's behalf, holding a repository and a ref they never pass
into the lookup. Until those verbs derive a scope from the arguments they already hold, a row scoped
to a repository matches nothing on that path, the decision falls through to the unscoped rows and
then to the default, and the scoped row is decoration.

That derivation is a larger question than this column: it decides what a scope IS for a verb that
was not asked for one, and getting it wrong silently widens or silently narrows a live decision. It
is named here so that nobody reads this amendment as having made scoped rules effective everywhere.
The column is a prerequisite for that work, not a substitute for it.

### A second thing this amendment does not answer (added 2026-09-11)

Item 5 accepts that a row with `actor *` and an exact scope outranks a row with an exact actor and
no scope, because the ordering is a sum of comparable weights and a sum has no dimension
precedence. That acceptance settles what happens; it is not a claim that the sum is the right
ordering once scoped rows are common.

The consequence an operator will actually meet is worth writing down plainly. Adding a broad-actor
scoped `allow` can outrank a narrow-actor unscoped `deny` that was already in the table, and the
operator who wrote the allow was thinking about the scope they named, not about the actor column
they left as `*`. Nothing in the call tells them the older row stopped deciding. Acceptance arm 34
pins the crossing so the behaviour is asserted rather than assumed, and that is all an acceptance
arm can do: it makes the answer stable, not obviously right.

The alternative ordering, lexicographic over actor then tool then scope, is deliberately out of
scope here. It would also change how `lambda:*` with an exact tool ranks against an exact actor
with `tool.*`, which is a change to behaviour that predates this column entirely and should not
ride in on it. That is a separate decision carrying its own migration question.

So the crossing case is decided and tested, and the ordering that produces it is not settled. Both
are recorded here as distinct so that neither is read as having answered the other.

## Acceptance for Amendment 4

26. A table containing only unscoped rows answers every `tool.check` exactly as it did before the
    column existed, including a tie between two equal-specificity rows. This is the no-change arm
    and it runs first.
27. Write `allow` for `(actor, tool)` with scope `repo:alpha`. `tool.check` for that actor and tool
    with `scope="repo:alpha"` answers `allow` and names that row; the same check with
    `scope="repo:beta"` does not reach it; the same check with no scope at all does not reach it.
    Three calls, one row, and the last two must fall through to whatever else matches.
28. With both an unscoped `deny` and a scoped `allow` for the same actor and tool, a call carrying
    the matching scope answers `allow` and a call carrying no scope answers `deny`. This is item 5's
    ranking and item 3's narrowing in one fixture, and it fails in opposite directions if either is
    wrong.
29. A scoped row whose pattern is `repo:*` is reached by `scope="repo:alpha"` and not by
    `scope="other"`, and a row whose scope is `*` is reached by any scope the caller names but not
    by a call that names none.
30. `tool.check` echoes the scope it was given, and reports it as null when it was given none.
31. Migration arm: a database whose `tool_policy` predates the column takes 034 and keeps every
    stored row deciding what it decided, with `scope` null. A database with no `tool_policy` at all
    takes 034 as a no-op and still records version 34 in the ledger, so the applied sequence stays
    contiguous and the next boot validates.
32. `exec.run` is decided by unscoped rows only: a scoped `allow` that would match nothing about the
    run leaves the run's decision exactly what it was without the row.
33. Mutation control, stated before running: change the match predicate so an unmatched scope falls
    through to matching instead of excluding, which is the widening direction. Arms 27, 28 and 29 go
    red and arms 26 and 31 stay green. That separation is what proves those arms test the narrowing
    rule rather than the presence of the column.
34. **The crossing arm, and the one the rest of this set does not cover.** Two rows: A denies, with
    an exact actor, an exact tool and no scope, summing to 4. B allows, with `actor *`, the same
    exact tool and an exact scope, summing to 5. A call by that actor on that tool carrying that
    scope matches both, and the arm asserts which one decides. B does, because the ordering is a
    sum; the arm exists so that this is a pinned behaviour rather than a surprise read off a
    ranking. Arm 28 crosses a scoped allow against an unscoped deny for the SAME actor and tool,
    which is the safe case; nothing before this arm crosses scope specificity against actor
    specificity, which is the case where the sum lets a broader actor win.

## Amendment 5 (2026-09-25): uniqueness by name is held by the store, not by a lookup

**Status**: Accepted (2026-09-25).

### Context

The Decision says "Names are unique per namespace; re-registering an existing name returns the
existing object and links any new capabilities without changing its properties", and acceptance arms
1, 2 and 8 test it one call at a time. Nothing holds it when two registrations run at once.
`register_one` in `crates/khive-pack-tool/src/handlers.rs` looks the name up (`find_by_name`) and
calls `create_entity` when the lookup misses. `ensure_capability` does the same for each capability
concept, after listing at most 5000 tagged concepts and matching the name in Rust. Two concurrent
registrations of one new name can both miss and both create, and each caller is told
`created: true`.

This is reachable from ordinary use. A parallel batch ([ADR-016](ADR-016-request-dsl.md)) runs its
operations concurrently, and the dispatcher derives no write-conflict key for `tool.register`;
concurrent creates are left to database uniqueness constraints
(`crates/khive-request/docs/api/write-conflicts.md`), and the registry has none. A batch that
registers two tools sharing one new capability can therefore create that capability twice (#3307).

Duplicates, once present, resolve deterministically: a name resolves to the caller's own namespace
first, then to the exact-case spelling, then to the newest row (`registration_snapshot` in
`crates/khive-pack-tool/src/pin.rs`). The caller whose row loses holds an id its name no longer
resolves to, and its `created: true` is indistinguishable from winning, which is the kind of response
Amendment 3 calls worse than a refusal.

A claim cannot be added on top of the runtime's create path as it stands. `create_entity` in
`crates/khive-runtime/src/operations.rs` writes the row with an upsert, then deletes it again when the
full-text or vector step fails. Two callers writing one agreed id through that path would overwrite
each other, and the compensating delete could remove a row another caller had already been handed
and linked to.

### Decision

1. **Ids are derived, not minted.** A registry object's id is a version-5 UUID over a pack-level
   seed, the owning namespace and the ASCII-lowercased name, the same fold the name lookup already
   applies. A capability concept's id is derived the same way from its namespace and lowercased name,
   under its own seed.
2. **Registration claims the id with a conditional insert.** After the by-name lookup misses, the row
   is written with `EntityStore::insert_entity_if_absent`, whose contract is that an existing row wins
   and is never updated. The caller that inserts reports `created: true`. A caller that loses reads
   the winning row and reports `created: false` with the winner's id and properties, exactly as
   re-registration does today. The primary key is the unique index, so no table and no migration are
   added.
3. **Indexing never deletes a claimed row.** The secret gate runs before the insert, as today.
   Full-text and vector indexing run after a successful insert. If either fails, the row stays, the
   call reports the failure and names the row's id, and the next registration of that name, which
   finds the row, repeats the indexing before it returns. Both index writes are keyed by the row id
   and must be safe to repeat. Until the repair, the row resolves by name and by id but can be missing
   from `tool.suggest`.
4. **Existing rows keep their ids.** The by-name lookup runs first, so a name already held by a row
   with a minted id resolves to that row and never gains a derived-id twin. Duplicates created before
   this amendment are left as they are and keep resolving by the rule above; nothing merges or renames
   them.
5. **A tombstone is not revived.** If a soft-deleted registry row in the owning namespace has the
   same ASCII-folded name and registry tag, registration refuses and names that row, whether its id
   is derived or is a legacy minted id. A deleted registration is never restored or replaced as a
   side effect of registering its name; `restore` stays the explicit path. The same refusal applies
   to a soft-deleted capability concept with the same folded name, capability type and tag. Rows in
   another namespace or without the registry or capability tag do not hold that name.
6. **The capability lookup is an exact query.** `ensure_capability` finds a capability by namespace,
   tag and lowercased name in the query rather than by scanning a bounded listing.

### Acceptance

35. Two registrations of one new name, forced to miss the lookup together, leave one registry row.
    Exactly one caller reports `created: true`, and both report the same id. Mutation control, stated
    before running: replacing the conditional insert with `create_entity` turns this arm red with two
    rows.
36. Two registrations of different tools naming one new capability, forced to miss together, leave
    one capability concept with two `implements` edges to it.
37. With full-text indexing forced to fail after the insert, the registration reports the failure
    with the row id and the row still resolves by name. A second registration of the name reports
    `created: false`, repeats the indexing, and makes the object reachable from `tool.suggest`.
38. A name already held by a row with a minted id re-registers onto that row (`created: false`, same
    id), and no row with the derived id appears.
39. A soft-deleted row holding the derived id makes registration refuse and name it, and the row
    stays deleted.
40. A capability is found, not duplicated, when more than 5000 other capabilities exist in the
    namespace.
41. A soft-deleted legacy registry row with a minted id blocks registration of its folded name;
    the refusal names that row and no derived-id replacement is inserted. A live legacy row still
    re-registers onto its existing id, and a derived-id tombstone still refuses.
42. A soft-deleted legacy capability concept blocks a new concept with its folded name and tag.
    A tombstone with another tag or in another namespace does not block registration.

### Alternatives considered

- **Weaken the guarantee**: "unique by name under sequential registration; concurrent first
  registrations may create duplicates, which resolve deterministically", listed under Known rough
  edges. Nothing to build, and it describes the shipped code. It keeps the ambiguous
  `created: true`, leaves batched registrations of a shared capability creating duplicate concepts,
  and makes arms 1 and 8 true only for callers that serialize themselves, which the dispatcher does
  not do for them.
- **A pack-owned claim table with pending claims and fencing**: a claim row keyed by namespace and
  name, written before the entity and fenced so a crashed claimant's pending claim can be taken over.
  It holds uniqueness under any id scheme, but needs a migration, a pending state every reader has to
  understand, a takeover rule, and a repair path for claims whose entity never landed. The derived id
  gets the same exclusion from the primary key without a second record to keep consistent.
- **A per-namespace lock inside the pack**: serializes registrations within one process only. A
  second process writing the same database, such as a direct-mode command-line call beside the
  daemon, races as before.
- **A derived id through the existing create path**: two callers upserting one id overwrite each
  other's properties, and a failed indexing step deletes a row the other caller already returned and
  linked, leaving a dangling `implements` edge.

### Consequences

- The Decision's uniqueness sentence holds under concurrency for names first registered after an
  implementation lands. Until then the shipped behaviour is the one the first alternative describes.
- Registration needs a runtime path that creates an entity under a caller-supplied id with a
  conditional insert and no compensating delete, beside `create_entity`. That is new runtime surface.
  The storage primitive exists (`EntityStore::insert_entity_if_absent` in `khive-storage`,
  implemented for SQLite in `khive-db`), and the code pack already writes map rows this way
  ([ADR-085](ADR-085-code-pack.md) Amendment 8).
- A registry object's id becomes predictable from its namespace and name. Nothing in this pack treats
  an id as a secret, and grants pin both id and digest, so predictability grants nothing.
- Registering a capability that was soft-deleted through the generic `delete` now refuses instead of
  minting a new concept; `restore` reinstates it.
- #3308 (a refused `implements` edge reported as linked) is independent of this amendment and is a
  code fix.

Refs: #3307, #3308.

## Amendment 6 (2026-09-29): policy checks leave ordered decision receipts

**Status: Proposed; this amendment requires hash sign-off before the dependent
implementation merges.**

`tool.check` answers a policy question, but a caller cannot distinguish a gate
refusal from a policy decision by counting generic dispatch audit rows. The
ADR-018 gate already appends an `Audit` event when it refuses a read-classified
verb before its handler runs (`crates/khive-runtime/src/pack.rs`, the denied
dispatch branch around lines 3221–3247). It also appends a generic `Audit` row
after an allowed dispatch (the same file around lines 3550–3595). Those rows
remain untouched. A policy decision needs a separate typed event kind.

1. Once either `tool.check` or the `exec.run` policy preflight has computed a
   decision, the shared tool-policy seam appends exactly one event of kind
   `tool_check_decided`, verb `tool.check`, substrate `event`, and the caller's
   namespace and authenticated actor. Its typed data is `{actor, tool,
   registered, decision, source, id, scope, caller_verb}`. `actor` is the actor
   whose use was evaluated, which may differ from the authenticated event
   actor; `id` is the deciding grant or policy row id, or null for a default;
   `caller_verb` is `tool.check` or `exec.run`. `scope` is null when the
   evaluation supplies none, including current `exec.run` preflight. The
   event outcome is `success` when evaluation completed, even if the policy
   decision was `deny` or `ask`; readers use `data.decision` for that result.
   The existing response shape does not change. A failed event append prevents a
   successful decision response or an allowed exec preflight. Because the
   receipt copies `actor` and `tool` into the namespace event log, both strings
   pass the ADR-115 credential gate (`secret_gate::check_at`) before the
   decision is computed; a credential-shaped value is refused with the
   secret-detected error, names the field, and leaves no receipt.
2. A gate refusal of `tool.check` or `exec.run` never reaches the policy seam
   and leaves zero `tool_check_decided` events. The generic `Audit` event for
   that refusal may still exist. Other policy probes (`tool.suggest`,
   `tool.describe`, and `tool.request`) do not emit this kind; they are not
   invocations of the two named decision paths. The receipt records the
   decision having been taken, not a mutation of the policy or graph
   substrates, so `tool.check` remains assertive under ADR-025.
3. The caller reads `list(kind="event", event_kinds=["tool_check_decided"],
   verb="tool.check", actor=<authenticated actor>, since=<microseconds>)`.
   The current `event_kinds` wire field maps to `EventFilter.kinds`
   (`crates/khive-pack-kg/src/handler_defs.rs` and
   `crates/khive-pack-kg/src/handlers/common.rs`). The list returns newest
   first by `(created_at DESC, event_id DESC)` as ADR-022 specifies, and the
   `since` predicate is strictly `created_at > since`. The event list has no
   insertion-sequence cursor: the list verb's `after` cursor covers entities,
   notes and edges only, and no verb exposes a sequence for the events table. A `(created_at, event_id)` high-water mark is therefore
   not a lossless cursor, for two reasons. `created_at` is stamped when the
   event is constructed, before the append waits for the writer, so a row can
   become visible after a row with a later timestamp has been read
   (ADR-171 rejects a timestamp cursor for the same reason). And event ids are
   random UUIDs, so a row appended after the cursor was saved that shares the
   cursor's microsecond can sort below the cursor's id. A caller that discards
   rows at or below its saved `(created_at, event_id)` loses both.

   This amendment chooses option (b), latency-independent recovery: the
   catch-up procedure keeps ids instead of advancing a timestamp cursor.
   Before the first target action, the caller samples the event clock in
   microseconds and stores a fixed `floor=max(sample-1, 0)`; the subtraction
   includes a receipt stamped in the sample's microsecond because `since` is
   exclusive. For the entire observation horizon, each poll requests
   `since=floor`, pages until `has_more` is false, and processes only ids not
   already in `seen`. It retains every processed id in `seen` for that horizon.
   Paging newest first can repeat a row when an event lands between offset
   pages; `seen` absorbs the repeat, and another poll from the same floor
   catches a displaced row once concurrent writes settle. Rows recovered late
   are delivered late; a reader that needs replay order sorts by
   `(created_at, event_id)`, which orders same-microsecond rows stably but
   makes no claim about their insertion order.

   An implementation may first scan a recent `W`-microsecond lookback to
   report prompt arrivals, but it must complete the fixed-floor re-read before
   claiming a poll is complete. `W` is a scan-lag optimization, never a receipt
   eligibility cutoff. A receipt with stored `created_at > floor` remains
   eligible whenever its append becomes visible.
   The writer admission deadline bounds only queue admission; it does not bound the
   accepted job's wait for completion. This procedure rescans all live rows
   since the floor on every poll and retains all their ids, so time and state
   grow with the observation horizon. It is suitable for a finite assertion
   interval, not a perpetual bounded cursor. Its recovery guarantee applies
   only while receipts remain live under the ADR-168 archive policy below;
   archival can remove an unread row. A perpetual bounded reader requires a
   separately specified insertion-order cursor and retention/acknowledgment
   contract, which this event list does not expose.
4. `tool_check_decided` is `age_archivable`, the same ADR-168 class as
   `RecallExecuted`, `RerankExecuted`, and `SearchExecuted` (Table A rows
   10–12). It is pure decision telemetry without a graph referent. An
   archive horizon is disclosed under ADR-168; a live list does not promise
   indefinite retention.

Acceptance: a credential-shaped `actor` or `tool` is refused and no stored
event carries it; a gate refusal yields no decision-kind row after the cursor; an
allowed `tool.check` yields exactly one with the evaluated actor and tool;
deny-then-allow and allow-then-deny checks yield distinguishable decision
sequences when ordered by `(created_at, event_id)`; `exec.run` preflight yields
the same data with `caller_verb="exec.run"`. A row appended after the cursor
was saved is returned by a subsequent fixed-floor poll even when it shares the
cursor's microsecond with a lower id. In a delayed-visibility fixture, a
constructed receipt remains invisible for longer than a short `W` and carries
a timestamp over 60 seconds behind the newest receipt; releasing its append
returns it on the next fixed-floor poll. The fixture blocks before
`append_event`, modeling queue visibility delay without claiming to test
actual writer admission or reply timing. Polling drains every page and retains
`seen` ids for the full observation horizon. An append failure surfaces an
explicit storage error rather than a successful decision without a receipt. Removing
the shared emission call, emitting before the gate, or dropping `caller_verb`
must turn the corresponding acceptance arm red.

Refs: #2687, ADR-004, ADR-018, ADR-022, ADR-025, ADR-168, ADR-181.

## Amendment 7 (2026-10-21): a unit checks the grant it holds, by id, on the writer it was handed

**Status: Accepted 2026-10-22.** It does not change the status of the base ADR or of earlier amendments.

`decide` (`crates/khive-pack-tool/src/policy.rs:872` at `98508c8f`) finds a live grant through
`select_active_grant` (`:371`), which reads `tool_grants` on a pooled reader of its own,
`rt.sql().reader()` (`:395`). An operation passed to `SqlAccess::atomic_unit`
(`crates/khive-storage/src/sql.rs:236`) receives one writer and may only run synchronous statements
on it, so neither function can run inside a unit. A caller that consumes something on the strength
of a grant (an approval bound to that grant, a one-shot authorization) therefore checks the grant in
one place and writes the consumption in another. A revocation (`set_grant_status`, `:655`, the
`granted -> revoked` move that `validate_transition` allows, `:743`) can commit between the two, and
the consumption then succeeds on a grant that is no longer live. Copying the predicate into the
caller's unit closes the window but gives the predicate two homes. Issue #5906.

1. **One home for the predicate.** The activity test and the parse of a selected row become one
   crate-internal piece that takes `&mut dyn SqlReader`. The activity test is the one
   `select_active_grant` applies today, term for term: the namespace, status `granted`, `expires_at`
   null or later than `now`, `invalidated_by_registry_id` and `invalidated_at` both null, and the pin
   clause (both pin columns null when no registration is given, otherwise `registry_id` and
   `definition_digest` equal to the given pin). The parse is `GrantRow::from_active_row` (`:169`),
   including its refusal of a selected row whose required columns are missing or mistyped.
   `SqlWriter` extends `SqlReader` (`sql.rs:120`), so a unit passes the writer it was handed and
   `select_active_grant` passes its pooled reader. The by-actor lookup keeps its statement, its
   order (`requested_at DESC, id ASC`), its `LIMIT 1` and its label, and `decide` keeps calling it.

2. **The entry a unit calls is by id.** The tool pack exports

   ```rust
   pub async fn grant_is_active_on(
       reader: &mut dyn SqlReader,
       ns: &str,
       grant_id: &str,
       actor: &str,
       tool: &str,
       now: i64,
       registration: Option<&RegistryPin>,
   ) -> Result<bool, RuntimeError>;
   ```

   It answers `true` exactly when the row with that id passes item 1's activity test and its `actor`
   and `tool` patterns match the given actor and tool under the same pattern rule the by-actor
   lookup uses (`pattern_match_sql`, `:282`). It answers `false` when no row has that id in `ns`, when the
   row is not `granted`, has expired relative to the supplied `now`, was invalidated, carries a different
   pin, or does not match the actor or tool. A row that has the id and fails the parse is an error naming
   the row id,
   never `false`, for the same reason `from_active_row` refuses it: a malformed grant must not be
   read as either a live approval or the absence of one. `GrantRow` stays crate-private (`:150`);
   the entry returns a boolean because the caller already holds the id.

3. **Why by id and not by actor.** The by-actor lookup returns the newest live match. When two live
   grants match the same actor and tool, it returns the newer one. A unit consuming on the strength
   of the older grant would then either refuse a consumption whose own grant is still live or have to
   compare ids and reason about which grant won. The by-id entry answers about the grant the caller
   holds. It also requires that grant to match the actor and tool being consumed for, so a grant whose
   stored patterns exclude the supplied actor or tool cannot be presented to authorize a consumption for that
   actor or tool.

4. **Inside a unit.** The entry issues one statement on the reader it is given and awaits nothing
   else, so on a unit's writer it completes on the first poll, as `atomic_unit` requires. The tool
   pack already reads on a unit's writer this way (`policy.rs:438`, `:510`, `:685`). The entry writes
   nothing and appends no `tool_check_decided` event: Amendment 6 receipts record decisions that
   `tool.check` and the `exec.run` preflight compute, and this entry computes no decision. The
   caller's own write in the same unit is the record of the consumption.
   A caller that opens a unit around this entry is a new `atomic_unit` caller and updates ADR-091's
   write-transaction audit table, as `sql.rs` requires of one; this amendment adds no such caller.

5. **The namespace term is the grant's scope.** Grants are namespace scoped (this record's header,
   ADR-007), and `decide` in a namespace selects only that namespace's grants. The by-id entry keeps
   the same term so that it and `decide` agree on every row; a grant decided in one namespace is not
   live in another under either. This is not a by-id record operation in the sense of ADR-007 Rule 9:
   the entry declares no wire parameter, resolves no record for the caller, and adds no comparison
   after a fetch. The term sits in the statement beside the other activity terms, exactly where the
   by-actor lookup already has it.

6. **What this does not cover.** The entry answers for the registration pin it is handed, as
   `decide` does; it does not resolve the tool's name. A registry change committed after the caller
   computed its pin and before its unit opens is not seen by this check. Closing that window needs
   the pin read inside the same unit, which this amendment does not specify. No wire verb changes,
   and `tool.check`'s answers do not change. `now` is also a caller-prepared snapshot: expiry can pass between
   that sample and the unit's admission to the writer, or between the check and the consumption or commit. The
   entry serializes grant-state checks against other writers; it does not guarantee validity at consumption or
   commit time. A consumer that needs a fresher deadline than the supplied `now` must establish it on its own
   admitted writer.

### Acceptance for Amendment 7

1. For each row state, the by-id entry run on a unit's writer inside `atomic_unit` and `decide` give
   the same answer, in a fixture where the grant under test is the only one matching its actor and
   tool: granted and live (`true`, and `decide` answers `allow` from `grant` with that row id);
   requested; denied; revoked; expired at `now`; invalidated by a registry change; re-pinned, meaning the
   same actor and tool with a registration whose id or definition digest differs. Every state after the
   first answers `false`, and `decide` answers from policy or default.
2. A selected row with a missing or mistyped required column is an error naming the row id when the id is
   readable, otherwise the existing `<unreadable id>` diagnostic, from both the by-id entry and `decide`;
   neither reads it as no grant. Also place a named grant whose expiry is stored as text that still passes
   the SQL expiry filter beside a valid live grant with the same `requested_at` and an earlier id under
   `id ASC`: the by-id entry errors naming the malformed grant, while `decide` selects the valid one.
3. With two live grants matching the same actor and tool, `decide` cites the newer one and the by-id
   entry answers `true` for the older one. Revoke only the older grant in a committed unit while the newer
   grant remains live: the by-id entry then answers `false` for the older id and `true` for the newer id,
   while `decide` still cites the newer id. This separates a by-id check from an existence guard that would
   answer `true` for the revoked older grant whenever any newer matching grant is live. Repeat the
   two-grant fixture once for each other term the older grant can fail alone, the newer matching grant
   staying live each time: the older grant still `granted` but expired at the supplied `now`; carrying only
   `invalidated_by_registry_id`, then only `invalidated_at`, each written directly by the fixture; with a
   registration given, a stored registry id that differs from it, then only a stored digest that differs; with
   no registration given, carrying only a non-null registry id, then only a non-null digest, the newer grant's
   pin columns null; and with its stored actor pattern, then its tool pattern, not
   matching the supplied actor or tool. In each, the by-id entry answers `false` for the older id and `true`
   for the newer id, and `decide` still cites the newer id. This separates a by-id check from one that
   applies any activity or match term to a different grant than the one named. Repeat the revocation and
   each of these term fixtures with the roles reversed, the newer grant failing the term alone and the older
   matching grant kept live: the by-id entry answers `false` for the newer id and `true` for the older id,
   and `decide` cites the older id. This separates a by-id check from one that borrows a term from an
   earlier grant than the one named. Repeat the revocation and each term fixture once more with both grants
   carrying the same `requested_at`, failing each id in turn under the `id ASC` tie order: the by-id entry
   answers `false` for the failing id and `true` for the other, and `decide` cites the other id. A mutant
   that correlates through `requested_at` instead of `id` (an equality cutoff, or a filter on the named
   row's timestamp) turns this arm red, which distinct timestamps alone cannot show. With no registration
   supplied, also repeat the equal-timestamp pair with both pin columns non-null on the named grant and both
   null on the other, failing each id in turn: `false` for the named id, `true` for the other, and `decide`
   cites the other. Every one of these cases states one rule: the by-id answer depends on the named row
   alone. For each named-grant state in arms 1 to 3, the answer (`true`, `false`, or the error naming the
   grant) with the named grant alone in its namespace equals the answer with a live matching grant beside it
   at an earlier, the same, and a later `requested_at`, on either side of it under `id ASC`. A stored text
   `requested_at` sorts after every integer, so no well-formed live companion can sit at the same or a
   later `requested_at` beside it; for that state, keep the stored-row placements that exist and run the
   full placement matrix by corrupting only the named row as the decoder receives it (through a supplied
   reader), over well-typed stored ordering keys. These repetitions check independence for the listed
   states; that every predicate term and every selected column is read from the named row alone remains a
   code-review obligation, since a borrowed column that does not change the answer is invisible to them.
4. The by-id entry answers `false` for an actor or a tool that the row's patterns do not match, and
   follows `pattern_match_sql` for a wildcard pattern exactly as the by-actor lookup does.
5. A revocation committed before a unit opens is seen by the check inside that unit (`false`).
6. A grant id from another namespace answers `false`, as `decide` in the caller's namespace does not
   select that grant.
7. The tool pack's existing `decide` and `tool.check` tests pass unchanged.
8. Mutation controls, each stated before it runs: dropping the expiry term, the invalidation term or
   the pin clause from the shared predicate turns the corresponding arm of 1 red for both the by-id
   entry and `decide`, which shows the predicate has one home. Replacing the shared parse with the
   lenient `GrantRow::from_row` turns arm 2 red. Dropping the actor or tool match from the by-id
   statement turns arm 4 red.
9. On the single-writer path, the unit that runs the by-id entry completes without the single-poll
   driver's pending refusal. The supplied reader is instrumented and each call issues exactly one query on it,
   for a live grant, a missing id, an inactive id and a malformed selected row alike; a mutant that runs the
   SELECT twice turns this arm red, which shows the entry keeps the one-statement contract rather than only
   returning the right answer on the first poll. Also inject an error from the supplied reader on its first
   query: exactly one query invocation occurs, the entry returns that error, and a mutant that retries the
   query after a reader error turns this arm red. Inject a retryable error (`StorageError::Timeout`) and a
   non-retryable one (`StorageError::Driver`) in turn: each is returned after exactly one invocation, and a
   mutant that retries only when `is_retryable()` holds turns the retryable case red. Repeat the injection
   once for every `StorageError` variant, `StorageError::Transaction` included: each is returned unchanged
   after exactly one invocation, so a retry keyed on any single variant turns that variant's case red.
   Exercise every reader-error handling branch the implementation has, including branches that depend on a
   variant's payload or nested source: each preserves the original error after exactly one invocation. In
   particular inject `StorageError::CapacityUnavailable` at both a retryable phase (`LockContended`) and a
   non-retryable one (`Probe`), so a retry keyed on that variant's retryability turns one of the two red.

Refs: #5906, ADR-007, ADR-091, ADR-180 Amendment 1, ADR-180 Amendment 6.

## Amendment 8 (2026-10-27): an approval can cover one program run by an interpreter

**Status: Proposed; this amendment requires hash sign-off before the dependent implementation merges.** It amends
[ADR-181 Amendment 14](ADR-181-exec-verb-sandboxed-run.md#amendment-14-2026-10-21-the-executables-bytes-the-macos-build-and-the-resolver-socket-for-networked-runs)
item 1 for one property and adds fields to Amendment 6's decision event. It does not change the status of the base
ADR or of earlier amendments.

A tool whose registered executable is an interpreter (`source` `exec:/.../python3.12`, a shell, a JavaScript runtime)
runs whatever program the caller's `args` name. A grant on that tool therefore approves every program the actor will
ever run with it, and an approver asked to allow one weekly script has to approve all scripts or none. The registration
today pins the executable's path, side effect, trust and schema (Amendment 1 item 1; `crates/khive-pack-tool/src/pin.rs`,
`policy_inputs`); `exec.run` passes the caller's `args` after the registered path unchanged
(`crates/khive-pack-exec/src/handlers.rs`, the launch in `execute`). Nothing an approver can see names the program.

Amendment 4 item 7 names this question and leaves it open: a grant's `scope` is free text and decides nothing, and
making it binding would change what rows already granted allow. This amendment answers it without touching grants.

1. **The program is part of the registration.** `tool.register` takes an optional `program` object on a tool whose
   `source` is `exec:`. It is versioned and closed:

   - `version`: `1`.
   - `fixed_args`: a non-empty array; each element is either a string (a literal argument) or `{path, content_ref}`,
     a file in the run's input tree named by its path relative to the tree root and the content ref that file must have.
   - `extra_args`: `"none"` (the caller may pass no `args`) or `"append"` (the caller's `args` follow the fixed ones).
     Required; there is no default.
   - `tree`: optional; an input tree id the run must equal exactly.

   Unknown keys, an unknown version, a null, an empty `fixed_args`, a NUL byte, an element that is neither form, a
   path that is absolute, empty or contains `.` or `..` components, and a value over the size limits fixed by the
   implementation plan are refused at registration, each with its reason named. So is a program whose `extra_args`
   is `"append"` and whose `fixed_args` hold no file element, because the caller's arguments would then name the
   program. A program of literals only is accepted under `"none"`, where the whole command is fixed.

   A file element path uses `/` to separate nonempty components. Registration refuses a backslash,
   repeated or trailing separators, absolute paths and components equal to `.` or `..`. Run validation
   compares the stored path byte for byte with the tree entry, using exact lookup without normalization,
   case folding or an alternate spelling.

2. **It joins the pinned inputs only on rows that carry it.** When a row has a `program` key, the whole stored object
   joins Amendment 1's policy inputs, serialized by the one canonical function (Amendment 2,
   `khive_types::canonical_json_bytes`). A row without the key keeps its four inputs byte for byte, so no stored grant
   changes meaning: the absent key is never written as `null`, which would move every existing digest. A grant on a
   row carrying `program` approves that program and nothing else, because the grant's pin is the row id and the digest
   over those inputs (Amendment 1 items 1 and 2).

3. **A revised program is a new registration.** Re-registering an existing name returns the stored row unchanged
   (Decision, `tool.register`; test `re_registration_updates_definition_and_invalidates_only_mismatched_grants`), so editing a script cannot update its approval in place. A revised script, constraint
   or interpreter is registered under a new name and granted again, as ADR-181 Amendment 14 already rules for an
   upgraded executable. `tool.register` on an existing name with a passed `program` that differs from the stored one
   is refused, on both paths that return an existing row (the name lookup and the losing side of a concurrent claim),
   before any capability is linked. An omitted `program` returns the stored row and never removes a restriction. No
   update verb is added.

4. **Every decision source is held to the program.** Build the launch vector in order from the registered
   executable, the fixed arguments (one path argument per file element) and, only under `"append"`, the caller's
   arguments. Before materializing anything, check the immutable entries of the content-addressed input tree.
   Each file element must name a regular file of mode 644 or 755 at the exact path, with no symbolic link in any
   parent, and its content ref must equal the registered ref. Require the tree root as `cwd`, equality with
   `tree` when pinned and an empty caller argument list under `"none"`.

   For each invocation the daemon creates a fresh, empty, owner-only directory under an exec root no other
   account can write (ADR-181, Run step 2). Refuse an existing directory, including an empty one. Materialize
   only the checked entries from the same immutable objects, preserving their bytes and modes. Keep exclusive
   control of the directory, its binding to the launch and the materialized paths through launch. This
   excludes writes by every principal outside the daemon account and by the program before launch.
   On supported hosts the daemon must establish and maintain the root and directory protections above,
   supply exactly the checked entries and never reuse a root from another run. Refuse before spawning if
   the host cannot maintain that exclusion, if the binding changes or if the checked inputs cannot be
   supplied exactly. A final path check alone cannot establish exclusion.

   A grant, an explicit policy and the side-effect default all require these checks. A failed check refuses
   the run and ends the decision. Never fall through to another allow source.

5. **The interpreter's bytes are pinned too.** A row carrying `program` also carries `executable_digest`, and the run
   executes the staged copy whose digest was compared, under ADR-181 Amendment 14's staging, deadline, size cap and
   cleanup rules. This amends Amendment 14 item 1, which today requires `executable_digest` when `network` is passed
   and refuses it otherwise: the key is required when `network` or `program` is passed and refused when neither is. A
   `program` row without `network` gets no network and needs no network host setting; its refusals name the program
   condition that failed, not a network one. Replacing the interpreter at its registered path would otherwise change
   the meaning of every approved program without moving any pin.

6. **Receipts identify the approved definition without copying arguments.** Amendment 6's `tool_check_decided`
   event gains the registry id and definition digest used for the decision and the `exec.run` receipt id
   (null for `tool.check`). On the exec receipt, outside `sandbox`, include the registry id, definition digest,
   the existing BLAKE3 digest of the canonical program, input tree id, expected and observed executable digests
   and, in fixed-argument order, the file elements' positions, expected content refs, observed content refs and
   allowed modes (644 or 755) and observed modes. Preserve an unavailable value as null.

   Record `caller_arg_count` for the number of caller-supplied arguments and `effective_arg_count` for the length of
   the built vector including the executable. Each is null until known. Zero supplied arguments count as zero.
   Record the last validation stage and the state `not_checked`, `matched`, `mismatch` or `invalid`. A refusal
   names the failed condition with a stable code. Mark `matched` only after all program checks have passed.
   An `allow` event may accompany a refused receipt (ADR-181 Amendment 14 item 7).

   On success and on refusal, including preflight, keep argument values, the program object, a reference to
   the object's bytes and any new hashes of caller values or individual arguments out of the receipt, events,
   refusal details and their read views. This includes literal fixed arguments, file path arguments and the
   effective vector. Refer to a failing element by position. Do not echo the offending value in a reason.

7. **Amendment 7's by-id check uses a pin that includes the program.** Its signature and predicate
   stay the same. A result of `true` means only that the grant is live for that pin and never asserts
   that a particular run matches. A caller consuming on the strength of a grant validates the run separately.

### What this does not cover

An approval covers the registered executable's bytes and the fixed argument definition, and `exec.run` checks the
declared files and, when stored, the whole input tree before launch. It does not identify every file, module,
subprocess or download the program loads, prove that appended arguments are harmless, or make the run's files
read-only. Each limit, with what shows it:

- Other tree files are not pinned unless `tree` is stored: a module beside the script that the script imports changes
  what runs. With `tree` stored the changed tree is refused, which says nothing about whether the approved tree was
  benign.
- Host libraries and configured read roots are outside the tree, as ADR-181 Amendment 14 states for executables (its
  section on what a networked grant approves, item 8).
- The caller's environment is not bound. Allowed environment keys can carry loader settings (for Python,
  `PYTHONPATH`), and `HOME` is the run directory, so a tree can carry per-user startup files. An approver who wants an
  interpreter's isolation mode puts its flag among `fixed_args` (for Python, `-I`); khive does not add flags, classify
  interpreters or claim that any loader path is closed.
- Exclusive control in item 4 ends at launch. The admitted program can write its tree and change a file
  before reading it again. A host unable to maintain exclusivity through launch must refuse the run.
- The daemon account is trusted. Owner-only permissions do not prevent interference by another process
  running as that account. The amendment provides no guarantee against that interference.
- The registry still holds the program definition. Receipt counts reveal lengths of argument lists.
  Under `"append"` the receipt shows only the count of caller arguments. It cannot recover the suffix.
  File content refs and the input tree id are retained deliberately as identifiers. Access to the bytes
  they name is subject to blob access checks. Program output and files can contain values the program
  writes. The rule for receipts does not redact those artifacts or make an argument a suitable place
  for a secret.
- An interpreter that evaluates its input, or a networked row that fetches code (ADR-181 Amendment 13), runs code no pin
  names.
- `"append"` is broader than `"none"` by design, not certified safe: an appended argument can change what a pinned
  program does. khive does not interpret an interpreter's argument grammar, so the refusal in item 1 closes only the
  shape with no file element. A file element in an option position (for example a module the interpreter loads before
  its program) still leaves the appended arguments free to name the program that runs after it. The approver reads
  `fixed_args` and `extra_args` before granting.
- The approval is reusable for the life of the grant. "Exactly one execution" needs a consumption protocol, which this
  amendment does not specify.
- Approval cardinality: one registration per program revision and invocation contract. If real traffic needs many
  short-lived approvals of different subsets of one unchanged tool, the constraint belongs on the grant instead (a
  nullable grant column, a run-aware selection and an Amendment 7 rule); that case would falsify the choice here and
  reopens it.

### Relation to immutable tool definitions

A later grant model that keeps tool definitions as immutable, digest-addressed records and binds each grant to the
exact definition digest takes a `program` row losslessly: the program is part of the definition, and the grant binds
its digest. This amendment does not depend on such a model.

### Acceptance for Amendment 8

Each arm names its must-fail control, stated before the run. Every refusal arm has an otherwise identical passing
control and asserts that no child process was spawned.

1. Legacy bytes. Rows without `program`, and network-only rows once Amendments 13 and 14 are implemented, produce the
   same canonical input bytes and the same decisions as before. A `program` key moves the digest; each nested field
   (literal, path, content ref, `extra_args`, `tree`, `version`) moves it independently; key order does not, argument
   order does. Control: write `program: null` into every row's inputs; the first assertion goes red.
2. Registration lifecycle. A conflicting `program` on an existing name is refused, serially and on both orders of a
   forced concurrent claim; the stored row, its grants and its capability links are unchanged. An identical or omitted
   `program` returns the stored row. A revision under a new name gets a new registry id, and a grant on the old row does
   not allow it. Control: compare only on the name lookup path; the concurrent arm goes red.
3. Argument vector. A marker program receives exactly the fixed literals, the file paths and the permitted suffix;
   arguments with spaces and quotes stay single arguments; `"none"` refuses any suffix; under `"append"` a suffix that
   changes the fixture's behaviour runs, showing that `"append"` admits more than the fixed program. Control: spawn
   with the caller's `args` in place of the built vector.
4. File identity. Refuse changed bytes, a different content ref, a disallowed mode, a missing entry and a
   symbolic link at the file or a parent. Run each permitted mode with matching bytes. Refuse each forbidden
   spelling in item 1 at registration. Refuse a tree requiring normalization or case folding to match.
   Two concurrent invocations of the same input use disjoint fresh roots and launch the checked bytes.
   Verify the daemon created each directory with owner-only permissions and wrote the checked objects.
   Force an existing empty directory, a directory created by another principal, permissions admitting
   another account, an exec root writable by another account, premature program access, a changed root
   binding and a substituted file between check and launch, one at a time. Each refuses with zero launches.
   A host lacking the required exclusion refuses even when the file is unchanged. After a successful launch
   the fixture can still write its tree. Controls ignore a content ref, reuse a directory or allow launch
   after exclusion is lost. Each must break the corresponding assertion.
5. Working directory. The root runs; a subdirectory holding a same-named different script is refused, and so is a
   symbolic link resolving to the root. Rows without `program` keep accepting a valid subdirectory. Control: join the
   requested `cwd` silently.
6. Whole tree. Without `tree` an unrelated data file change runs; with `tree` it is refused; a changed pinned script is
   refused in both. Control: ignore `tree`.
7. Every allow source. A mismatching run is refused under a grant, an explicit policy `allow` and the `read` default.
   Control: validate only when the decision source is `grant`; the policy and default arms go red.
8. Interpreter bytes. A replaced interpreter before staging is refused; a replacement after staging leaves the run on
   the compared copy; a `program` row without `network` runs with no network. Control: execute the registered path
   after the comparison.
9. Loading limits, per interpreter claimed. For Python: separate fixtures plant a module beside the script, a per-user
   startup file under `HOME`, and a module on an allowed `PYTHONPATH`, each printing a marker. Each marker is first
   shown to load without isolation on that exact interpreter, then shown absent with `-I` among `fixed_args`. An
   interpreter or version not present is reported as not run, never as passed. Control: remove `-I`.
10. Receipts. A grant-allowed file mismatch leaves one `allow` event naming the definition and run, and a
    correlated refusal in state `mismatch`. A check by `tool.check` has no run id or match state. Failure to
    append the required event prevents launch. Compare the definition and program digests with independently
    computed values from the registration fixture. Use fresh synthetic markers for literal, path and caller
    arguments. Construct a synthetic credential-shaped caller argument at test time and include it among
    the markers. Keep the value out of source and test diagnostics. Compare the exact launch vector in the
    fixture. Check both counts, file positions, refs, modes, stage and state in the receipt for an empty
    suffix, multiple arguments, an early refusal before vector construction and a refusal after construction.
    Distinguish null counts from zero.
    Inspect stored execution records, grant rows, audit payloads, refusal details, `exec.receipt` and `exec.runs` for both successful
    and refused calls. Require absence of the markers, copied program or reference to its bytes, caller hashes
    and individual argument hashes. The registry record keeps the program definition by design and is outside this check. Controls mark `matched` at the policy decision, persist a marker or
    its digest, or record a zero count before building the vector. Each must fail its own assertion.
11. Malformed state. A malformed, null or unknown-version `program`, a non-`exec` source, a bad content ref or digest,
    an unsafe path and an argument list one over each size limit are refused at registration and again at run time when
    written straight to storage, whatever policy answers. Controls: read a malformed `program` as absent; default
    `extra_args` to `"append"`; remove one size limit. A program with `extra_args` `"append"` and no file element is
    refused at registration and at run time, and the same literals under `"none"` register and run. Control: accept a
    flag-only `"append"` row; the refusal arm goes red.

The implementation stores `program` in the registry row's existing properties and adds no grant or policy column. Its
receipt fields may need a migration, numbered when the change is written. Before release it confirms that no stored row
already carries a `program` property; if any does, the key is renamed before this ships rather than giving old rows a
new meaning. Program rows stay refused until ADR-181 Amendment 14's staging is implemented.

## Amendment 9 (2026-11-14): `tool.call` runs a registered tool, and an `mcp:` source runs only through a mount

**Status: Accepted 2026-12-03 (#7195).** It adds one
verb, `tool.call`, adds `tool.call` to the `caller_verb` values of Amendment 6's decision event, adds one event kind,
`tool_called`, puts Amendment 8 item 6's registry id and definition digest on the decision event of a call (item
2), and adds counted grants. It does not change the status of the base ADR or of earlier amendments.
Issues #6589, #6590 and #6606.

### Problem

The pack decides whether an actor may call a tool, and nothing in it runs one. An agent that finds a tool with
`tool.suggest` leaves the request, calls the tool through its own client, and depends on a separate hook to ask
`tool.check` first. The decision and the call happen in two places, so a call cannot sit in a `|` chain and nothing
records that the decision and the call belong together. An approver can grant a time window and nothing narrower,
such as a single call.

### Decision

1. **Signature.** `tool.call(tool, args)` runs one registered tool for the authenticated caller. `tool` is resolved
   exactly as `tool.check` resolves its `tool` argument: a registry row id, an id prefix of at least eight
   characters, or a name among the namespaces the caller can read (Amendments 1 and 5). `args` is a JSON object and
   defaults to empty. Any other argument is refused, and the error names the accepted ones. `args` may hold a
   `namespace` key only when it names the call's own namespace: the verb registry reads that key as the target's
   routing key, so another value would run the target in another namespace under a decision made in this one, and
   the call is refused at step 1. No key of `args` selects the actor: the target runs under the caller's identity
   (item 5). There is no `actor`
   (the actor evaluated is always the caller), no `timeout_s` (item 8) and no `scope`: a policy row with a scope
   (Amendment 4) is never consulted for `tool.call`, as for a `tool.check` that names no scope.

2. **Decision first.** The decision is computed by the same function as `tool.check`, which appends Amendment 6's
   `tool_check_decided` event with `caller_verb` `tool.call`. A `deny` or `ask` refuses the call before anything
   runs, and the error carries the decision object `{decision, source, id}`, so the caller can file `tool.request`
   with it, and the decision event's id (item 11). An unregistered name is refused with `ask` from `default`, as
   `tool.check` answers it. That function returns a decision only after its event is written, and a failed append is
   an error, so a decision whose event cannot be written, `allow`, `deny` or `ask` alike, refuses the call with the
   store's error in place of the decision object: nothing is dispatched and no use is spent, as `exec.run` refuses
   before launch today. For `tool.call` the event also
   carries the registry id and definition digest of the row `tool` resolved to, the two fields Amendment 8 item 6
   names, so every dispatch, whatever the tool's `side_effect`, follows a durable record naming the actor, the tool,
   the registry row and the decision.

3. **Effective side effect.** The default decision depends on `side_effect`, and a row's `side_effect` is whatever
   its registrant wrote. `tool.check` and `tool.call` therefore both decide with the stricter of the row's value and
   the target's own class. For `khive:<pack>` the target is `read` only when the gate's operation classification
   (ADR-018) lists the verb as a read. For `mcp:<server>` it is `read` only when the mount's configuration lists the
   tool with effect `read`. A target with no class (an unclassified verb, a server with no mount) counts as `write`.
   Other sources keep the row's value. A row that claims `read` for a mutating target is decided as `write`, so it
   gets `ask` from `default` instead of `allow`. This changes `tool.check`'s answer for such rows only, so the answer
   `tool.check` gives is the one `tool.call` acts on.

4. **Dispatch by source, and the target is closed.** Dispatch happens only after an `allow`:
   - `khive:<pack>`: the verb whose name is the row's name. A row named `tool.call` is refused, so a call cannot
     dispatch itself. A row naming a verb a loaded pack serves only as an internal handler (a subhandler, which the
     MCP wire refuses by name) is refused with `verb_not_served`, so `tool.call` reaches no verb the wire refuses.
   - `mcp:<server>`: the verb `<server>.<tool>` of the mount whose configured name is `<server>`, where `<tool>` is
     the row's name, or the row's name itself when it already begins with `<server>.`. A mount is named by its
     configured name and by nothing else: no row, grant or argument can create a mount, change its command or
     arguments, or supply its credential. With no mount of that name the call is refused with
     `mount_not_configured`, and the error names the server and the `mounts` configuration key. A tool missing from
     the mount's pinned catalog is refused with `tool_not_in_catalog`, and the error names the mount. Neither
     refusal falls back to another mount or to a native verb of the same name.
   - `exec:<path>`: refused, and the error names `exec.run`. That verb needs a tree and the sandbox, and it already
     applies this decision.
   - `skills:<dir>` and any other source: refused, and the error names the source. A skill is instructions, not a
     callable.

   `tool.ingest(source="mcp")` names each row by the bare tool name, and a name is unique in a namespace
   (Amendment 5), so two servers that expose the same tool name cannot both be ingested into one namespace under
   it. The second is registered with `tool.register` under the qualified name `<server>.<tool>`, which the rule
   above dispatches as named.

5. **The gate still applies, and `tool.call` never widens it.** The target verb is dispatched through the verb
   registry under the caller's identity, so the ADR-018 gate checks it exactly as it checks a direct call, with the
   target verb's name and arguments. The target also runs in the call's own storage scope: with no `namespace` in
   `args` (item 1), it reads and writes the namespace the call was made in, with the call's read set, and nothing
   is added to the target's arguments. `tool.call` reaches only what the caller could call directly. Tool policy
   narrows that and adds nothing. `tool.call` itself is classified as a read at the gate: it writes its own record
   (item 9) and the use of the caller's own grant (item 7), and any other write it causes is the target verb's,
   gated as that verb. A caller denied writes can therefore call a `read` khive verb through `tool.call`, and the
   gate refuses it a write verb on the inner dispatch. Mounted verbs are absent from the gate's classification, and
   a restricting gate denies an unclassified verb, so such a caller reaches no mounted tool by either path.
   Classifying mounted verbs by their pinned effect is an ADR-018 decision outside this amendment.

6. **Order of checks, and the refusal each one gives.**
   1. Arguments (item 1): `invalid_input`, and nothing is recorded.
   2. The decision (items 2 and 3), including counted grants: `deny` or `ask` with the decision object and the
      decision event's id. The decision event is recorded, and a failed append of it refuses the call here with
      the store's error, whatever the decision (item 2).
   3. The source (item 4): `exec.run` named, the source named, `mount_not_configured` or `tool_not_in_catalog`.
      Catalog membership is read from the mount's current catalog snapshot.
   4. The use of a counted grant (item 7): `grant_spent`, or `counted_grant_not_admitted` for a target that
      decides its own grant.
   5. Dispatch: the ADR-018 gate on the target verb refuses as the gate refuses; for a mounted verb the mount then
      checks that its persisted pin generation is current immediately before forwarding (`tool_error` with reason
      `catalog_drift`), and the call itself can end in `tool_error`, `tool_timeout`, `tool_malformed` or `mount_down`.

   A refusal at steps 1 to 3 spends no use. At step 4 no use is left to spend. From step 5 on, the use is spent,
   including when the gate or the pin check refuses.

7. **Counted grants.** `tool.grant(id, expires_in_s, uses, note)` takes an optional `uses`, a positive integer,
   stored on the grant as `uses_left`. Amendment 7's activity test gains one term, in its one home: `uses_left` is
   null or greater than zero. So `decide`, the by-actor lookup and the by-id entry agree on whether a counted grant
   is live, and the by-id entry keeps its signature. A call decided `allow` from a counted grant consumes one use
   before dispatch, in one writer unit that calls the by-id entry on the writer it was handed and, when the entry
   answers `true`, decrements `uses_left` in the same unit. The unit passes the grant id the decision cited, the
   registration pin the step 2 decision was evaluated against (the registry row's id and definition digest that
   `tool` resolved to, never `None` for a resolved row, since a `None` pin makes a pinned grant read as not live),
   and `now` sampled once inside the unit after it is admitted to the writer. When it answers `false` (another call spent the last
   use, or the grant was revoked or expired after the decision), the call is refused with `grant_spent`, naming the
   grant id. Nothing is dispatched and the decision is not recomputed, so the call leaves exactly one decision
   event. A retry decides again, without that grant. A use spent on a call that then fails is not returned. A spent
   grant keeps status `granted` with `uses_left` 0, is not live, and further calls need a new request.

   This unit is a new `atomic_unit` caller, and the implementation adds it to ADR-091's write-transaction audit
   table. `exec.run` also runs on a decision, so it consumes a use from a counted grant the same way before it
   starts the sandbox; without that, a grant of one use would allow any number of runs. `tool.correct_source`
   spends a use the same way, inside its own write transaction
   ([Amendment 13](#amendment-13-2026-12-01-correcting-a-source-in-place-and-restoring-a-retired-registration),
   Who is authorized); `tool.restore` spends none yet and refuses a counted grant (Amendment 13, the correction to
   its acceptance arm 14). `exec.run` consumes after its
   pre-launch checks pass (the policy decision, Amendment 8 item 4's program checks and ADR-181's other preflight
   checks), so a run refused before launch spends no use, and a use spent on a run that then fails, before or after
   its process starts, is not returned. A verb that admits on a decision and spends no use refuses an allow from a
   counted grant; the git verbs do. A target that decides a grant on its own name, a git verb,
   `tool.correct_source` or `tool.restore`, spends or refuses a counted grant itself, so `tool.call` under a counted
   grant refuses such a target at step 4 with `counted_grant_not_admitted`, before any use is spent: a use spent
   there would be charged twice, or spent on a call the target then refuses. A grant decision sets the count:
   `tool.grant` on a denied request takes the `uses` that call passes, and a grant without `uses` is uncounted,
   whatever count the request held before. `tool.check` reports
   `uses_left` for a counted grant and consumes nothing. Argument-bound grants, the other form #6606 names, are not
   part of this amendment: they need the grant predicate and `tool.check` to take the call's arguments, and a
   counted grant already lets an approver allow a single call.

8. **Result and limits.** The target's result is the op's result, unchanged, so the call chains with `|` and
   `$prev`. `tool.call` truncates nothing and adds no limit of its own. The limits that apply are the dispatched
   path's, and each refuses the call rather than shortening the result. A mounted call is bounded by the mount's
   configured `timeout_ms` and by the 4 MiB frame bound in both directions. Today an oversized request is refused
   with `tool_error` and reason `request_too_large`, an oversized response with `tool_malformed` and reason
   `invalid_response`, and neither error names the bound. This amendment adds `limit_bytes` (4194304) to both
   errors' details and gives the response case its own reason, `response_too_large`; the mount still restarts after
   it, as it does today. A per-call timeout is not part of this amendment: the mounted dispatch path takes no
   deadline from its caller, and a timeout wrapped around the dispatch from outside would drop it before its ADR-018
   audit row is written.

9. **Record.** Each call that is allowed at step 2 appends one `tool_called` event to the caller's namespace event
   log: `{actor, tool, registry_id, source, target_verb, decision_source, decision_id, uses_left, outcome,
   error_class, error_reason}`. `outcome` is `ok`, `refused` (a refusal at step 3 or 4, or at step 5 by the gate or the
   pin check), `failed` or `unknown` (item 10). A refusal at step 3 or 4 records `refused` whatever the tool's
   effect, so a `read` tool refused at step 3 records `refused`; item 10's `failed` for a `read` tool covers only the
   ends item 10 names. `decision_source` and `decision_id` are the decision object's `source` and `id`
   (item 2): the deciding grant or policy row id, or null for a default. That is not the id of the decision event; a
   refusal at step 2 reports the event's id as `decision_event_id` (items 2 and 11). The event carries neither the arguments nor the result.
   `error_reason` is text the dispatcher writes itself, from a closed set per `error_class`, with only identifiers
   the call already records, such as the grant id or the mount name; it never holds a body, a message or stderr from
   the mount, the server or the tool. The set is this list and nothing else:

   - a refusal at step 3: `not_registered` (an `allow` from a grant or a policy on a name with no registry row),
     `calls_itself`, `verb_not_served` (a `khive:<pack>` row whose verb that pack does not serve, by the rule item 3
     classifies with, or no loaded pack serves, or a loaded pack serves only as an internal handler, item 4),
     `mount_not_configured`, `tool_not_in_catalog`,
     `use_exec_run` (an `exec:` row) or `source_not_callable` (any other source), each with `error_reason` null;
   - a refusal at step 4: `grant_spent` or `counted_grant_not_admitted`, with `error_reason` null;
   - a spend at step 4 that fails in the store: outcome `failed`, `spend_failed` with the error's kind from the
     `target_failed` list below. The spend rolled back and nothing was dispatched, so `target_verb` is null, and the
     caller gets the store's error. When this record cannot be written either, the decision event is the call's
     only record and no receipt is reported;
   - a refusal by the gate at step 5: `permission_denied` with `gate_denied`, or `gate_unavailable` with
     `gate_unavailable`;
   - an error from a `khive:` target: `target_failed`, with the error's kind: `invalid_input`, `not_found`,
     `unknown_verb`, `domain_error`, `storage`, `secret_detected`, `audit_obligation`, `internal` or `other`;
   - an error from a mounted target: the class and reason the mount's error carries, both constants of the mount
     client: `tool_error` with `mount_down`, `mount_busy`, `caller_cancelled`, `credential_unavailable`,
     `request_too_large`, `invalid_arguments`, `configured_tool_missing`, `catalog_drift`, `catalog_unavailable`,
     `transport_closed` or `foreign_error`; `tool_malformed` with `invalid_response` or `response_too_large`; `tool_timeout` with
     `deadline_exceeded`.

   The tool pack holds the list as one constant, and a pair outside it is refused as a failed append is.
   The event is written through the same event store as `tool_check_decided`,
   the whole record passes the same secret check as Amendment 6 applies before the append, and a hit refuses the
   append the same way a failed append is refused (item 11). It takes the same ADR-168 class, `age_archivable`. A refusal at step 1 records nothing, and a
   refusal at step 2 leaves only the decision event. A call whose `tool_called` append fails after dispatch has no
   such event, and its decision event is its record (item 11).

10. **Ambiguous outcome.** A mounted call is sent once its request has been written to the server. A mutating
    call that ends after that point may have been applied (docs/packs/mounts.md), so its outcome is `unknown` when
    it ends in `tool_timeout`, in `transport_closed` (the server's output closed before the reply), or in
    `invalid_response` or `response_too_large` (a reply that is oversized or does not parse). An end before the
    send records `failed`: `mount_down`, a timeout that expired while the call was still queued, and
    `request_too_large`. A refusal by the pin check (`catalog_drift`) also comes before the send, and records
    `refused` (item 9), with its receipt id in the error's details (item 11). A catalog refresh that fails
    before the pin check keeps the refresh's own class and reason (`transport_closed` when the server's output
    closes, for one) and records `failed`. A call whose host cannot read the mount's stored catalog ends before
    the send with `tool_error` and `catalog_unavailable` and records `failed`: `catalog_drift` is the pin check's
    reason alone. Any other end after the send records
    `failed`, which says only that the server answered with an error; it says nothing about what the server did
    before answering. The use is spent either way. For `unknown`, the caller gets the mount's error with
    `outcome: "unknown"`, and, when a counted grant allowed the call, the grant id and `uses_left` in its details,
    and the `tool_called` event records `unknown`. `tool.call` never retries, and a retry by the caller is a new
    call that needs a live grant or another decision. Any of these ends on a tool whose effect is `read` records
    `failed`.

11. **Receipt.** A call's receipt is its `tool_called` event (item 9). `tool.call` mints that event's id before
    dispatch and writes the event under it. The op's entry in the request response carries the id beside `result`,
    as `receipt: {"kind": "tool_called", "id": "<event id>"}`, and `result` stays the target's result unchanged
    (item 8), so `|` and `$prev` chain as before and `$prev` never resolves to the receipt. A caller reads the
    receipt back with `get(id=<receipt id>)`, which already reads an event by its id. `list` returns a
    `tool_called` event only within the namespaces the caller's reads reach (ADR-007 Rule 3b), so a caller outside
    the calling namespace finds none by listing. `get` resolves an id without a namespace check, for this event as
    for every record (ADR-007 Rule 2), so a caller who holds a receipt id reads that event in any namespace; the
    event carries no arguments and no result (item 9). A refusal at steps 3 to 5
    is recorded too (item 9), so its error details carry the same id as `receipt_id`. A refusal at step 2 writes no
    `tool_called` event, so its error details carry the decision event's id as `decision_event_id`, beside the
    decision object, and `get` reads that event back. When the decision event's own append fails, no event exists,
    and the refusal's details carry no `decision_event_id` (item 2). A refusal at step 1 records nothing and carries
    neither id.
    The id is reported only once its event is written. If the append fails after the target ran, the result is
    still returned and the entry carries `receipt: null`: the allow is on record, the outcome is not. Its
    `advisories` name the failed append and carry the decision event's id, which `get` reads back (item 2). A call
    that has not been dispatched is never answered this way, since a failed append before dispatch refuses it.

    The request layer has no channel today from a handler to its op entry that bypasses `result`: `usage`,
    `reason` and `advisories` are added by the layer itself. The implementation adds one, for `receipt` only:
    `khive_runtime::op_receipt`, a per-operation slot the request layer scopes around each op and places on the
    op's entry after dispatch.
    A caller that dispatches through the verb registry directly, without the request layer, gets the result and no
    receipt. Its receipt is still in the event log, found by `list(kind="event", event_kinds=["tool_called"])`.

**Decision line: khive holds no sign-in for an `mcp:` source.** An `mcp:` tool runs only through a
deployment-configured mount. A mount's credential is the name of an environment variable, resolved in the daemon's
environment when the mount starts (the existing mount configuration rule refuses an inline value), and it is never a
value in the store. Rejected: a khive-held sign-in, such as an OAuth or token record per third-party server. That is a
store of third-party secrets, and the store takes none. Also rejected: a separate executor table keyed by source
prefix, with its own command or socket protocol (the sketch in #6590). That would be a second way to start and call
an external tool server beside mounts, without the mount's pinned catalog and digests. A host that already holds the
connectors' sign-in can serve as a stdio server and be mounted.

What this closes, and what it leaves open. It closes the host-session case only: the call through an already
authorized host session that is the deployment's own, as in a deployment with one owner. The host is mounted, and
every call that reaches the mount runs under that session. The gate therefore delegates the owner's full connector
authority, everything that session may do at that server, to every caller who passes the gate to the mount's verbs.
This amendment does not provide per-caller credential isolation. Where the host session belongs to one caller of a
shared deployment, so that a call must run under that caller's session and under no other caller's, nothing in this
amendment selects a credential by caller (next paragraph). That case stays open and needs the decision for the
hosted deployment.

The credential a mount starts with is the deployment's identity toward that server, and it is the same for every
caller whose call reaches the mount. Tool policy and the gate decide who reaches it; nothing about the caller selects
a different credential. A multi-tenant deployment that exposes a mount to its tenants is outside this amendment and
needs its own decision, made for the hosted deployment.

The credential's value appears in no audit row, event payload, error body or `tool.check` answer. `tool.call` has
no dry run; `tool.check` is the answer before a call. Acceptance item 12 names the test that holds this.

### What this amendment does not change

- A mounted verb stays directly callable as `<server>.<tool>`, and that path does not consult tool policy. The gate
  sees a dispatch from `tool.call` exactly as it sees a direct call, so no gate rule can refuse the direct path and
  leave `tool.call` open. Making tool policy mandatory for an actor needs the gate to know the calling verb, which is
  an ADR-018 decision outside this amendment.
- `tool.check`, `tool.request` and `exec.run` keep their responses, apart from `uses_left` (item 7) and the
  effective side effect (item 3).
- Amendment 7's by-id entry keeps its signature; its predicate gains the one term in item 7.

### Known rough edge

A use is spent when the gate refuses the inner dispatch (item 6, step 5), although that refusal could be known
before the spend. Asking the gate before the consume unit needs a way to evaluate the gate for a verb and its
arguments without dispatching it, and the verb registry has none: the gate is evaluated only inside dispatch.
Adding one changes the ADR-018 surface and is left out of this amendment. Until it exists, a counted grant is spent
even when the caller's gate would refuse the target verb.

### Acceptance for Amendment 9

1. A registered `read` tool with source `khive:kg` and name `stats` returns the same result through `tool.call` as a
   direct `stats()` call, and leaves one decision event (`caller_verb` `tool.call`) and one `tool_called` event with
   outcome `ok`, with no arguments or result in either.
2. A `deny` policy on the tool refuses `tool.call`: the error carries `{decision: deny, source: policy, id}`, nothing
   is dispatched, and no `tool_called` event exists. Control: the same call with the policy removed dispatches.
3. A `write` tool with no grant is refused with `ask` from `default`. After `tool.request` and `tool.grant` by another
   actor, the call dispatches.
4. A row that claims `read` for `delete` (source `khive:kg`) gets `ask` from `default` from both `tool.check` and
   `tool.call`. Control: a row that claims `read` for `stats` gets `allow`.
5. For an actor the gate denies writes: `tool.call` on the `stats` row returns its result; `tool.call` on a row for
   `create` with an `allow` policy is refused by the gate on the inner dispatch, and its `tool_called` event records
   `refused`.
6. An `mcp:` row whose server has no mount is refused with `mount_not_configured`, naming the server and `mounts`, and
   a counted grant on it keeps its `uses_left`. With a mount of that name whose pinned catalog holds the tool, the
   call returns the mounted tool's result. A tool outside the pinned catalog is refused with `tool_not_in_catalog`,
   naming the mount. A row named `<server>.<tool>` dispatches that verb, not `<server>.<server>.<tool>`.
7. `exec:` and `skills:` rows are refused, and the errors name `exec.run` and the source. A row named `tool.call` is
   refused.
8. A call with an argument other than `tool` and `args`, such as `timeout_s`, is refused, and the error names the
   accepted arguments.
9. A grant with `uses=1` allows exactly one call. Of two concurrent calls on it, exactly one dispatches and the other
   is refused with `grant_spent` naming the grant; the log then holds two decision events and two `tool_called`
   events, one `ok` and one `refused`. `tool.check` before and after reports `uses_left` 1 and 0 and consumes
   nothing. `exec.run` on a grant with `uses=1` runs once, and a second run is decided without that grant.
10. A mounted response over 4 MiB is refused with reason `response_too_large` and `limit_bytes` 4194304, and a request
    over 4 MiB with reason `request_too_large` and the same `limit_bytes`.
11. A mutating mounted tool that is still running at the mount's timeout, called on a grant with `uses=1`, gives
    `tool_timeout` with `outcome: "unknown"`, the grant id and `uses_left` 0, and its `tool_called` event records
    `unknown`. The same holds, each in its own arm, for a server that closes its output after reading the request
    (`transport_closed`), one that replies with an unparsable line (`invalid_response`) and one that replies with
    more than 4 MiB (`response_too_large`). Controls that record `failed`: a call on a mount that is down
    (`mount_down`), a call whose timeout expires while it is still queued behind another, and a `read` tool that
    times out after the send.
12. `tool_call_never_emits_the_mount_credential_value`: a mount whose credential variable holds a sentinel value.
    Across a successful call, a `deny`, a `mount_down`, a timeout and a `tool.check`, no event payload, no gate or
    mount audit row, no error body and no `tool.check` answer contains the sentinel. A mount failure whose error body
    carries the sentinel leaves no sentinel in its `tool_called` event, because `error_reason` is written from the
    closed set of item 9 and never copies the body.
13. Chaining: `tool.call(...) | get(id=$prev.id)` reads a record the called verb returned.
14. Receipt: the `receipt.id` on item 1's call, read with `get`, returns that call's `tool_called` event with
    outcome `ok`, and the call's `result` equals the direct call's. The `decision_event_id` on item 2's deny, read
    with `get`, returns its `tool_check_decided` event with `caller_verb` `tool.call`. The `receipt_id` on item 6's
    `mount_not_configured` refusal, read with `get`, returns a `tool_called` event with outcome `refused`, and so does
    the one on item 7's `exec:` refusal for a row registered with `side_effect` `read`, which is decided `allow` by
    default before the source refuses it. A caller whose reads do not reach the calling namespace lists no
    `tool_called` event from it, and `get` on item 1's receipt id still returns that event (ADR-007 Rule 2). Control:
    item 8's refusal at step 1 carries neither id.
15. Record before dispatch: on a `write` tool allowed by a grant with `uses=1`, an injected failure of the decision
    event's append refuses the call with the store's error and no `decision_event_id` in its details; the target
    records no call, `uses_left` stays 1 and no `tool_called` event exists. The same injection on a call a `deny`
    policy decides returns the store's error, not the decision object. With the failure injected on the `tool_called` append after dispatch instead, the
    target's result returns with `receipt: null`, the advisory names the failed append and the decision event's
    id, and `get` on that id returns the `tool_check_decided` event naming the actor, the tool, the registry id
    and `allow`. Control: the same call with no injected failure returns a receipt.
16. Identity: for an actor the gate denies writes, `tool.call` on a `create` row with an `allow` policy is refused by
    the gate on the inner dispatch when `args` names another actor, and when `args` names the call's own namespace;
    both `tool_called` events name the caller in the calling namespace. With `args` naming another namespace the
    call is refused at step 1, and no decision event and no `tool_called` event exist.
17. A counted grant of two uses on a `tool.correct_source` row: `tool.call` on that row is refused with
    `counted_grant_not_admitted` naming the grant, its `tool_called` event records `refused` with no `target_verb`,
    and `tool.check` still reports `uses_left` 2.
18. Internal handlers, on the MCP wire: `tool.call` on a `khive:comm` row naming `comm.cursor_get` (a read, allowed
    by default) and on a `khive:kg` row naming `kg.proposal_cleanup` under a counted grant of one use are each
    refused with `verb_not_served`, record `refused` with no `target_verb`, and `tool.check` still reports
    `uses_left` 1. Control: the wire refuses `comm.cursor_get` called by name.
19. Namespace: under a gate that denies the caller every request in `local`, `tool.call` with `namespace` `team-a`
    on a `create` row with an `allow` policy in `team-a` stores the created row in `team-a`, the gate decides the
    inner `create` in `team-a` with the target's own arguments, and the `tool_called` event is in `team-a`.
    Control: the caller's direct `create` in `local` is denied.

## Amendment 10 (2026-11-14): correcting an existing registration

**Status: Accepted 2026-11-14 (#6616).** Refs #6597. This qualifies the Decision's existing-name
behavior and Amendment 5 item 2 for `tool.register`. It leaves `tool.ingest` and
the grant pin predicate unchanged. The network, executable and program
declaration rules keep their content and their governing amendments' status;
item 4 checks them against the corrected row as a whole. The statements of the
old existing-name contract are listed at the end with what happens to each.

1. **Supplied fields correct the same row.** A public registration resolves the
   name in the request's write namespace. A live existing row keeps its UUID,
   name spelling, namespace, creation time, `registered_at` and unrelated
   properties. Nonnull supplied `description`, `side_effect`, `trust` and
   `schema` replace those fields, subject to items 4 and 5. On every existing
   row, a supplied nonnull `source` or `kind` that differs from the stored
   value is refused; equal values are not changes. A different source or kind
   is registered under a new name, for the reason in item 4. Schema replacement
   is whole-object, including nested members; `{}` stores an empty object.
   Omitted and null fields preserve stored values. Incoming field validation
   remains in force, and creation retains its current defaults. Tags are
   part of the row: a supplied tag the row does not carry is added, no stored
   tag is removed, and a call whose supplied tags are all stored leaves them
   as they are. Capability links are not part of the row and are only added.
   No removal operation is introduced.
   A stored schema or description therefore cannot be cleared: a correction
   can replace the schema with `{}`, a description must be a nonempty string,
   and omitting either field or passing null keeps the stored value.

2. **The result distinguishes row outcomes.** Creation returns `created:true`,
   `updated:false`, `unchanged:false`. An existing row correction returns
   `created:false`, `updated:true`, `unchanged:false`. An equal row returns
   `created:false`, `updated:false`, `unchanged:true` without advancing its
   revision or update timestamp. A call that adds a tag and changes nothing
   else is a correction: it returns `updated:true` and advances the revision.
   These flags concern the registry entity only: a call can still add
   capability links or repair indexes when its row is unchanged, so a call
   that adds only capability links returns `unchanged:true`. The existing
   `tool` and `capabilities` fields remain.

3. **Updates retain the registration and grant safeguards.** The same update
   rule applies after a concurrent first-registration claim loses. Existing
   derived-ID uniqueness, legacy-ID selection and tombstone refusals remain.
   In particular, [Amendment 5](#amendment-5-2026-09-25-uniqueness-by-name-is-held-by-the-store-not-by-a-lookup)
   item 5 and acceptance arms 39 and 41 keep a soft-deleted registration's
   ASCII-folded name reserved in its owning namespace, for both derived and
   legacy minted IDs. Updates compare the read snapshot and use a guarded
   replacement; a stale snapshot refuses
   before adding capability links. Secret checks and kind validation apply to
   the correction, and changed descriptions are reindexed. Index or event
   repair after a surviving claim remains repeatable. Each text or vector
   publication compares the captured entity revision with the live row in the
   same writer transaction as its index changes. A stale repair refuses with
   the surviving entity ID and cannot overwrite a newer index. Repair itself
   does not advance the entity revision.

   The public base delete surface refuses a tool registry row, including hard
   deletion of a live row or tombstone; atomic requests and canonical
   changesets preserve that refusal. A soft-deleted registry name remains
   reserved under Amendment 5, so registration cannot replace its definition.
   This amendment introduces no public purge or revival route. This clause
   covers the public verb surface only. Direct Rust or store maintenance runs
   with the embedder's trust, outside this public-verb ownership boundary, and
   must not be described as preserving that reservation after a privileged
   purge.

   The grant-definition digest includes Amendment 1's `source`, `side_effect`,
   `trust` and `schema`, plus the conditional declaration inputs specified by
   ADR-181 Amendments 13 and 14 and Amendment 8 of this record: `network`,
   `executable_digest` and `program` join the canonical inputs on rows carrying
   their respective keys. An absent declaration key is omitted, not inserted
   as null, preserving the original four-input bytes on rows without those
   keys. These extensions retain their governing amendments' applicability
   and implementation requirements. A changed input changes the computed
   digest and an old grant no longer matches; its persisted status and pin are
   not rewritten. Metadata or capability changes leave the digest unchanged.
   Restoring an earlier schema can make the old grant active again when all
   its other pinned inputs match and the grant is otherwise active. Source and
   kind corrections are refused. Tightening `side_effect` or `trust` cannot be
   reversed to the earlier, looser value through `tool.register`, because item
   5 refuses that restore. A nonmatching grant still falls through to policy
   and default; this is not permanent revocation.

   An admitted correction that changes a digest input appends exactly one
   event of kind `tool_registration_changed`, verb `tool.register`, substrate
   `event`, with the authenticated actor, in the namespace of the row it
   changes: the request's write namespace, where item 1 resolves the name.
   Its typed data is `{actor, id, digest_before, digest_after}`: the authenticated actor,
   the registry row's UUID, and the same full canonical per-row grant-definition
   digest before and after the correction, including any applicable conditional
   declaration inputs. The event does not use a separate four-field digest or
   carry field values. It goes through the same event store as Amendment 6's
   `tool_check_decided`, and `actor` passes the same ADR-115 credential gate
   before the correction is applied. The append is part of the guarded
   replacement: a failed append refuses the correction and leaves the row
   unchanged. A correction that changes only metadata, tags or capabilities,
   and an unchanged registration, append none. The generic dispatch `Audit`
   row for `tool.register` records the call, not which row changed or how its
   digest moved. The class's ADR-168 retention class is `pinned_while_referenced`;
   its referent is the registry row and its terminal condition is that row's
   deletion. The digests are unkeyed over short inputs; because the event lives
   in the row's namespace, its readers can already read the row it describes.
   Who may correct a row is decided where creation is decided, by the Gate on
   `tool.register` in that namespace; an explicit namespace argument behaves as
   it does for creation.

4. **The corrected row is validated whole and keeps its source and kind.**
   Before the guarded replacement, the row that would result (stored fields
   with the supplied ones applied) is checked against the declaration rules
   for `network`, `executable_digest` and `program`
   ([ADR-181 Amendment 13](ADR-181-exec-verb-sandboxed-run.md#amendment-13-2026-10-21-an-outbound-network-declaration-on-exec-registrations)
   Decision item 1, [ADR-181 Amendment 14](ADR-181-exec-verb-sandboxed-run.md#amendment-14-2026-10-21-the-executables-bytes-the-macos-build-and-the-resolver-socket-for-networked-runs)
   items 1 and 2, and Amendment 8 of this record), not only the supplied fields.
   Every existing row refuses a supplied nonnull `source` or `kind` that differs
   from storage, whether or not the row carries any declaration. This includes
   plain `exec:` rows, `mcp:` and other non-exec rows, changes between executable
   paths, and changes into or out of an `exec:` source. The refusal names
   `source`, `kind` or both and directs the caller to register a different
   source or kind under a new name. No part of the correction or its capability
   additions is applied, and no `tool_registration_changed` event is appended.

   `tool.check` can allow a name through the `read` default or a name-keyed
   policy without a grant. Those allows are not pinned to the definition;
   only grants are. Changing an established name's source or kind could
   therefore retarget what other callers already trust even when there are no
   policy or grant rows. The refusal has no reference-presence exception and
   applies to every caller. Rows with `network`, `executable_digest` or
   `program` are included in this same rule: their declarations cannot be
   carried to a different binary, server or kind. A passed `network`,
   `executable_digest` or `program` that differs from the stored value is still
   refused as those amendments say; this amendment adds none of the three to
   the correctable fields.

   [Amendment 13](#amendment-13-2026-12-01-correcting-a-source-in-place-and-restoring-a-retired-registration)
   adds `tool.correct_source`, which corrects `source` in place under its own conditions;
   `tool.register` still refuses a differing source.

5. **A correction cannot loosen the definition.** `tool.check` resolves by
   name, so a correction to an existing row changes the default answer every
   caller of that name receives. A correction that moves `side_effect` to a
   less strict class, or `trust` to a more trusted origin, is refused, and the
   reason names the field, the stored value and the passed one. The orders are
   the Decision's own listings: `side_effect` from `read` (least strict, the
   only class the default allows) through `write` and `egress` to
   `irreversible`, and `trust` from `first_party` (most trusted) through
   `marketplace` to `external`.

   A changed, supplied nonnull field also has a conservative floor when its
   stored value is absent, null, non-string or unrecognized. Such a
   `side_effect` refuses `read` and permits `write`, `egress` or `irreversible`;
   such a `trust` permits only `external` and refuses `first_party` and
   `marketplace`. The refusal names the field and a fixed classification of
   the stored state, without echoing arbitrary legacy content. The trust floor
   is a correction rule, not a trust-based default decision: the default
   decision uses `side_effect`. Omitted or null fields and unrelated
   corrections preserve unknown stored values rather than initialize them;
   incoming enum validation is unchanged.

   A looser definition is a new registration under a new name. Moving a known
   field toward the stricter end, and other correctable fields allowed by
   items 1 and 4, corrects in place. The registry row records no registrant, so
   no caller is exempt.

### Statements of the old existing-name contract

- ADR-180 Decision, "re-registering an existing name returns the existing object
  and links any new capabilities without changing its properties": scoped to
  `tool.ingest` by the pointer under the Decision; `tool.register` follows this
  amendment.
- ADR-180 Amendment 5 Context, the same sentence quoted: kept as the record of
  what Amendment 5 addressed. Its acceptance arms 37, 38 and 41 still hold: the
  existing row keeps its id and reports `created: false`, while a matching
  tombstone refuses under item 5 and acceptance arms 39 and 41.
- ADR-180 Decision acceptance arms 1, 2 and 8: still hold as written. Arm 1's
  second call returns the same id with `created: false`, and arm 8 is
  `tool.ingest`.
- ADR-180 Amendment 8 item 3, "Re-registering an existing name returns the stored
  row unchanged": rewritten by item 4 for correctable fields. A differing
  `program` remains refused, as does a differing source or kind on every
  existing row, including one carrying `program`.
- ADR-181 Amendment 13 Decision item 1, "Re-registering an existing name keeps
  the stored row unchanged": rewritten. A passed `network` follows Amendment 14
  item 2; the other supplied fields follow items 1, 4 and 5.
- ADR-181 Amendment 14 item 1, "Re-registering an existing name never changes the
  stored row", and item 2, "the existing row is returned unchanged as today":
  rewritten for `tool.register`. The refusal of a differing `network` or
  `executable_digest` stands. Source and kind are immutable on every existing
  row, including rows carrying either declaration.
- The test `re_registration_keeps_the_approved_object_and_definition`, cited by
  ADR-181 Amendments 13 and 14 as proof of the old contract, is replaced by
  `re_registration_updates_definition_and_invalidates_only_mismatched_grants`.

### Acceptance for Amendment 10

- `register_updates_supplied_fields_and_preserves_identity` adds a schema to an
  existing registration, replaces nested schema members, and observes the
  updated row and description through public readers. Omitting the update or
  merging the old nested schema must fail its stored-value assertions.
- `register_equal_and_omitted_fields_preserve_the_stored_row` pins equal,
  omitted and null behavior, including source and kind, with additive-tag and
  capability controls. Applying creation defaults to an existing row must fail
  this test.
- `re_registration_updates_definition_and_invalidates_only_mismatched_grants`
  changes schema, `side_effect` and `trust` independently through registration
  and checks the real grant consumer and reapproval. Schema changes and
  restores in either direction. `side_effect` and `trust` start from a looser
  stored value, are tightened, and their restore to the looser value is refused
  with the grant left inactive. Source and kind changes are refused with the
  original row and grant meaning intact.
- `concurrent_register_claim_loser_applies_its_supplied_definition` and
  `concurrent_registration_updates_refuse_a_stale_snapshot_before_linking`
  exercise both the claim-loser path and a competing update using permitted
  corrections. Skipping the losing caller's correction or replacing the
  guarded update with an unguarded one must fail the corresponding behavioral
  assertion.
- `register_digest_input_change_appends_one_registration_changed_event` corrects
  each admitted digest input on a row another actor registered and reads
  exactly one `tool_registration_changed` event per correction, carrying the
  correcting actor, the row id and the full before/after grant-definition
  digests, and no field value. Conditional declaration inputs follow their
  governing amendments' acceptance requirements. A description-only correction
  and an unchanged registration append none, and a refused correction leaves
  neither a changed row nor a correction event.
- `register_correction_refuses_source_or_kind_change_on_existing_rows` stores
  plain `exec:` rows, `mcp:` rows, rows carrying `network` with
  `executable_digest`, and rows carrying `program`. Source changes to another
  executable and into or out of `exec:`, kind changes, and both together are
  refused naming the differing fields and the new-name remedy. The row,
  capabilities, grants and correction events remain unchanged, including when
  the call requests new capability links or another actor makes it. Equal,
  omitted and null source/kind values remain admissible. Restoring the former
  declaration-only condition must fail the plain-row refusal arm.
- `register_correction_refuses_loosening` moves `side_effect` to each less
  strict class and `trust` to each more trusted origin on a row another actor
  registered: each call is refused naming the field, with the row unchanged and
  no `tool_registration_changed` event. Tightening either field succeeds and
  appends one event (control). Dropping the order check must fail it.
- `register_correction_applies_conservative_unknown_policy_floors` covers
  absent, null, non-string and unrecognized stored values. It refuses `read`
  for unknown `side_effect` and `first_party`/`marketplace` for unknown `trust`;
  `write`/`egress`/`irreversible` and `external`, respectively, succeed. Public
  reads and event queries verify the full stored result, digest and event on
  success, and unchanged state with no correction event on refusal. Omitting
  those fields, passing null or correcting unrelated metadata preserves the
  legacy values. Restoring the absent/non-string skip and the unknown-string
  skip independently must fail the corresponding refusal assertions.
- Existing namespace, retired-name and ingest tests retain their contracts;
  Amendment 5 acceptance arms 39 and 41 retain the same-name tombstone
  refusal for derived and legacy IDs. `refused_registration_updates_preserve_rows_and_capabilities`
  checks refusal against a populated registration before and after the call.
- A populated historical registry tombstone followed by `tool.register` of
  the same name with a different source is refused without changing the row,
  policies, grants or capability links. Use a legacy minted ID for the control
  that omits the matching-tombstone refusal, so an independent derived-ID
  claim refusal cannot mask its effect; it must fail the registration-refusal
  assertion after the fixture is ready.
- A live registry row and a registry tombstone, each with a matching policy,
  reject public hard deletion. A subsequent same-name source replacement is
  also refused, preserving the original rows, policies, grants and capability
  links. Exercise ordinary and atomic delete requests; canonical changesets
  use the same guarded atomic preparer and retain its refusal. Independently
  removing each public deletion guard must fail its declared refusal
  assertion. Each control requires a nonzero passing baseline and an actual
  behavioral failure, not a compilation, setup, timeout or selection failure.
- `unchanged_registration_cannot_overwrite_newer_search_document` pauses an
  equal registration before repair, completes a newer description update, and
  verifies the actual text document and search results remain current.
- `claimed_entity_reindex_preserves_newer_vector_publication` pauses a prepared
  vector, publishes a newer revision, then verifies its vector bytes and ANN
  log remain unchanged. Removing either publication guard must fail the
  corresponding index-preservation assertion; the vector control retains its
  prepublication pause. Existing index-failure/retry behavior remains covered.

## Amendment 11 (2026-11-14): retiring a tool registration

**Status:** Accepted 2026-11-14 (#6623).

`tool.unregister(tool, namespace)` retires one Tool registry entity in the selected write
namespace. It accepts the live registry's name, full UUID or unambiguous UUID prefix; the exact
owning name or full UUID also identifies an already-retired row for retry. A visible foreign
registration, capability or ordinary project is not a retirement target. Normal namespace
authorization applies. Generic KG mutation of registry rows remains refused.

The first successful call soft-deletes the entity and advances its version while preserving its
identity, properties, tags and creation history. Capability concepts and `implements` edges stay
stored. List, describe and suggest exclude the retired registration through their live-entity
checks. Retirement neither uninstalls an executable nor creates a universal deny rule.

Authorization rows change in the same transaction as the entity:

| Row                                                                                                                                               | Change                                                                                |
| ------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| Live policy in the selected namespace, with a byte-exact stored tool label equal to the registration's canonical name and no `*` anywhere         | Set the existing deletion time and actor, across all actor labels.                    |
| Non-revoked grant in the selected namespace, pinned to this registry UUID                                                                         | Set status to `revoked` and stamp the decision time, actor and fixed retirement note. |
| Unpinned grant in the selected namespace, with both pin fields null, a byte-exact non-pattern name, and status `requested`, `granted` or `denied` | Make the same terminal transition to `revoked`.                                       |
| Every other row                                                                                                                                   | Preserve it unchanged.                                                                |

The last row includes wildcard and prefix policies, case-distinct labels, already-revoked grants,
other registry UUIDs and every other namespace. A foreign grant pinned to the retired UUID remains
stored unchanged but is inactive because its registration is no longer live; it is not reported as
revoked. A foreign same-name registration is an independent identity. Pin, scope, reason, request
time, expiry and prior invalidation evidence are preserved when a local grant is revoked. A name
containing a literal `*` does not authorize retirement of a pattern with those same bytes.

The runtime retirement boundary validates the captured entity's namespace, registry kind and tag,
then applies a version/time/deletion-marker compare-and-set and the two prepared companion UPDATEs
inside one `atomic_unit`. A stale entity or either failed statement returns the transaction's outer
error, rolling back all three domains. Clocks, actor labels, serialization, token validation and
statement preparation precede writer admission. The retirement time is the later of the
current time and one microsecond after the registration's last update. The registration,
policy deletions and grant decisions share that time. An exhausted timestamp is refused
before any write ([#6707](https://github.com/ohdearquant/khive/issues/6707)). Existing grant
decisions still revalidate their captured registration inside the applying writer, so a prepared
decision cannot bind a registration retired before that decision commits.

After confirmed commit, existing entity deletion cleanup attempts FTS removal, vector removal for
each registered model, and the lifecycle event. Failures are reported as postcommit degradations;
they do not change the committed retirement into a rollback. The result contains `id`, `full_id`,
`retired`, `name_retired`, `policies_retired`, `grants_revoked` and `post_commit_degradations`. The
two counts describe rows changed by this transaction, not all rules that might still affect the
name. `name_retired` is true on both the retiring and the already-retired answer: the name cannot
be registered again in that namespace.

A recognized tombstone returns `retired:false`, zero counts and no cleanup attempt. In particular,
it does not change policies or requests created after the original retirement. An unknown target
refuses. Registration and ingest retain their refusal to revive a retired name, and the generic
`restore` refuses a registry row as the other generic mutations do, so no verb restores a retired
registration and the policies and grants its retirement changed stay retired. Surviving broad
policies or later requests can still decide an unregistered name under the ordinary policy rules.

[Amendment 13](#amendment-13-2026-12-01-correcting-a-source-in-place-and-restoring-a-retired-registration)
adds `tool.restore`, which gives a retired registration back its identity and reinstates none of
the policies or grants its retirement changed.

### Acceptance for Amendment 11

1. Actual register, request, grant and unregister calls prove entity retirement, exact local row
   counts, preserved history, inactive discovery and a surviving searchable registration.
2. Populated namespace, actor, case, embedded-NUL, wildcard, prefix and registry-ID controls prove
   the literal selection boundary and unchanged shared authorization rows.
3. A real foreign pinned grant remains byte-identical while the actual foreign `tool.check` no
   longer answers from it; a foreign same-name registration remains usable independently.
4. Existing local unpinned requests and denied/granted rows become terminal, while unrelated and
   already-revoked rows stay unchanged.
5. Owned live reference forms work; foreign and nonregistry targets refuse. Tombstone retry leaves
   newly created policies and requests unchanged, and register/ingest cannot revive the target.
6. Separate failures in each companion UPDATE roll back the entity and both authorization tables;
   a healthy retry commits.
7. A stale captured entity refuses before companion changes. A grant prepared before retirement
   cannot attach afterward.
8. An actual FTS cleanup failure leaves the domain retirement committed and reports the cleanup
   degradation; the healthy path removes the text entry.
9. The loaded verb catalog, dispatch and write classification agree. Read-only gates and malformed
   arguments refuse without changing domain rows.
10. A last-update time ahead of the retiring host's clock makes the entity deletion, policy
    deletion and grant decision equal that time plus one microsecond. At the largest timestamp,
    retirement refuses with `registry retirement timestamp is exhausted` and all three sets of
    rows remain unchanged.

## Amendment 12 (2026-11-14): tool policy matching uses the registry's name folding

**Status: Accepted 2026-11-15 (#6648).**
Amendments 10 and 11 precede this amendment; their registration and retirement rules remain in force.

1. **Tool matching folds ASCII case.** Policy and grant tool patterns use the registry's name fold
   for both the stored pattern and the queried name. Exact labels, a trailing `*` and a lone `*`
   retain their existing meanings. Matching compares the complete byte strings after folding,
   including bytes after an embedded NUL; non-ASCII bytes are unchanged. Actor matching remains
   byte-exact. The public check and execution preflight use this same rule, as do the by-actor and
   by-ID grant readers. Grant identity, definition pins, expiry, namespace and status checks do not
   change.
2. **Matching does not merge policy rows.** The stored `(namespace, actor, tool)` identity and exact
   labels used for correction or deletion remain unchanged. Case-distinct rows can both match one
   tool. The existing specificity sum still ranks them, followed by `deny` over `ask` over `allow`,
   then `created_at ASC, id ASC`. Each row retains its spelling, ID and history.
3. **Grant lifetime uses the same fold.** First-registration invalidation and the registration
   evidence consulted when approving an unpinned grant fold prefixes as well as exact names.
   Existing namespace, status, null-pin and prior-evidence restrictions remain. Exact-name
   evidence retains priority over prefix evidence, followed by the existing creation-time and ID
   order. No evidence is inferred from a registration that is no longer stored as live.
4. **Existing writable stores replace the trigger atomically.** The existing schema batch drops
   and recreates the registry-insert trigger, then runs the ordered evidence backfill in the same
   schema transaction. A later statement failure restores both the former trigger and row values.
   Repeating a successful schema application preserves the recorded invalidation evidence.

### Acceptance for Amendment 12

1. An actual `tool.check` uses a differently cased policy for a registered tool and reports that
   policy's decision and ID. Both stored-pattern and queried-name folding are required; actors
   differing only by case remain distinct.
2. The actual execution `preflight_policy` resolves the same different-case policy against the
   registered entity and records the corresponding decision receipt.
3. A request made before a differently spelled registration is subsequently granted and pins that
   row's ID and definition. Actual checks and the by-ID grant reader agree that the grant applies.
4. A different-case prefix matches, while a different suffix does not. NUL-bearing exact and prefix
   patterns preserve all bytes after NUL, and non-ASCII case pairs remain distinct.
5. Independently stored case-distinct policies of equal specificity select the stricter decision
   with the existing final tie order. Exact corrections and deletion retain independent row
   identity and history.
6. Registration before or after approval invalidates the same matching unpinned prefix grant.
   Other namespaces, unrelated prefixes, pinned rows and prior invalidation evidence stay intact.
7. A store carrying the former trigger upgrades to the new body, backfills exactly the eligible
   rows and uses the installed trigger for a later registration. A second application is
   idempotent; a deliberately later statement failure preserves the former body and all row data.

## Amendment 13 (2026-12-01): correcting a source in place and restoring a retired registration

**Status: Accepted 2026-12-01 (#7145).** Refs #7119. It qualifies Amendment 10 item 4 for `source` and
the last paragraph of Amendment 11 for revival. `kind` stays immutable on every existing row.
Amendments 10, 11 and 12 otherwise remain in force.

### The two reports this answers

From #7119, verbatim; each cell's line break is rendered as a list item.

**K15. Make tool retirement reversible.** Release: 0.19.0, 0.20.0.

- Observed behavior: The 0.19.0 surface lacked a retirement verb. The 0.20.0 `tool.unregister`
  retires the name permanently and restore refuses the retired row.
- Generic reproduction: Retire a scratch registry entry through the supported operation and inspect
  active discovery, policy behavior and restore.
- Why it matters: Retirement should remove a tool from use without making an accidental retirement
  permanent.
- Frequency and roles: Old catalog and 0.20.0 scratch retirement reviewed. Registry operators.
- Impact: Costs time
- Acceptance checks:
  - Retiring a disposable tool removes it from active discovery and its prior policies no longer
    allow invocation.
  - An authorized restore returns the same tool identity and reports which policies, if any, need
    to be reinstated.

**K36. Correct registry source metadata without retiring a tool name.** Release: 0.20.0.

- Observed behavior: Changing the registered source was refused. Unregistering permanently retired
  the name and restore refused the registry row.
- Generic reproduction: Register a synthetic skill in a disposable registry and attempt to update
  its source location. Inspect the retirement help.
- Why it matters: Correcting one source path can force an operator to rename a tool and update
  downstream references.
- Frequency and roles: Reproduced, including five affected records in one setup. Registry
  operators.
- Impact: Blocks
- Acceptance checks:
  - An authorized correction updates the source displayed for the existing test tool without
    changing its name or identity.
  - A denied correction leaves the prior source intact and explains which change was refused.

### What the existing rules protect, and how each protection holds

Three rules stand between these reports and their acceptance checks.

1. **Source is immutable on an existing row** (Amendment 10 item 4). It protects callers who already
   trust a name. `tool.check` can allow a name through an exact-name `allow` policy or through the
   `read` default, and neither is pinned to the definition; only grants are (Amendment 1). A source
   changed in place would hand those allows to whatever the new source runs.
2. **A retired name stays retired** (Amendment 11: "the name cannot be registered again in that
   namespace", and "no verb restores a retired registration and the policies and grants its
   retirement changed stay retired"). It protects against a retired name silently regaining
   permission. A retirement revokes the namespace's grants on the row and retires its exact-name
   policies; a revival through registration would make the name resolve again under rules nobody
   decided again.
3. **A retired name stays reserved** (Amendment 5 item 5, Amendment 10 item 3). It protects the
   identity a name had: no different definition can take it.

After this amendment:

- Protection 1 holds because a source changes only through `tool.correct_source` (Decision item 1),
  never through `tool.register`. In the same transaction the correction retires every live
  exact-name `allow` policy on the row in its namespace, and every grant pinned to the row stops
  being active, because `source` is a grant-digest input (Amendment 1 item 2, Amendment 10 item 3).
  The source's scheme cannot change, and a row carrying `network`, `executable_digest` or `program`
  cannot be corrected. What remains after a correction is what a registration under a new name
  would get: the `read` default for a row that declares `read`, and broad patterns that match the
  name. The correction keeps the name and the identity without carrying a trust decision made about
  the old source.
- Protection 2 holds because `tool.restore` (Decision item 2) restores the row and nothing else.
  The policies and grants its retirement changed stay retired, and the reply lists them. A grant
  decided before the restore is not active on the restored row in any namespace. An unpinned grant
  written while the name was unregistered ends at the restore, as it ends at a first registration
  (Amendment 1 item 3). Nothing allows the restored name until someone decides again.
- Protection 3 holds because a restore gives the reserved name back to the identity that reserved
  it: the same UUID, definition and creation history. `tool.register` and `tool.ingest` keep
  refusing a retired name, and the generic `restore` keeps refusing registry rows, so no other
  definition can take it.

The protection is per namespace, as Amendment 11's is. A policy is read in the namespace of the
caller being decided for (`decide` in the tool pack's policy module). A rule written in another
namespace that reads this registration is that namespace's decision: a retirement does not change
it, and neither does a correction or a restore. Grants pinned to the row are the exception, and
Decision item 2 covers them in every namespace.

### Who is authorized

Both verbs admit a call on two conditions, checked before any row is changed:

1. **The deployment's Gate admits the verb** in the row's namespace, as for every verb. The two
   verbs are separate from `tool.register` and `tool.unregister` so that a gate policy can name them
   apart and give them to fewer actors.
2. **The caller holds an active grant on the verb's own name** in the row's namespace. The decision
   is computed by the same function as `tool.check`, for the caller and the name `tool.correct_source`
   or `tool.restore`, and only an `allow` whose `source` is `grant` admits. A grant is decided by an
   actor other than the one that requested it (Decision, Approval), so every correction and every
   restore involves a second actor. An `allow` from a policy or from the default does not admit,
   because an actor can write a policy that allows itself. A refusal carries the decision object
   `{decision, source, id}`, so the caller can file `tool.request` for the verb.

**A counted grant is spent by the call it admits.** When counted grants exist ([Amendment 9](#amendment-9-2026-11-14-toolcall-runs-a-registered-tool-and-an-mcp-source-runs-only-through-a-mount)
item 7, proposed), a `tool.correct_source` or `tool.restore` admitted by a counted grant consumes one
use from the grant that admitted it. The use is spent in the verb's own write transaction, through
the by-id entry on that transaction's writer as Amendment 9 item 7 describes, so the spend and the
row change commit together or not at all. A refused call spends none, and neither does a call that
returns `unchanged: true` or `restored: false`, because it changes nothing. When the by-id entry
answers `false` inside the transaction (another call spent the last use, or the grant was revoked or
expired after the decision), the call is refused with `grant_spent`, naming the grant id, and
changes nothing. Without this, a grant of one use would admit any number of corrections or restores,
the reason Amendment 9 gives for `exec.run`.

**A deployment with one actor identity cannot use either verb.** A grant needs a decider other than
its requester, so a store in which every call carries the same actor identity can neither correct a
source in place nor restore a retired row. Such a deployment has two paths. It can add a second actor
identity to decide grants, as every grant already requires. Or it can keep one identity and use the
new-name path of Amendment 10 item 4: register the corrected definition under a new name. For a
source correction the old row stays live under its old name and its old source, and can be retired
as any row is; for a restore the old name stays retired and reserved. This is a deliberate limit of the two-actor rule. Admitting one
actor on its own decision would let a single actor retarget or revive an established name with no
second decision, which is the change this section exists to prevent.

Retirement stays under ordinary namespace authorization. Taking a tool out of use stays cheap;
giving a name back its identity, or pointing it at a different source, needs a second actor's
decision.

### Decision

1. **`tool.correct_source(tool, source, namespace)` corrects one row's source in place.**
   - The target is a live registry row in the selected write namespace, named by its name, full UUID
     or an unambiguous UUID prefix, resolved as `tool.unregister` resolves it. A retired row is
     refused and the refusal names `tool.restore`. A foreign row, a capability or an ordinary
     project is refused.
   - The verb accepts only `tool`, `source` and `namespace`. Any other argument, `kind` included, is
     refused by name; the other correctable fields keep their Amendment 10 path.
   - A source equal to the stored one returns `unchanged: true` and writes nothing.
   - The scheme, the text before the first `:` (or the whole value when it has none), must equal the
     stored scheme. A different scheme is refused, naming both.
   - A row carrying `network`, `executable_digest` or `program` is refused, naming the key. Those
     declarations describe what runs at the stored source (ADR-181 Amendments 13 and 14, Amendment 8
     of this record); a different source is a registration under a new name.
   - The corrected row is validated whole as Amendment 10 item 4 validates a correction, with the
     secret checks of Amendment 10 item 3.
   - The write is one guarded replacement against the captured row (Amendment 10 item 3). `source` is
     replaced; the UUID, name, kind, other properties, tags, capability links, creation time and
     `registered_at` are kept, and the revision advances. In the same transaction:
     - every live policy in the namespace whose decision is `allow` and whose tool label contains no
       `*` and equals the row's name under the registry's fold (Amendment 12 item 1) is retired as
       `tool.policy_delete` retires a rule (Amendment 3 item 3), for any actor label and any scope.
       `ask` and `deny` rules stay live, because they narrow permission;
     - one `tool_registration_changed` event is appended as Amendment 10 item 3 specifies, since
       `source` is a digest input;
     - one `tool_source_corrected` event is appended, verb `tool.correct_source`, substrate `event`,
       with the authenticated actor, in the row's namespace. Its typed data is
       `{actor, id, source_before, source_after, policies_retired}`, the last being the ids of the
       policies retired. Its retention class is the one Amendment 10 item 3 gives
       `tool_registration_changed`. A failed append refuses the correction.
   - The result carries `id`, `full_id`, `updated`, `unchanged`, `source_before`, `source_after`,
     `policies_retired` (each retired rule's id, actor label, decision and scope) and
     `grants_inactive`: the number of grants in the namespace pinned to the row whose pinned digest
     the corrected row no longer matches. Their persisted status is not rewritten, as Amendment 10
     item 3 says. Index work after the commit reports `post_commit_degradations` as Amendment 11
     does.
   - Every refusal leaves the row, the policies and the event log unchanged and names what it
     refused: the verb (Gate), the decision object (no grant), the argument, the pair of schemes, or
     the declaration key.
   - `tool.register`'s refusal of a differing `source` names `tool.correct_source` beside the
     new-name remedy. Amendment 10 item 4 is otherwise unchanged.

2. **`tool.restore(tool, namespace)` gives a retired row back its identity.**
   - The target is a retired registry row in the selected write namespace, named by its exact owning
     name or full UUID, the forms Amendment 11 accepts for a retry. A live row returns
     `restored: false` and changes nothing. An unknown, foreign or non-registry target is refused.
   - A live registry row with the same folded name in the namespace refuses the restore. Amendment 5
     makes that state unreachable through the public verbs; it can follow store maintenance outside
     them (Amendment 10 item 3).
   - The write is one guarded transaction against the captured tombstone: the deletion marker is
     cleared, the version advances and the row records `restored_at`. The UUID, name, properties,
     tags, creation history and capability links are the ones the row had. In the same transaction:
     - the invalidation a first registration applies to unpinned grants (Amendment 1 item 3,
       Amendment 12 item 3; the `tool_grants_invalidate_on_registry_insert` predicate) is applied
       with the restored row's id and `restored_at`. A restore is an update, so the insert trigger
       does not fire on it;
     - one `tool_registration_restored` event is appended, verb `tool.restore`, substrate `event`,
       with the authenticated actor, in the row's namespace, with typed data
       `{actor, id, retired_at, restored_at}`. A failed append refuses the restore.
   - A grant pinned to the row whose decision time is at or before the row's `restored_at` is not
     active, in any namespace. This adds one comparison to Amendment 1 item 2's activity test, on
     rows carrying `restored_at`. A grant decided after the restore is unaffected.
   - Nothing is reinstated. The result carries `id`, `full_id`, `restored` and:
     - `policies_not_reinstated`: policies in the namespace whose `deleted_at` equals the row's
       retirement time and whose `*`-free label equals the name byte for byte, the rows Amendment
       11's retirement statement changed (id, actor label, decision, scope);
     - `grants_not_reinstated`: grants in the namespace with status `revoked`, decision time equal to
       the retirement time and the fixed retirement note, pinned to the row or unpinned with the
       name byte for byte (id, actor);
     - `grants_invalidated`: the unpinned grants the restore ended (id, actor);
     - `policies_in_force`: live policies in the namespace whose `*`-free label folds to the name.
       These were written after the retirement, and they decide the restored name.
     - The first two lists are matched on the retirement's own stamps. A `tool.policy_delete` of
       the same exact label in the same microsecond would also be listed; the error runs toward
       listing more, and a listed row is not changed.
   - After the commit the row is indexed again as a registration is. A failure is reported in
     `post_commit_degradations` and does not undo the restore. Discovery returns the row.
   - `tool.register`, `tool.ingest` and the generic `restore` keep their refusals; `tool.restore` is
     the only way back.

### What this amendment does not change

- `kind` is immutable on every existing row; a different kind is a registration under a new name.
- Retirement itself: what `tool.unregister` changes, its result, its namespace authorization and its
  tombstone retry are as Amendment 11 says. The first acceptance check of K15 is Amendment 11's
  behavior: the retired row leaves list, describe and suggest, and its exact-name policies are
  retired, so they no longer decide the name.
- Policies and grants in other namespaces are not written by either verb.

### Alternatives considered

- **Correct the source through `tool.register`.** The Gate on `tool.register` could then not tell a
  first registration from a retargeting, and every actor that may register would hold the power to
  retarget an established name.
- **Keep exact-name allows across a correction and only report them.** That is the retargeting
  Amendment 10 item 4 refused.
- **Reinstate the retired policies on restore.** A restore would then give back permission nobody
  decided again, which is what Amendment 11's sentence protects against.
- **Refuse a restore while a grant in another namespace is pinned to the row.** Another namespace
  could then block a restore for as long as it keeps its grant, and the restorer may not be able to
  read that grant. The `restored_at` comparison ends those grants without writing another
  namespace's rows.
- **Admit on a policy `allow` for the verb.** An actor can write a policy that allows itself, so a
  correction or a restore would need no second actor.

### Consequences

- The tool pack gains two write verbs, two event kinds, one property on restored rows and one
  comparison in grant activity, applied by every grant reader (`tool.check`, the execution
  preflight, and the by-actor and by-id readers).
- Correcting a source costs the operator rewriting the exact-name `allow` rules the result lists.
- An operator who wants either verb used first requests a grant on it, and a second actor decides.
- A deployment with one actor identity can use neither verb. It adds a second actor identity to
  decide grants, or it registers the corrected definition under a new name as Amendment 10 item 4
  prescribes. A solo operator meets this limit first, and it is deliberate: the two-actor rule is
  what keeps one actor from retargeting or reviving a name alone.
- When counted grants exist (Amendment 9 item 7), each correction or restore a counted grant admits
  spends one of its uses, so a grant of one use admits one change.

### Acceptance for Amendment 13

1. An authorized `tool.correct_source` on a registered skill moves `skills:<dir>` to another
   `skills:<dir>`. The result and `tool.describe` show the same id and name and the new source. One
   `tool_source_corrected` event carries the actor and both sources, and one
   `tool_registration_changed` event carries the digests.
2. On that correction, an exact-name `allow` policy and a case-variant one are retired and listed;
   an `ask`, a `deny`, a prefix and a `*` policy stay live. A pinned grant keeps its `granted`
   status, is counted in `grants_inactive`, and `tool.check` no longer answers from it.
3. Each of these is refused and leaves the source, the policies and the event log unchanged, with
   the refused change named: no grant on the verb (the decision object), a policy `allow` on the
   verb without a grant, the Gate denying the verb, a different scheme, a row carrying `network`,
   `executable_digest` or `program`, a retired row, a foreign row, and a `kind` argument.
4. A correction prepared against a row that another correction changed first is refused before any
   policy is retired.
5. `tool.register` with a different source is still refused, and its message names
   `tool.correct_source`.
6. Register a tool, grant it, write an exact-name policy, then unregister it: discovery excludes it
   and the policy no longer decides. An authorized `tool.restore` then returns the same UUID, name,
   properties and creation time; discovery returns the row; the result lists the retired policy in
   `policies_not_reinstated` and the revoked grant in `grants_not_reinstated`; neither is live, and
   `tool.check` answers from the default.
7. A grant in another namespace, pinned to the row and decided before the retirement, does not
   answer after the restore. A grant decided after the restore does.
8. An unpinned grant on the name, granted while the name was retired, answers before the restore,
   is listed in `grants_invalidated` and does not answer after it. A policy written after the
   retirement is listed in `policies_in_force` and decides.
9. Each of these restores is refused and leaves the tombstone and the authorization rows unchanged:
   no grant on the verb, an unknown target, a foreign target, and a namespace holding a live row
   with the same folded name. A live target returns `restored: false`.
10. `tool.register` and `tool.ingest` still refuse the retired name before the restore, and the
    generic `restore` still refuses the registry row.
11. An index failure after a restore leaves the restore committed and is reported in
    `post_commit_degradations`.
12. The loaded verb catalog, dispatch and write classification agree for both verbs, and a
    read-only gate refuses both.
13. Mutation controls, each required to fail its arm: dropping the policy retirement fails arm 2;
    admitting on a policy `allow` fails arm 3; dropping the `restored_at` comparison fails arm 7;
    dropping the restore's unpinned-grant invalidation fails arm 8.
14. Conditional on Amendment 9 item 7 landing, and not run before it does: with a counted grant of
    one use on `tool.correct_source`, a correction refused for a different scheme and a correction
    returning `unchanged: true` leave `uses_left` at 1; a correction that changes the source commits
    and `tool.check` then reports `uses_left` 0; a further correction is refused with the decision
    object and changes nothing. A correction whose write is refused after the decision (another
    correction changed the row first, arm 4) leaves `uses_left` at 1. The same arms hold for
    `tool.restore`, with `restored: false` in place of `unchanged: true`. Mutation control: dropping
    the spend fails the further-call arm for each verb.

    Correction (2026-12-02): the clause "a correction that changes the source commits and
    `tool.check` then reports `uses_left` 0" cannot hold.
    [Amendment 9](#amendment-9-2026-11-14-toolcall-runs-a-registered-tool-and-an-mcp-source-runs-only-through-a-mount)
    item 7 keeps a spent grant at status `granted` with `uses_left` 0 and makes it not live, and
    `tool.check` answers only from a live grant. That clause is replaced by: a correction that
    changes the source commits; `tool.requests` then shows the grant with status `granted` and
    `uses_left` 0, and `tool.check` for the caller on `tool.correct_source` answers without that
    grant. Every other clause of this arm stands as written. The `tool.restore` half of this arm is
    not met yet: the restore's write unit has no grant check to spend a use in, so a counted grant
    does not admit `tool.restore` and the restore is refused before any write.

## Amendment 14 (2026-12-02): a grant can bind one call's arguments, and an approved call is kept and run once

**Status: Proposed; this amendment requires hash sign-off before the dependent implementation merges.** It extends
Amendment 9 (`tool.call`), adds one parameter to Amendment 7's by-id entry and one term to the grant activity test,
and adds fields to the `tool_check_decided` and `tool_called` events. It does not change the status of the base ADR
or of earlier amendments. Issues #6606 and #6683.

### Problem

Amendment 9 lets an approver allow a single call with a counted grant of one use, but not a particular call: the
grant names the tool, so its one use runs whatever arguments the caller sends after the approval. Its item 7 leaves
argument-bound grants out by name. Amendment 8 reached the same limit for interpreters and said where the constraint
belongs if real traffic needs it: on the grant, as a nullable column with a call-aware selection and an Amendment 7
rule (its last listed limit). Separately, a call refused with `ask` is lost. The caller files `tool.request`, waits
for a decision, and then sends the call again, and nothing ties the call that runs to the call that was approved.

### Decision

1. **The argument digest.** A call's argument digest is the BLAKE3 hash, written as lowercase hex, of the bytes
   `khive.tool-call-args.v1`, one zero byte, and `khive_types::canonical_json_bytes(args)`, where `args` is the JSON
   object the call dispatches (`{}` when the caller passed none). Amendment 2's function is the only serializer, so
   key order does not move the digest and any value does. The digest is taken over the parsed value that is
   dispatched, so the call that is approved and the call that runs are one value. Duplicate keys in the raw request
   text are resolved by the parser before either.

2. **A request can carry the call.** `tool.request` takes an optional `args` object. With `args`, the request row
   stores the digest in a new nullable column `args_digest` and the canonical bytes in a new nullable column
   `call_args`. Both are written once, when the row is inserted, and never changed. The fast path (base Decision) does
   not apply: a request that carries `args` inserts a row even when the decision is already `allow`, because the
   caller asked for this call to be held. `args` is refused, with the reason named, when:
   - the row's source is one `tool.call` does not dispatch (`exec:`, `skills:` or any other, Amendment 9 item 4);
   - its canonical bytes exceed 65536 bytes (the error carries `limit_bytes` 65536; nothing is shortened);
   - the runtime's secret check flags any string in it. The error names the JSON path of the flagged value and never
     the value, and nothing is stored.

   `tool.requests` returns `args_digest` and the stored `args` for each row that carries them, so an approver reads
   the exact call before deciding. They are read under the rule that already governs that verb: a caller whose
   request selects the row's namespace and passes the gate to `tool.requests` lists every row there, whatever its
   actor. They are kept after `call_consumed_at` is set, so the call that ran stays checkable against its receipt's
   digest. The request mail sent through `notify` carries the digest and the tool, not the
   arguments; the approver reads them with `tool.requests`.

3. **The grant binds the call.** `tool.grant` on a row carrying `args_digest` approves that call and nothing else.
   The activity test, in its one home (Amendment 7 item 1), gains one term: `args_digest` is null, or it equals the
   digest of the call being decided. `decide` and `tool.check` take an optional `args` and compute that digest from
   it. `tool.call` always describes a call: omitted `args` are `{}` (item 1), the digest of `{}` is computed, and a
   grant bound to `{}` is live for it. "No `args` given" below means only `tool.check` or `decide` asked about the
   tool with no call described; `tool.check(tool, args={})` asks about the `{}` call. When no `args` are given, an
   argument-bound grant is not live: `tool.check(tool)` without `args` never answers from it, and a call or check
   with other arguments falls through to policy and the default exactly as if the grant did not exist. A grant without `args_digest` decides as it does today, for every call and every check, so no
   stored grant changes meaning.

   The by-id entry gains one parameter, `args_digest: Option<&str>`, placed after `registration`, carrying the digest
   of the call being consumed for, and answers under the new term as `decide` does. `tool.call` passes the digest of
   the call it consumes for. `exec.run`, `tool.correct_source` and `tool.restore` pass `None` and decide without
   `args`, so an argument-bound grant is never live for them. Binding `exec.run`'s argument vector is not part of
   this amendment.

4. **An approved call is run by its request id.** `tool.call` takes a second form, `tool.call(request_id)`: exactly
   one of `tool` and `request_id`, and with `request_id` no `args`, since the stored call is the call. Any other
   combination is refused, and the error names both forms. The order of checks for this form:
   1. Arguments: `invalid_input`, and nothing is recorded.
   2. The row: no row with that id in the caller's namespace, or a row without `call_args`, is refused with
      `not_found` or `no_stored_call`, naming the id.
   3. The source, from the registry row the request pinned, as in Amendment 9 item 4.
   4. One writer unit (a new `atomic_unit` caller, added to ADR-091's audit table). It reads the row's
      `call_consumed_at` first: a consumed row is refused with `call_already_run`, naming the id and its
      `call_receipt_id`, and the by-id entry is not called. Only a row whose `call_consumed_at` is null goes on to the
      by-id entry, called on the writer the unit was handed with the row's id, the calling actor, the tool, the row's
      pin, `now` sampled inside the unit and the stored `args_digest`. A `false` from the entry is refused with
      `grant_not_live`, naming the id and the row's status. A `true` sets `call_consumed_at` and `call_receipt_id`
      (item 5) and, when the grant is counted, spends one use (Amendment 9 item 7), all in the same unit. The order
      decides the answer to a second resume: the first one consumed the row and spent the only use of the default
      count, so the entry alone would answer `false`, and reading `call_consumed_at` first answers
      `call_already_run`. A resume after a direct call spent that use (acceptance 11) finds the row not consumed and
      is refused with `grant_not_live`: the stored call never ran, and the grant has no use left.
   5. Dispatch of the stored arguments, as in Amendment 9 items 4, 5 and 8.

   The approval this form acts on is the named row, not the newest grant `decide` would select (Amendment 7 item 3
   gives the reason). It therefore computes no policy decision and appends no `tool_check_decided` event; the unit's
   write and the `tool_called` event are its record, as Amendment 7 item 4 says of a consumer. On that event the
   approval is the named row: `decision_source` is `request` and `decision_id` is the row's id, which is also its
   `request_id`. A requester cannot
   approve its own row (base Decision), and the by-id entry requires the calling actor to match the row's actor, so
   only the actor the call was approved for can run it.

   The consume unit's write is committed before dispatch and names the actor, the tool, the registry pin and the
   approval, so it is the record Amendment 9 item 2 requires before a dispatch. A unit that fails to commit refuses
   the call with the store's error, and nothing is dispatched.

   **Refusals are recorded.** Every refusal of this form after check 1, except `not_found`, appends one `tool_called`
   event with outcome `refused`, `request_id`, `resumed: true` and the refusal's name in `error_class`, and the error
   carries its id as `receipt_id`, as Amendment 9 item 11 does for the direct form. That covers `no_stored_call` and
   a source refusal, written before the unit, and `grant_not_live` and `call_already_run`, written after a unit that
   refused and changed nothing. A refusal or failure at step 5 is recorded as Amendment 9 item 9 says.
   `call_already_run` carries two ids: `receipt_id` for this refusal and `call_receipt_id` for the run that consumed
   the row. `not_found` records nothing, as check 1 does: the id resolves to no row in the caller's namespace, so
   there is no tool, registry row or approval for an event to name.

   **At most once.** The stored call runs at most once, whatever is retried. A retried `tool.call(request_id)` finds
   the row consumed. A retried `tool.grant` on a row already `granted` is refused by the base transition rule and
   leaves the stored call as it was. Two concurrent resumes are serialized by the writer, and only the first unit sees
   `call_consumed_at` null. A call that is consumed and never reaches dispatch (the process stopped between the
   unit's commit and the send) stays consumed: its `call_receipt_id` names an event that `get` does not find, and the
   call is never run again. Running the same call again takes a new request and a new approval.

   While it is live, a grant on a row carrying `args_digest` also allows `tool.call(tool, args)` with arguments of the
   same digest, under item 3. That path does not consume the stored call, so the grant's uses bound it:
   `tool.grant` on a row carrying `args_digest`, with `uses` omitted, stores `uses_left` 1. One call then runs under
   the grant by either form, and a caller that lost the response and retries with the same arguments is decided
   without that grant. An approver who wants the call to run more than once passes `uses`. On a row without
   `args_digest` an omitted `uses` still means no count (Amendment 9 item 7).

   **A policy written after the approval.** `decide` consults a live grant before any policy row (Amendment 4
   item 7), and this amendment keeps that order. A `deny` rule written after the grant therefore does not stop
   `tool.call(tool, args)` under the bound grant, and it does not stop a resume, which consults no policy. Both stop
   when the grant does: after `tool.revoke` on the row the by-id entry answers `false`, so a resume is refused with
   `grant_not_live`, and a direct call falls through to the `deny`. An approver who changes their mind revokes the
   grant; a policy row is the rule for calls that no grant covers.

5. **The receipt names the approved call.** The `tool_called` event (Amendment 9 items 9 and 11) gains `args_digest`,
   the digest of the arguments that were dispatched, on every call, bound or not, and `request_id` with
   `resumed: true` on a call run by `tool.call(request_id)`. Its id is minted before the consume unit, so the unit
   stores it as the row's `call_receipt_id`, and the receipt and the approval name each other. When the decision came
   from a grant, the event's `decision_id` is that grant's id, and on a bound grant its stored `args_digest` equals the
   event's. The `tool_check_decided` event gains `args_digest` when the decision was computed with `args`. Neither
   event carries the arguments.

6. **Storage.** The implementation adds four nullable columns to `tool_grants`: `args_digest`, `call_args`,
   `call_consumed_at` and `call_receipt_id`, in a pack migration numbered when the change is written. Existing rows
   keep null in all four, which item 3 reads as an unbound grant.

### What this does not cover

- A digest of arguments with little entropy can be confirmed by guessing them, and the event log holds digests. The
  log belongs to the caller's namespace; this amendment does not hide a guessable call from readers of that log.
- The stored arguments are stored. The secret check refuses what it recognizes, and nothing else is screened.
- An argument-bound grant on a mounted tool whose catalog changes after the approval stays pinned to the registry row,
  as every grant is (Amendment 1); the mount's own pin check (Amendment 9 item 6, step 5) still refuses a drifted
  catalog.
- `exec.run`'s argument vector is not bound (item 3).

### Known rough edge

The stored-call version of Amendment 9's: a resume is consumed in its unit before dispatch (item 4), so a resume the
gate then refuses at dispatch (Amendment 9 item 6, step 5) stays consumed, and running that call takes a new request
and a new approval.

### Acceptance for Amendment 14

Each arm names its must-fail control, stated before the run.

1. Digest. Two `args` objects differing only in key order give one digest; a change to any value, any key or any array
   order gives another; no `args` and `{}` give the same digest. Control: hash the bytes of `args` as the request
   text carried them instead of the canonical bytes; the key-order arm goes red. `serde_json::to_vec` is not a
   control: without its `preserve_order` feature, which no manifest in the workspace enables, its maps are sorted,
   and it gives one output for both orders.
2. Binding. With a grant on a request carrying args A for a `write` tool: `tool.call(tool, A)` dispatches and its
   decision event names the grant; `tool.call(tool, B)` is refused with `ask` from `default`, and nothing is
   dispatched; `tool.check(tool)` without `args` answers `ask` from `default`, and `tool.check(tool, A)` answers
   `allow` from that grant. With a grant on a request carrying `{}`: `tool.call(tool)` and `tool.call(tool, {})` both
   dispatch under it, `tool.check(tool)` does not answer from it and `tool.check(tool, args={})` does. Control: drop
   the new activity term; the B arm goes red.
3. Legacy rows. A grant without `args_digest` answers as before for `tool.check` without `args`, with A and with B,
   and the tool pack's existing `decide`, `tool.check` and by-id tests pass unchanged. Control: store the digest of
   `{}` on legacy rows; the B arm goes red.
4. The receipt identifies the approved call. The `tool_called` event of the A call, read with `get` from its receipt
   id, carries `args_digest` equal to the digest of A and to the grant row's stored digest, and a `decision_id` equal
   to the grant id; it carries neither A nor the result. Control: write the digest of `{}` into the `tool_called`
   event instead of the digest of the dispatched value; the arm goes red. A control on raw argument text cannot be
   built: no code past the request parser holds that text, and arm 1 already covers key order.
5. Resume runs the approved call once. `tool.request(tool, args=A)` on a `write` tool inserts a row; another actor
   grants it; `tool.call(request_id)` dispatches A exactly (a marker verb records the arguments it received) and
   returns its result. Its receipt carries `request_id`, `resumed: true` and the digest of A, and the row's
   `call_receipt_id` equals the receipt id. A second `tool.call(request_id)` is refused with `call_already_run`, naming
   that receipt id, and the marker counts one dispatch. Of two concurrent resumes, exactly one dispatches. A
   `tool.grant` retried on the granted row is refused, and a resume after it still dispatches once. Control: drop the
   `call_consumed_at` check from the unit; the concurrent arm goes red.
6. Who may resume. A resume by an actor other than the row's actor, after `tool.revoke`, after expiry, after a
   registry change that re-pins the row, and of a row still `requested`, is each refused with `grant_not_live`,
   leaves `call_consumed_at` null and dispatches nothing. Control: skip the by-id entry in the unit; the revoked arm
   goes red.
7. Stopped between commit and send. Inject a failure after the consume unit commits and before dispatch: the row stays
   consumed, `get` on its `call_receipt_id` finds nothing, the marker counts no dispatch, and a further resume is
   refused with `call_already_run`. Control: clear `call_consumed_at` on that failure; the further resume dispatches,
   and the arm goes red.
8. Refused requests. `args` on an `exec:` row and on a `skills:` row is refused, naming the sources `tool.call`
   dispatches; `args` one byte over 65536 canonical bytes is refused with `limit_bytes` 65536, and `args` at the limit
   is accepted; `args` holding a secret-shaped sentinel is refused with its JSON path, and the sentinel appears in no
   row, event or error. A request with `args` on a tool whose decision is already `allow` inserts a row. Control:
   accept `args` on `exec:` rows; that arm goes red.
9. Other consumers. `exec.run`, `tool.correct_source` and `tool.restore` under an argument-bound grant on their tool
   do not answer from it. Control: pass the stored digest instead of `None` from `exec.run`; its arm goes red.
10. Uses together. On a bound grant with `uses=1`, a resume spends the use and consumes the stored call in one unit,
    and a following `tool.call(tool, A)` is decided without that grant. Control: spend the use outside the unit and
    inject a failure between the two writes; the arm requires both writes or neither and goes red.
11. Default use. `tool.grant` on a row carrying `args_digest` with `uses` omitted stores `uses_left` 1:
    `tool.call(tool, A)` dispatches once, a second `tool.call(tool, A)` is decided without that grant (`ask` from
    `default`), and a resume after it is refused with `grant_not_live`. With `uses=3`, three direct calls with A
    dispatch. A grant with `uses` omitted on a row without `args_digest` stores no count. Control: store null when
    `uses` is omitted on a bound row; the second-call arm goes red.
12. Refused resumes are recorded. Resumes refused with `no_stored_call` (a granted row without `call_args`),
    `mount_not_configured` (a bound `mcp:` row whose server has no mount), `grant_not_live` (a revoked row) and
    `call_already_run` each return a `receipt_id` whose event, read with `get`, has outcome `refused`, `request_id`,
    `resumed: true` and the refusal's name; `call_already_run` also names the first run's `call_receipt_id`. A
    resume with an unknown id is refused with `not_found` and appends no event. A failure injected into the unit's
    commit refuses the resume, and the marker counts no dispatch. Control: skip the refusal append on
    `grant_not_live`; that arm goes red.
13. A later deny. After a grant with `uses=2` on a row carrying A, write a `deny` policy on the tool for the actor:
    `tool.call(tool, A)` and a resume each still dispatch. On a second such grant, after `tool.revoke` on the row,
    the resume is refused with `grant_not_live` and `tool.call(tool, A)` with `deny` from `policy`. Control: consult
    policy before the grant in `decide`; the first arm goes red.

Refs: #6606, #6683, ADR-180 Amendments 1, 2, 6, 7, 8 and 9, ADR-091.

## Amendment 15 (2026-12-05): provenance of registration corrections

**Status: Proposed; requires hash sign-off before dependent implementation merges.** Refs #6656,
#6616 and #6597. Amendment 10 records changed grant-definition digests, but description, tag and
capability corrections need durable attribution too. The generic post-commit `EntityUpdated` event
does not guarantee that record. This amendment adds correction evidence without changing who may
correct a registration or rewriting its creation provenance.

1. **Record actual changes.** An admitted `tool.register` correction of an existing row appends
   `tool_registration_corrected`, verb `tool.register`, substrate `event`, targeting that row's UUID
   in its namespace. Its typed payload is `{actor, id, changed_fields, capability_id?}`. `actor` uses
   the same canonical token-derived event attribution as Amendment 10, independent of the optional
   actor used to ask a policy question; no new identity prerequisite is introduced. `id` is the
   registry UUID. `changed_fields` is a sorted, unique array drawn from `description`,
   `tags`, `side_effect`, `trust`, `schema` and `capabilities`, containing only actual changes.
   Omitted/null/equal inputs, an existing capability link and index repair are not changes. The
   event envelope supplies its stable ID and runtime-recorded timestamp. No field values are copied.
   Initial registration emits no correction event, and same-actor corrections are recorded too.

2. **Commit evidence with its mutation.** A row correction appends one event for its changed row
   fields in the same guarded writer transaction as the replacement. Each newly added capability
   link on an existing registration appends one event with `changed_fields:["capabilities"]` and
   that capability's UUID as `capability_id`, in the link's transaction. A failed append rolls back
   the mutation it describes. Earlier committed units of the call remain committed; this does not
   introduce whole-call atomicity. The events persist in the `events` table of the backend holding
   the registration and its links, through the required-event writer path, not a later audit append,
   tracing fallback or operator sink. `tool.describe` reads that same store. Their ADR-168 retention
   class is `pinned_while_referenced`, referring to the registry row with deletion as its terminal
   condition. Event type/storage support must land before the pack starts these writes.

3. **Keep Amendment 10 intact.** `tool_registration_changed` retains its exact trigger, payload,
   digest and atomicity. A digest-changing row correction emits both events in its guarded unit;
   a metadata-only correction emits only the new event. Capability-only calls still leave the
   entity revision/timestamps unchanged and return `unchanged:true`. Creation identity, name
   reservation, secret/credential checks, stale-snapshot refusal, conservative correction rules,
   and the Gate's namespace authorization remain unchanged. Refused mutations emit no correction
   event. `tool.ingest`, `tool.correct_source` and `tool.restore` retain their existing contracts.

4. **Read the evidence through `tool.describe`.** Its existing tool object gains `corrections`,
   an array of `{event_id, actor, changed_fields, recorded_at, capability_id?}` from these events;
   `recorded_at` is their timestamp rendered as UTC RFC 3339 with microseconds. Return the newest
   100 in descending `(timestamp, event_id)` order and `corrections_next`, null when exhausted or
   the last returned event ID when another row exists. Optional `corrections_before` resumes
   strictly before that event. It must name a correction of this resolved registration in its
   namespace; otherwise refuse without disclosing another row. Apply existing tool-read visibility
   before reading history; the optional policy `actor` does not select or relabel its authors.
   An empty array means no recorded correction evidence, not proof that a legacy row never changed.
   Existing fields stay unchanged; no new verb or retrospective actor inference is introduced.

### Acceptance for Amendment 15

- Registrar A creates; authorized B changes description/tags, then schema, then adds a capability.
  `tool.describe` reports the actual fields, B and event times, while original creation attribution
  remains A. Assert the exact old digest-event counts and unchanged capability-only row revision.
  Controls: omit the metadata event or attribute B's change to A; each must fail.
- Same-actor correction records evidence; exact retries and denied, stale or retired-name corrections
  add none. Inject event insertion failure separately into row and link units: neither mutation may
  survive its failed append. Control: append after commit; the rollback assertions must fail.
- Read 101 corrections across two pages without loss or repetition; isolate another namespace and
  reject its cursor. A pre-amendment row reads an empty history without fabricated authors.

## Amendment 16 (2026-12-06): folded exact-label retirement

**Status:** Accepted 2026-12-11 (#7493).

This amendment records the consequences of Amendment 12 raised in [#6704][issue-6704]
and covers the unpinned grant case in [#6710][issue-6710].

1. **Existing case variants enter matching at upgrade.** Once Amendment 12 applies, existing
   policy and grant rows whose tool patterns differ only in ASCII case can match the registered
   name, including `allow` policies, subject to the existing eligibility and decision precedence.
   Stored spelling and row identity remain distinct.
2. **Repeated schema application preserves the result and evidence.** The schema batch drops and
   recreates the trigger each time. After successful reapplication the installed schema and existing
   grant invalidation evidence are the same.
3. **Retirement folds exact labels.** In the atomic retirement of an owned live registration,
   Amendment 11's byte-exact label comparison becomes full-byte equality after ASCII case
   folding the stored label and the canonical registration name. This applies to live policies
   in the selected namespace across actor labels, and to unpinned grants in that namespace
   with both pin fields null and status `requested`, `granted` or `denied`. Labels containing
   `*` anywhere remain outside this exact-label branch. Other characters remain literal, bytes
   after an embedded NUL participate in equality, and non-ASCII bytes retain their spelling.
   Grants pinned to the retiring registration still follow the existing ID-based rule for
   local non-revoked grants. Foreign rows, other pins and already-revoked grants retain their
   existing treatment.

Policy deletion and grant revocation share the transaction and retirement timestamp with
the live registration. The counts report the rows actually changed, with each matching row
counted once. The name reservation is separate from policy cleanup. A historical tombstone
continues to reserve its ASCII-folded name in the owning namespace while it is retired.
Amendment 13 still governs the separate explicit restore path. A retirement retry reports
`retired:false`, `name_retired:true` and zero companion counts. Existing legacy policy and
grant rows beside a tombstone are outside this amendment's live retirement transaction.
Any cleanup or backfill for those rows requires a separate decision.

### Acceptance for Amendment 16

1. After the fix, retire a live registration with exact-spelling and ASCII case-variant policies
   and unpinned grants. Include a case-variant `requested` grant as well as `granted` and
   `denied` rows. Assert the exact deleted and revoked row IDs, the shared timestamp and actor,
   and exact `policies_retired` and `grants_revoked` counts. Inspect stored rows to verify
   that all eligible exact-label rows were retired. A retry returns zero counts and preserves
   the stored retirement evidence.
2. In that post-fix fixture, assert unchanged rows for other namespaces, other pins,
   prior revocations, deleted policies, prefix and wildcard labels, a literal punctuation
   mismatch and a mismatch after an embedded NUL. Include a full literal match with punctuation
   and an ASCII case variant whose matching suffix follows a NUL. Retain the local UUID-pinned
   selection control and separate non-ASCII case pairs.
3. On the fixed runtime, use a historical tombstone fixture. Assert that the owning namespace
   refuses fresh registration under the stored spelling and an ASCII case variant. Retry
   retirement by the tombstone's existing reference and assert the zero-count receipt and
   identical legacy policy and grant rows. Also verify the same registration refusals for
   the tombstone created by the live retirement in case 1.

## Amendment 17 (2026-12-13) — Denials follow the dispatch target

**Status** Proposed for [#6703](https://github.com/ohdearquant/khive/issues/6703). This extends
Amendment 9's dispatch and policy rules while preserving the grant order in Amendment 4 item 7 and the
saved call rules in Amendment 14.

### Decision

1. **Identify what would run.** In the effective namespace of the call, a native target is the pair of
   serving pack and exact public verb. A mounted target is the pair of configured server and exact catalog
   tool. Keep the two kinds distinct. Use the same resolution for policy and dispatch. A row's storage
   namespace, UUID or spelling cannot change this identity. Apply the existing visibility and ambiguity
   checks first. Read rules for this actor in the call's namespace even if the registry row was read from
   another one. Never enumerate registrations in other namespaces to find aliases.

2. **Check who serves a native name.** For a `khive:<pack>` row the loaded public verb registry must
   identify that pack as the owner of the exact name. A prefix alone cannot establish ownership. This
   covers bare verbs and `stream.*` as well as verbs with a pack prefix. On a mismatch refuse and name
   the actual public serving pack. An unavailable, unknown, internal or ambiguous owner cannot qualify.
   Keep the existing prohibitions on internal and recursive dispatch. Check before accepting a registration
   or replacement and before restoring a retired definition. Validate the resulting definition on
   correction so an invalid old source can still be repaired under Amendment 13. Refuse before any write
   on failure. Check again at use, including for old rows. A wrong or missing owner cannot be overcome by
   an allow or a grant. Keep the source refusals in Amendment 9. No migration silently retargets a row.

3. **Derive all the names that can run the target.** Include the selected row name. For a native target
   this is the verb. For a mount resolve the row with Amendment 9 item 4, removing at most one exact
   `<server>.` prefix. Consider the resulting tool name and `<server>.<tool>` whether or not both rows
   exist. Keep only names that resolve back to that same target under that rule. For server `s` the row
   `s.s.x` runs `s.x` on the server. The row `s.x` runs `x`, so it is outside that set. A policy on an
   unqualified name can restrict several mounts that accept it. A rule on `s.x` need not match `t.x`.
   There is no transitive search through other mounts. Resolve before folding.

4. **Combine restrictions without exporting permission.** Consult a live grant valid for the selected
   row and this request first. Never search other spellings for grants. Keep all actor, registration,
   digest, lifetime, use, invalidation and restore checks. A question without arguments still cannot
   use a bound grant. An approver who wants to withdraw an exception revokes it.

   When no grant decides, use the existing policy selector for each distinct spelling in one consistent
   view. Preserve actor matching, scope semantics, Amendment 12's ASCII tool fold, specificity and tie
   breaks. Only a spelling's winning policy contributes. Apply this order to the winners.

   - Any winning `deny` refuses.
   - Otherwise any winning `ask` requires approval, even over an `allow` on the selected spelling.
   - Otherwise use the selected spelling's own `allow` or the existing conservative side-effect default.
     An allow on an alternate spelling confers no permission.

   When several winners impose the same restriction, cite the most specific, then earliest creation
   time, then lowest policy id. A read or validation failure cannot turn into permission. Apply the same
   rule to previews, checks and decisions on the same registered target. This leaves the target's own
   Gate, direct dispatch outside Tool, unregistered name checks, other source schemes and grant creation
   requirements in place. Keep Amendment 9's required decision event before ordinary dispatch and
   Amendment 14's resume rule.

### Acceptance for Amendment 17

1. Register a mounted read under both spellings, including one visible row held elsewhere. Exercise by
   name and UUID. Without a grant, an exact deny on either spelling stops both. Remove one registration and
   verify that a deny naming its spelling still stops the remaining row.
   Repeat for ask against an explicit allow and against the read default. Verify the cited winner on
   each audit. Cover tied policies, a more specific exception, case variants, repeated server prefixes,
   two mounts, two actors and two call namespaces. Fail a policy read and observe no dispatch.
2. A cross-pack native registration names the serving pack and writes nothing. Exercise a valid bare
   verb, `stream.*`, unavailable and internal verbs, a stale wrong-owner row with an approval, a refused
   restore, a refused correction and a valid repair. Check the row, grants, links and event history.
3. With a deny on either spelling, grant a call on row A. It runs through A alone. The same caller
   and arguments on alias row B are refused without spending a use of A's grant. After revocation the
   deny stops both. Keep Amendment 14 acceptance 13 unchanged. Searching the alias for a grant or
   checking policy before the live grant must fail these tests.

## Amendment 18 (2026-12-25): a mounted tool is called through `tool.call`

**Status**: Proposed. It replaces two rules that left every mounted verb directly callable without tool policy: the
first entry of Amendment 9's "What this amendment does not change", and the rule of ADR-142's 2026-09-08 amendment that
ordinary `request(ops)` and `kkernel exec` call a configured `<mount>.<tool>`. That dispatch is now closed unless the
mount sets `direct_calls`. It adds one field to `tool.describe`. It does not change the status of the base ADR or of
earlier amendments.

**Requirement.** A client with one khive entry reaches every registered tool, whichever machine runs it. This amendment
makes `tool.call` the one way to a tool behind a mount, so that the policy deciding who may call it holds on every path,
and makes `tool.describe` say how each registered tool is run.

**Grounding commit:** `fe215998b0ec14fb449292f8bb15b3d6677b0efb`

### Problem

A policy, a grant or a deny on a mounted tool holds only on the path that asks for it. The same caller can write
`<server>.<tool>(...)`, which passes the ADR-018 gate and never reads tool policy, so a deployment that decides who may
use a mounted tool has decided nothing. Amendment 9 left this open because the gate cannot tell a dispatch made by
`tool.call` from a direct one. The verb registry can, because `tool.call` is its caller.

### Decision

1. **Closed by default.** A mounted verb runs only when `tool.call` dispatches it for an `mcp:` row, after the decision,
   the record and the use of Amendment 9 item 6. That includes the stored call of `tool.call(request_id)` (Amendment 14).
   Every other dispatch of `<server>.<tool>` is refused with `use_tool_call` and `not_committed`: a request over MCP,
   `kkernel exec`, a scheduled action when it fires, and a verb of any pack that dispatches another verb. The error names
   the mount, the verb and `tool.call`.

2. **How the registry knows.** The registry gets one more entry, which takes the call's context: the caller's actor and
   the id of the `tool_called` event, the values ADR-142 Amendment 2 sends to the server. Only `tool.call` step 5 uses it.
   The context is a value passed between the two in the process. It is not a parameter, a frame field or anything a request
   can hold, so no caller can claim it. A `khive:` row that names a mounted verb goes through the ordinary entry and is
   refused.

3. **Where the refusal stands.** The gate decides first, exactly as today, then the refusal is given, before the catalog
   is refreshed and before the server is contacted. The ordinary audit row records the refused dispatch. The gate's
   requests, its rules and ADR-018 do not change: a gate rule on the mounted verb applies to the inner dispatch, and a
   remote peer's class (ADR-137 Amendment 2) must allow both `tool.call` and the mounted verb.

4. **An operator can open a mount.** `[[mounts]]` takes an optional boolean `direct_calls`, false when absent. With `true`
   the mount's verbs also run directly, under the gate alone, as before this amendment. It is for a deployment that does
   not load the `tool` pack or does not use tool policy. Without the pack, a mount with `direct_calls` false serves
   nothing, and boot logs a warning that names the mount and both remedies.

5. **The catalog says so.** `verbs()` and `help=true` on a mounted verb still answer, and each entry carries
   `call_via: "tool.call"` when the mount is closed.

6. **`tool.describe` gives the call.** Its answer gains `run`, which says how the described row is run:
   - `khive:` and `mcp:` rows: `{"verb": "tool.call", "args": {"tool": "<row name>", "args": {}}}`.
   - `exec:` rows: `{"verb": "exec.run", "args": {"tool": "<row name>"}, "needs": ["tree"]}`.
   - every other source: null.

   It is derived from the row's source on each read and is not stored. It grants nothing and does not say whether the call
   would be allowed; `tool.check` does. `tool.call` and `exec.run` stay two verbs, because a sandboxed run needs a tree,
   declared write paths and limits, and returns a receipt and a tree.

Options considered:

- **Ask tool policy on the direct path as well.** Rejected: the registry would have to resolve a tool row, record a
  decision, spend a use and write a receipt, which is `tool.call` a second time.
- **Close it with a gate rule.** Rejected in Amendment 9: the gate sees both dispatches alike.
- **Leave it open by default.** Rejected: an operator who writes a policy and forgets the field would have an open path
  and no sign of it. With the closed default, forgetting it gives a refusal that names the remedy.

### Acceptance for Amendment 18

1. With a mounted tool and an `allow` policy, `tool.call` returns its result, and `<server>.<tool>` called directly is
   refused with `use_tool_call`. The fixture server's log holds one `tools/call`. The refused dispatch has an audit row.
2. A `deny` policy refuses `tool.call`, and the direct call is refused too. Control: with `direct_calls = true` the direct
   call runs in spite of the `deny`.
3. The direct form is refused from MCP, from `kkernel exec`, from a scheduled action when it fires, and from inside a verb
   that dispatches another verb. A resumed stored call runs once.
4. A `khive:<server>` row naming the mounted verb, allowed by policy, is refused and the server receives nothing.
5. For a caller the gate denies, the refusal is the gate's, by either path.
6. A `[[mounts]]` table without the field starts closed. A build without this amendment refuses a file that sets the field,
   since the table is closed to unknown keys.
7. A registry with a mount and no `tool` pack logs the warning, and with `direct_calls = true` it logs none and serves.
8. `tool.describe` returns the three forms of `run`. The `run` of a `read` `khive:` row, dispatched as given, returns the
   verb's result.
9. With item 1's refusal removed, arms 1 to 4 turn red.

### Consequences

- A deployment that calls mounted verbs directly changes: it registers the tools and uses `tool.call`, or sets
  `direct_calls = true`. A stored schedule with a direct mounted action fails when it fires until one of the two is done.
- `docs/packs/mounts.md` shows the direct form as the ordinary one and changes with the implementation.
- Tool policy is still decided for the actor the request carries. It is as strong as that identity (ADR-096).

[issue-6704]: https://github.com/ohdearquant/khive/issues/6704
[issue-6710]: https://github.com/ohdearquant/khive/issues/6710
