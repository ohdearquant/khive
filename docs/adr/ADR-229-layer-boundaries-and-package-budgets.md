# ADR-229: Layer Boundaries and Package Budgets

- **Status:** Accepted 2026-12-13 (#7944)
- **Date:** 2026-12-12

**Requirement.** Give every package in the workspace a bounded job that CI can check. Let a pack
work unchanged with either supported store. Let the workspace grow only through a reviewed
decision. Preserve every existing feature, including features off by default, published entry
points, refusal behavior and data already on disk.

## Context

The workspace combines independent libraries, storage implementations, packs and client programs.
A small change can introduce a second owner of an existing responsibility, require an engine in
a pack, or add an entire build-time dependency chain. A file-size limit cannot measure any of these.

At `aec403bc27f82d2c9c7ff0879d8214af38c8c282` the 61 members have 675,175 non-test Rust lines
under D3. The runtime alone has 127,205, 13 direct workspace dependencies and 27 external ones.
The shared lock has 533 external package versions. Of those, 70 declare a custom build target
and 35 declare a procedural macro target. Two do both. This counts packages across targets.
It does not assert which ran on a particular host.

[ADR-003](ADR-003-system-architecture.md) describes the system.
[ADR-023](ADR-023-declarative-pack-format.md) assigns verbs and vocabulary to packs.
[ADR-028](ADR-028-pack-scoped-backends.md) and [ADR-228](ADR-228-postgres-storage-backend.md)
give each pack a binding. This record specifies the boundaries that make those decisions
enforceable on the existing members at their current paths under `crates/`.

## Decision

### D1. One home and one owner

Check in `crates/ARCHITECTURE.toml`. Give every Cargo member a row keyed by its package name.
Record its path, its layer under D2, one sentence of purpose, direct workspace edges by kind and
target, and every permitted exception. Each shared responsibility has exactly one recorded owner.
A transfer removes the old assignment and adds the new one in the same change. The initial owners:

- SQLite engine and SQL access contract: `khive-db`. Pools, the writer, migrations and the WAL, as
  built.
- Postgres engine: `khive-db-postgres`, under its rule 3 ceiling.
- Record-store contracts: `khive-storage`. The traits a pack programs against; a caller never names
  an engine.
- Access decisions: `khive-gate`. Project one decision through a scoped handle.
- Configuration: `khive-runtime`. Read configuration once and give consumers typed inputs.

For the bound Postgres write in #7830, the edge and its required link event share one
transaction in `khive-db-postgres` under [ADR-228](ADR-228-postgres-storage-backend.md).
The pack has no second commit path.

A new crate needs an identified responsibility, consumer, dependency row and cap. A path change
does not create another owner. A new manifest cannot reuse a registered package name. Preserve
published import paths. Move a callable implementation once and remove the old implementation in
the same change. A necessary compatibility export counts toward the new size.

Every member stays at `crates/<name>`; its layer is a field of its row, not a directory. An
excluded package with its own lock, such as `khive-merge`, never becomes a workspace member by
accident. Account for its code and dependencies separately.

### D2. Direction of dependencies

Every member belongs to one layer. The layers, their members at
`d44ae8d52024e8b52eaa4ef37f9e9388fbbf8f03`, and the workspace packages each may use:

- `library` (25 members): shared libraries with no store and no runtime handle. `khive-bm25`,
  `khive-changeset`, `khive-channel`, `khive-channel-email`, `khive-channel-telegram`,
  `khive-fold`, `khive-fs`, `khive-fusion`, `khive-gate`, `khive-gate-rego`, `khive-graph-diff`,
  `khive-hnsw`, `khive-lion-core`, `khive-quant`, `khive-query`, `khive-request`,
  `khive-retrieval`, `khive-rule-evaluator`, `khive-score`, `khive-subject`, `khive-text`,
  `khive-types`, `khive-vamana`, `khive-vcs-adapters` and `khive-wire-protocol`. May use: library.
- `storage` (3 members): `khive-storage`, `khive-db` and `khive-db-postgres`. May use: library
  and storage.
- `runtime` (4 members): `khive-runtime`, `khive-brain-core`, `khive-capability` and
  `khive-mounts`. May use: library, storage and runtime.
- `pack` (25 members): the 24 `khive-pack-*` members and `khive-vcs`. May use: library,
  `khive-storage` and runtime.
- `program` (4 members): `khive-mcp`, `kkernel`, `khive-repo-showcase` and
  `khive-runtime-production-tests`. May use: any layer.

The same matrix governs normal, optional, dev, build, macro and target-specific dependencies.
Resolve renamed dependencies by package identity. Test every supported feature and target
combination, including default-off branches. Nothing outside `program` depends on a program
member. A pack never depends on another pack, even through a helper, and reaches a store only
through the `khive-storage` contracts. Calling across a boundary uses a narrow contract that a
program binds. A fixture that needs the assembled product belongs to a program member's tests.

At `d44ae8d5` the matrix forbids six normal edges: `khive-pack-brain` and `khive-pack-web` to
`khive-db`, `khive-pack-exec` to `khive-pack-tool`, `khive-pack-projects` and `khive-vcs` to
`khive-pack-kg`, and the optional edge from `khive-retrieval` to `khive-storage`. It also forbids
72 dev edges, 60 of them from a pack to an engine or to another pack. The first change records
each as a closed exception naming its member, dependency and kind. An exception can be deleted.
It cannot be added, widened or moved to another member.

A shared primitive has a named, closed exception, including consumers, operation family and effect.
A pure primitive has an empty transitive workspace closure, checked for every target and feature.
The scoring library can become such a primitive only after its distance metric has one owner and
its workspace dependency is gone. File access through `khive-fs` remains effectful. Record each
permitted operation and consumer. An allowed dependency grants no runtime access.

**Storage boundary.** The storage packages are `khive-storage`, `khive-db` and
`khive-db-postgres`. `khive-db` is the one package that links SQLite, and `khive-db-postgres` the
one that links a Postgres driver. Reject engine-specific dependencies, imports, qualified names,
dialect selection, statement text and query fragments in every other member. At `d44ae8d5` five
other members declare `rusqlite` as a normal dependency (`khive-pack-code`, `khive-runtime` and
`khive-vcs`, and optionally `khive-retrieval` and `khive-repo-showcase`) and twelve declare it as a
dev dependency. No other member declares a Postgres driver. Each of these is frozen under the next
paragraph and removed as its code moves behind the storage contracts. A pack supplies a logical
table declaration and typed operations. It cannot choose a backend or submit arbitrary SQL.
Executable statement definitions and dialect selection get exactly one owner, a statement
registry. None exists at `945bb119`; the design that introduces it names its package. Until then
the per-site freeze in the next paragraph is the control, and no new statement site is admitted
outside the storage packages. A binding site cannot select an executable query, branch on a
dialect or introduce an alternate store path.

Check dependency metadata and source, including literals, includes, aliases, macro inputs and
generated paths. Reject a new or moved violation. Freeze pre-existing sites individually by
package, path, enclosing item, kind and normalized fingerprint. Count ceilings alone would allow
one violation to replace another. Require an explicit review of test fixtures and false positives.
Delete each exception as its site is removed. Retain applied migration identity and history.

### D3. Budgets that ratchet

Keep `crates/budgets.toml` keyed by the same package names. Each member has maximum non-test
lines, maximum direct workspace and external dependency counts, exact permitted external names,
and separate declared test, build, macro and target-specific lists. A row also names allowed
resolved build scripts and procedural macros by package identity. A member in either file
without a corresponding actual member and row in the other file fails the check.

1. In `crates/` run `cargo metadata --format-version 1 --locked --offline --no-deps`.
   Count direct dependencies of kind null, optional included. Workspace members reached by path
   count as workspace dependencies. Count all other normal declarations as external. Count a
   package once per member and classify all its separate kinds and target restrictions.
2. Count Rust lines under each member's `src/`. Exclude `test.rs`, `tests.rs`, `*_tests.rs`,
   `*_test.rs`, `test_support.rs` and files below a directory component called `tests` under `src/`.
   Count newline-terminated lines and a final nonempty unterminated line. Inline tests count.
   Reject inclusion of executable production logic from exempt paths. Keep the existing
   file-size check and its shrinking allowlist.
3. The runtime ceiling is its measured value at `945bb119aa26adaa32d6f6dbeb041455134ad0f3`:
   127,525 non-test lines, 13 direct workspace dependencies and 27 external ones.
   `khive-db-postgres` has its own ceiling from the same commit: 22,716 lines, 3 workspace
   dependencies and 15 external ones.
   Thereafter no value of either package can exceed its ceiling or its value on the commit the
   change starts from. Never transfer a budget into the runtime. Name the destination owner of
   new work. Record reductions as the new ceiling. A raise names its ADR or issue on the budget
   line.
4. Record initial limits for every other member at its measured value on the commit the records
   land. Each member has its own allowlist of exact external names and their allowed kinds.
   Adding a crate to an allowlist is a separate reviewable decision. A smaller measured value
   becomes the new limit.
5. Freeze each package's tracked `.sql` file count and physical line count in `budgets.toml`
   at `945bb119`. Count a final unterminated line as in rule 2. Across `crates/` the totals
   are 567 files and 7,043 lines. Both `khive-storage` and `khive-db-postgres` start at zero
   for both counts. Neither aggregate may rise. Count two classes separately in each package.
   - Migration files stay with their owner. Preserve deployed bytes, ledger identities and
     checksums. A new migration requires a reviewed raise naming its ADR or issue on that
     package's budget line, within both aggregate limits.
   - Count all other files as executable statements, including fixtures. Ratchet down both
     counts. A pack reaches zero executable statements when it connects to the statement
     registry. Only the PR that connects a statement to the registry may transfer its exact
     file and line balance from the source package to the registry's package. Debit and
     credit together.
     Remove any savings from the ceilings.
   - Moving text inline cannot evade the checks. Outside the registry's package, enforce the SQL
     construction and unregistered-statement checks in D2. Inside it each line of SQL in Rust
     counts toward the Rust ceiling.
   - Apply the same two classes, ceilings and transfer rules separately to tracked `.pgsql`
     files: 87 files and 3,138 lines at `945bb119`, including 6 files and 585 lines in
     `khive-db-postgres`. Renaming a file or changing its extension does not clear its charge.

Keep `khive-storage` within its limits. Move the 607-line inline test module at
`src/transfer.rs:815–1421` into `src/transfer/tests.rs`, retaining every test and a two-line
conditional module declaration. This releases 605 counted lines against the package's limit and
earns no reduction under D6. Further growth requires consolidation or a reviewed raise naming its
ADR or issue.

A new member's direct build and dev sets start empty. Enumerate transitive executable targets
separately from direct names before admitting its first feature set. Linking a package for tests
only still puts it under review.

### D4. Dependency closure

Resolve the locked graph for all features and targets. Inspect `custom-build` and `proc-macro`
targets in full metadata. Count external identities by name, version and source. The initial
ceiling is 533 for the shared lock at `945bb119`. Ratchet it down when removals land. A new external name,
an additional resolved version or a build or install hook needs approval before the PR. So does
any member whose resolved source for a name and version changes, including a switch to a source
the lock already records for that name and version. The approval is an accepted ADR, or an issue
that architecture review has approved, cited on the changed line under D5.
Include test tools, Python and web dependencies and workflow actions. A version-only replacement
that adds no package or execution target follows ordinary review. Pin actions to reviewed commits.
Disclose the replaced implementation, why existing code cannot serve, maintainer, measured
lock delta including transitives and what runs at build or install time.

Set `cargo-deny` to deny wildcard requirements. Keep the existing rules on registries, Git
sources and yanked crates. A duplicate-version exception names its exact versions and its owner.

| Member        | Dependency       | Major versions allowed | Check                                                                                                                          |
| ------------- | ---------------- | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| khive-channel | curve25519-dalek | 5 only                 | Verify the single major in both the workspace and a consumer resolution. Review a second major before accepting any expansion. |

The current channel pins 5.1.0 without default features. Can the consumer and channel resolve
one compatible major while preserving verification and interoperability? Keep the pin until
the answer is proved. Do not substitute a local cryptographic implementation.

### D5. Enforcement and review

The first change adds the two records and a checker under `scripts/` before `ci-gate`. It adds no
crate, external dependency or product change.

Run the boundary and budget check in the required CI gate on proposed changes and the assembled
train. Use trusted rules for the comparison, with base and head inputs pinned. If the checker
itself changes, require the old check on the proposed delta and the new negative fixtures.
Fail closed on incomplete metadata, a missing baseline or unparseable inputs. A verified
documentation-only or client-only change may reuse the exact unchanged inventory after matching
every relevant input. It must not require a Rust build.

Each PR names its layer, package or non-crate path, and the design clause it implements.
A new member, changed owner, new dependency edge, changed resolved source or budget increase
requires the corresponding record change in the same PR. Put the ADR or issue reference on the
changed line and require architecture review of both files. For a changed resolved source, that
review also checks the new source's provenance: the registry or repository it names, who publishes
there, and that the locked checksum belongs to the package that was reviewed. A raised cap is a single referenced row change. A lower
cap needs no new allowance. Validate the actual delta. An unrelated row edit cannot approve it.
Read both the individual changes and the whole train against the same design.

Print the member, layer, measured lines, dependency counts, caps and remaining headroom once
per run. Show changes to owners, new executable targets and retired exceptions. At 08:00
America/New_York each Saturday, a repository script compares successive Saturday cuts on
first-parent main. It records both revisions, the catalog and budget changes, and a one-page
summary with per-layer totals, deltas, changed owners and raised caps. Attach the full member
table. When the records first land, generate the initial page from the commit they land on.

### D6. Compatibility and accounting

For each change that moves, splits or retires code, compare supported feature combinations, test
names, public API paths, verb signatures, CLI flags, help, stored formats, migration bytes and
observable success and refusal cases. Map each retired test identity to an equivalent assertion
and verify a negative control. Preserve launch defaults, optional availability and data round
trips. Report gross retirements and net tracked lines and bytes, including fixtures, wrappers and
tools. Moving code, reformatting, hiding it behind generation or relocating an unchanged test
earns no reduction.

This record adds no access rule of its own. A change that moves or splits storage, binding or
gate code keeps the scoping two other records define. The tenant boundary is the one in
[ADR-228](ADR-228-postgres-storage-backend.md) Amendments 1 and 4: one schema and its role grants
per tenant, taken by every transaction with `SET LOCAL ROLE`. Inside a tenant, by-ID resolution
follows the read-set qualification in [ADR-007](ADR-007-namespace.md) Rev 9 on both engines.
Preserve narrower resolution modes, literal filter operands, endpoint checks and the qualified
mailbox view. The tests those records name keep running unchanged.

## Acceptance

- A new member without a row, a renamed prohibited edge, a target-only or test-only back edge,
  an unauthorized macro, an added lock package and an unapproved duplicate version each fail.
  Each recorded edge exception passes unchanged; an added or widened one fails.
- A new `rusqlite` or Postgres driver dependency of any kind outside its engine package fails.
  Removing a frozen one passes.
- A direct SQL fragment in a pack, a new engine alias and a changed legacy fingerprint fail
  independently. Deleting a frozen site with the paired lowering of its ceiling passes.
- Each of the three runtime ceilings and the three `khive-db-postgres` ceilings fails on a
  one-unit increase, even if another metric falls.
  Nested test directories, inline test blocks and a production include from a test path have
  distinct positive and negative fixtures.
- A one-file or one-line SQL increase fails independently per class and package, except for
  the recorded migration raise or the exact paired transfer in D3.5. Test both totals, a
  credit without a connection, an unmatched debit, inline evasion and a connected pack
  retaining one statement. A balanced connection and an unchanged migration pass.
- A second owner, an unrelated budget edit and a missing design reference fail. A transfer
  with exactly one final owner and no duplicate implementation passes.
- A reproducible report spans a daylight-saving change. The complete member totals agree with
  the CI table, and a smaller source tree with a lost verb, test case or migration fails.
- A change that moves storage, binding or gate code passes, unchanged, the cross-tenant tests of
  ADR-228 Amendment 4 on Postgres and the by-ID read-set tests of ADR-007 Rev 9 on both engines.
  Removing one of those tests without an equivalent assertion fails under D6.
- D3's line count is tested independently on `test.rs`, `tests.rs`, `*_tests.rs`, `*_test.rs`,
  `test_support.rs` and a nested `tests/` directory under `src/`. Keep the file-size check's
  separate exclusions. Reject missing or ambiguous ownership.

## Consequences

A package that cannot meet its cap must narrow its responsibility or obtain a reviewed decision.
Compatibility exports consume space. A single inventory makes that cost visible while every
member keeps its current path.
