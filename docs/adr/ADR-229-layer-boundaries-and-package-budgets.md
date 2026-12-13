# ADR-229: Layer Boundaries and Package Budgets

- **Status:** Accepted 2026-12-13 (#7836)
- **Date:** 2026-12-12

**Requirement.** Make the base smaller. Give every package a bounded job that CI can check.
Let a pack work unchanged with either supported store. Preserve every existing feature, including
features off by default, published entry points, refusal behavior and data already on disk.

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
enforceable while the old layout remains in use.

## Decision

### D1. One home and one owner

Check in `crates/ARCHITECTURE.toml`. Give every Cargo member a row keyed by its package name.
Record its path, layer, one sentence of purpose, direct workspace edges by kind and target,
and every permitted exception. Each shared responsibility has exactly one recorded owner.
A transfer removes the old assignment and adds the new one in the same change.

| Responsibility                           | Initial owner                                             | Boundary                                                                                     |
| ---------------------------------------- | --------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| SQLite engine and SQL access contract    | `khive-db` (`substrate/db`)                               | Pools, the writer, migrations and the WAL, as built                                          |
| Record stores and their mutation surface | `khive-store` (`substrate/store`)                         | One mutation surface, as built; a caller never names an engine                               |
| Postgres engine                          | `khive-db-postgres`, a flat member                        | Keeps its rule 3 ceiling; its place in the base is decided when a substrate design covers it |
| Access decisions                         | `khive-gate`                                              | Project one decision through a scoped handle                                                 |
| Configuration                            | `khive-runtime` until its reader transfers to composition | Read configuration once and give consumers typed inputs                                      |

The flat `khive-storage` member keeps its record-store traits within its flat limits. Where they
connect in the base is decided with the substrate design that covers the Postgres engine. The one
SQLite file outside `khive-db` is the kernel's authority store, under the exception in D2.

For the bound Postgres write in #7830, the edge and its required link event share one
transaction in `khive-db-postgres` under [ADR-228](ADR-228-postgres-storage-backend.md).
The pack has no second commit path.

A new crate needs an identified responsibility, consumer, dependency row and cap. A path change
does not create another owner. A new manifest cannot reuse a registered package name. When
a destination needs an existing name, replace the old member and update all paths, package metadata,
tests, documentation and budgets in the connecting change. Preserve published import paths.
Move a callable implementation once. Remove the old implementation in the same change.
A necessary compatibility export counts toward the new size.

Keep existing flat members at their current paths until they connect. Name each in a closed
exception list and record only its existing exceptions. New members start inside a layer.
A flat member cannot gain a prohibited edge. A connected member drops its flat exception.
An excluded package with its own lock, such as `khive-merge`, never becomes a workspace member
by accident. Account for its code and dependencies separately.

### D2. Direction of dependencies

Every member belongs to one layer. The following are the only ordinary workspace edges.
The same matrix governs normal, optional, dev, build, macro and target-specific dependencies.
Resolve renamed dependencies by package identity. Test every supported feature and target
combination, including default-off branches. Calling across a boundary uses a narrow contract
bound by the composition package.

| Layer under `crates/` | Responsibility                                                          | May use                               |
| --------------------- | ----------------------------------------------------------------------- | ------------------------------------- |
| `abi`                 | Identifiers, common value types, refusals and cross-layer ports         | No workspace package                  |
| `kernel`              | Grants, admission, processes, dispatch and transport                    | ABI and kernel                        |
| `substrate`           | Record types, stores, query execution and primary state                 | ABI and substrate                     |
| `services`            | Libraries for search, scheduling, transport and other shared operations | ABI, substrate and services           |
| `apps`                | System or optional packs that own the verbs                             | ABI, substrate contracts and services |
| `interface`           | Client protocol and presentation                                        | ABI and the daemon client             |
| `bin`                 | Composition, programs and tests that assemble the system                | Any layer except another composition  |

Nothing imports composition. A pack never depends on another pack, even through a helper.
The kernel cannot import substrate, a service or a pack. Admission can depend on a passive
identifier in ABI. A public item is in `khive-abi` only with an entry in its admission register
that names a producer and a consumer in disjoint layers, or a named exception. The register test
enforces this. Keep all engine handles, authority creation, I/O and application logic out.
An isolated optional app uses the daemon client and stateless services instead of linking state.
A fixture that needs the assembled product belongs to composition tests.

A shared primitive has a named, closed exception, including consumers, operation family and effect.
A pure primitive has an empty transitive workspace closure, checked for every target and feature.
The scoring library can become such a primitive only after its distance metric has one owner and
its workspace dependency is gone. File access through `khive-fs` remains effectful. Record each
permitted operation and consumer. An allowed dependency grants no runtime access.

**Storage boundary.** Reject engine-specific dependencies, imports, qualified names, dialect
selection, statement text and query fragments in packs, apps and other consumers above the storage
packages: `khive-storage`, `khive-db` and `khive-db-postgres` in the flat tree, and `khive-store`
and `khive-db` in the base. One closed exception sits below them: `khive-capability` holds the
kernel's authority store, a SQLite file that only it opens, on a direct `rusqlite` dependency.
The kernel cannot import the substrate, so that store cannot go through `khive-db`. The exception
names that package, that file and that dependency. The file holds grants and their records and
no project record, the package opens no other store, its statement sites are recorded with the
exception, and no other kernel package takes an engine dependency. A pack supplies a logical
table declaration and typed operations. It cannot choose a backend or submit arbitrary SQL. Executable statement definitions and dialect
selection get exactly one owner, a statement registry. None exists at `945bb119`; the design
that introduces it names its package. Until then the per-site freeze in the next paragraph is
the control, and no new statement site is admitted outside the storage packages. One factory in
the registry's package will construct the concrete binding from validated configuration, and the
composition package connects it through the shared contract. A binding site cannot select an
executable query, branch on a dialect or introduce an alternate store path.

Check dependency metadata and source, including literals, includes, aliases, macro inputs and
generated paths. Reject a new or moved violation. Freeze pre-existing sites individually by
package, path, enclosing item, kind and normalized fingerprint. Count ceilings alone would allow
one violation to replace another. Require an explicit review of test fixtures and false positives.
Delete each exception as the path connects. Retain applied migration identity and history.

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
   Count newline-terminated lines and a final nonempty unterminated line. Inline tests count. In
   layer crates allow only a test-module declaration under `#[cfg(test)]` in production files. Keep
   the body in the test tree. Reject inclusion of executable production logic from exempt paths.
   Keep the existing file-size check and its shrinking allowlist.
3. The runtime ceiling is its measured value at `945bb119aa26adaa32d6f6dbeb041455134ad0f3`:
   127,525 non-test lines, 13 direct workspace dependencies and 27 external ones.
   `khive-db-postgres` has its own ceiling from the same commit: 22,716 lines, 3 workspace
   dependencies (one of them `khive-score`) and 15 external ones (among them `blake3` and
   `icu_normalizer`).
   Thereafter no value of either package can exceed its ceiling or its value on the base of
   the change. Never transfer a budget into the runtime. Name the destination owner of new
   work. Record reductions as the new ceiling. A raise names its ADR or issue on the budget line.
4. Record initial limits for every other existing member at its measured baseline. A connecting
   change for a new base package makes the corresponding cap below exact or lowers it. Names
   in the table refer to packages. Each member has its own allowlist. The implementation
   records those names and their allowed kinds explicitly. Adding a crate to an allowlist is a separate reviewable decision.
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

The table gives caps **on entry to the layer**. Each row is the package's measured tree under
rules 1 and 2 when it enters, at its path under `crates/`. Until connection the recorded flat
limits and exact edge exceptions apply. A smaller measured value on connection wins.

| Package             | Path under `crates/`          |  Lines | Workspace | External | Permitted normal external names                                                                                                     |
| ------------------- | ----------------------------- | -----: | --------: | -------: | ----------------------------------------------------------------------------------------------------------------------------------- |
| khive-abi           | abi                           |  9,758 |         0 |        5 | chrono, ciborium, serde, sha2, uuid                                                                                                 |
| khive-capability    | kernel/capability             | 15,199 |         1 |       15 | arc-swap, ciborium, ed25519-dalek, getrandom, hmac, imbl, rusqlite, serde, serde_json, sha2, smallvec, subtle, tokio, uuid, zeroize |
| khive-close-range   | kernel/close-range            |     39 |         0 |        1 | libc                                                                                                                                |
| khive-dispatch      | kernel/dispatch               |  5,829 |         4 |        5 | arc-swap, serde_json, sha2, smallvec, uuid                                                                                          |
| khive-files         | kernel/files                  |    174 |         1 |        1 | rustix                                                                                                                              |
| khive-gate          | kernel/gate                   |  4,854 |         2 |        6 | arc-swap, getrandom, serde_json, sha2, smallvec, uuid                                                                               |
| khive-process       | kernel/process                |  6,631 |         3 |        9 | arc-swap, imbl, landlock, libc, rustix, seccompiler, sha2, tokio, uuid                                                              |
| khive-daemon-client | kernel/transport/client       |    956 |         2 |        6 | ed25519-dalek, serde_json, sha2, smallvec, tokio, zeroize                                                                           |
| khive-daemon        | kernel/transport/daemon       |  2,878 |         5 |        5 | getrandom, libc, serde_json, smallvec, tokio                                                                                        |
| khive-daemon-codec  | kernel/transport/daemon-codec |  2,325 |         1 |        4 | serde, serde_json, smallvec, uuid                                                                                                   |
| khive-db            | substrate/db                  |  6,730 |         2 |        7 | chrono, rusqlite, serde, serde_json, sha2, tokio, uuid                                                                              |
| khive-store         | substrate/store               |  2,517 |         3 |        3 | serde_json, sha2, uuid                                                                                                              |
| khive-testkit       | substrate/testkit             |    276 |         3 |        2 | serde_json, uuid                                                                                                                    |
| khive-types         | substrate/types               |  1,942 |         1 |        4 | chrono, chrono-tz, serde, serde_json                                                                                                |
| khive-broker        | services/custody/broker       |  1,516 |         1 |       11 | bytes, http, http-body-util, hyper, hyper-util, rustls, tokio, tokio-rustls, uuid, webpki-roots, zeroize                            |
| khive-redact        | services/privacy/redact       | 11,200 |         1 |        5 | blake3, serde, serde_json, unicode-general-category, zeroize                                                                        |
| khive-bm25          | services/search/bm25          |    320 |         0 |        1 | serde                                                                                                                               |
| khive-fold          | services/search/fold          |    107 |         0 |        0 | none                                                                                                                                |
| khive-fusion        | services/search/fusion        |     74 |         1 |        0 | none                                                                                                                                |
| khive-retrieval     | services/search/retrieval     |    729 |         1 |        0 | none                                                                                                                                |
| khive-score         | services/search/score         |    602 |         0 |        1 | serde                                                                                                                               |
| khive-text          | services/search/text          |    505 |         0 |        0 | none                                                                                                                                |
| khive-mem           | apps/system/mem               |  3,144 |         2 |        4 | serde, serde_json, sha2, uuid                                                                                                       |
| khive-sys           | apps/system/sys               |  1,490 |         1 |        6 | getrandom, hmac, serde, serde_json, sha2, uuid                                                                                      |
| khive-lion          | apps/opt/lion                 |  1,402 |         1 |        4 | serde, serde_json, sha2, uuid                                                                                                       |
| khive-mcp           | interface/mcp                 |  1,760 |         2 |        6 | rustix, serde, serde_json, tokio, uuid, zeroize                                                                                     |
| khive-composition   | bin                           |  6,844 |        16 |        9 | ed25519-dalek, getrandom, serde, serde_json, sha2, smallvec, tokio, uuid, zeroize                                                   |

A name in a row that the shared lock does not hold yet is admitted under D4 when that package's
design enters, not by this table.

Eleven of these packages share a name with a flat member: `khive-bm25`, `khive-capability`,
`khive-db`, `khive-fold`, `khive-fusion`, `khive-gate`, `khive-mcp`, `khive-retrieval`,
`khive-score`, `khive-text` and `khive-types`. Each replaces its flat member under the rule for
an existing name. Until then the flat member keeps its measured baseline under rule 4, and that
baseline is not a layer cap.

The entering substrate holds the SQLite engine (`substrate/db`) and the record stores with their one
mutation surface (`substrate/store`). It holds no Postgres engine. `khive-db-postgres` stays a
flat member under its rule 3 ceiling; its place in the base is decided when a substrate design
covers it, and its row is then its measured tree. `khive-storage` has no row: where its
record-store traits connect is decided with that design, as is the registry's once it exists.

- Before entry, `khive-db-postgres` sheds its direct edges to `khive-score`, `blake3` and
  `icu_normalizer` by consolidating shared scoring and text handling in `khive-retrieval` through
  composition, keeping native I/O in the Postgres store. Where its digest work goes is
  decided with its substrate design.
  Measure and obtain approval before transferring the `icu_normalizer` declaration. Keep D2's
  dependency direction and the recipients' caps.
- Keep `khive-storage` within its flat limits. Move the 607-line inline test module at
  `src/transfer.rs:815–1421` into `src/transfer/tests.rs`, retaining every test and a
  two-line conditional module declaration. This releases 605 counted lines
  in the flat member and earns zero reduction in the tree. Further growth requires
  consolidation or a reviewed raise naming its ADR or issue.
- `khive-capability` replaces its four flat dependencies on `khive-db`, `khive-storage`,
  `khive-lion-core` and `khive-types` with one edge to `khive-abi` for the contracts. It keeps
  its authority store and its proof checks inside the package, the store on `rusqlite` under the
  exception in D2.
- `khive-gate` replaces its flat `khive-types` edge with `khive-abi` and `khive-capability`
  for request types and grant checks.
- `khive-types` has one workspace edge, `khive-abi`, for shared identifiers.

A reservation in this table neither creates a member nor requires a new crate.
New direct build and dev sets start empty. Enumerate transitive executable targets separately
from direct names before admitting the first feature set. Linking a package for tests only
still puts it under review.

### D4. Dependency closure

Resolve the locked graph for all features and targets. Inspect `custom-build` and `proc-macro`
targets in full metadata. Count external identities by name, version and source. The initial
ceiling is 533 for the shared lock at `945bb119`. Ratchet it down when removals land. A new external name,
an additional resolved version or a build or install hook needs approval before the PR.
Include test tools, Python and web dependencies and workflow actions. A version-only replacement
that adds no package or execution target follows ordinary review. Pin actions to reviewed commits.
Disclose the replaced implementation, why existing code cannot serve, maintainer, measured
lock delta including transitives and what runs at build or install time.

Set `cargo-deny` to deny wildcard requirements. The normal and build closure of a new base
package holds no duplicate version. Its dev-only closure may, and the package's budget line names
each such duplicate with its reason. `khive-abi` names four, all brought by its dev-only
`trybuild`: `toml` 1.2.1, `toml_datetime` 1.1.3, `serde_spanned` 1.1.3 and `winnow` 1.0.5.
Limit legacy exceptions to exact versions and owners outside the new base. Keep the existing rules
on registries, Git sources and yanked crates. The boundary check rejects a duplicate in a new base
package's normal or build closure even when an old package has an exception.

| Member        | Dependency       | Major versions allowed | Check                                                                                                                          |
| ------------- | ---------------- | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| khive-channel | curve25519-dalek | 5 only                 | Verify the single major in both the workspace and a consumer resolution. Review a second major before accepting any expansion. |

The current channel pins 5.1.0 without default features. Can the consumer and channel resolve
one compatible major while preserving verification and interoperability? Keep the pin until
the answer is proved. Do not substitute a local cryptographic implementation.

### D5. Enforcement and review

The first change adds the two records and a checker under `scripts/` before `ci-gate`. It adds no
crate, external dependency or product change. `khive-abi` is the first base crate. It enters whole
under its own design, and its row in the table is the tree measured under D3 when it enters.

Run the boundary and budget check in the required CI gate on proposed changes and the assembled
train. Use trusted rules for the comparison, with base and head inputs pinned. If the checker
itself changes, require the old check on the proposed delta and the new negative fixtures.
Fail closed on incomplete metadata, a missing baseline or unparseable inputs. A verified
documentation-only or client-only change may reuse the exact unchanged inventory after matching
every relevant input. It must not require a Rust build.

Each PR names its layer, package or non-crate path, and the design clause it implements.
A new member, changed owner, new dependency edge or budget increase requires the corresponding
record change in the same PR. Put the ADR or issue reference on the changed line and require
architecture review of both files. A raised cap is a single referenced row change. A lower
cap needs no new allowance. Validate the actual delta. An unrelated row edit cannot approve it.
Read both the individual changes and the whole train against the same design.

Print the member, layer, measured lines, dependency counts, caps and remaining headroom once
per run. Show changes to owners, new executable targets and retired exceptions. At 08:00
America/New_York each Saturday, a repository script compares successive Saturday cuts on
first-parent main. It records both revisions, the catalog and budget changes, and a one-page
summary with per-layer totals, deltas, changed owners and raised caps. Attach the full member
table. When the records first land, generate the initial page from their recorded base.

### D6. Compatibility and accounting

For each connection compare supported feature combinations, test names, public API paths,
verb signatures, CLI flags, help, stored formats, migration bytes and observable success and
refusal cases. Map each retired test identity to an equivalent assertion and verify a negative
control. Preserve launch defaults, optional availability and data round trips. Report gross
retirements and net tracked lines and bytes, including fixtures, wrappers and tools. Moving code,
reformatting, hiding it behind generation or relocating an unchanged test earns no reduction.

The scoped handle applies the read-set qualification in [ADR-007](ADR-007-namespace.md) Rev 9 to
by-ID resolution inside a tenant on both engines. Preserve narrower resolution modes, literal
filter operands, endpoint checks and the qualified mailbox view. Test the same outcomes on both
engines. One tenant's schema and role grants remain isolated from every other tenant.

## Acceptance

- A new member without a row, a renamed prohibited edge, a target-only or test-only back edge,
  an unauthorized macro, an added lock package and an unapproved duplicate version each fail.
- A direct SQL fragment in an app, a new engine alias and a changed legacy fingerprint fail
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
- A package at a nested path such as `kernel/gate`, `substrate/db`, `services/search/score` or
  `apps/system/ws` is counted by the file-size lint, listed by the documented guide tables test
  and accepted by the SQL source census. Each tool has a fixture at such a path that passes only
  when the package is found, before the first nested member connects.
- Before the first nested connection, resolve files relative to each declared manifest. Test the
  file-size check on an oversized nested source, the guide on an omitted nested package and the
  SQL census on a nested package with known statements. Each must detect the same inputs as for
  a flat member. Independently test D3's line count on `test.rs`, `tests.rs`, `*_tests.rs`,
  `*_test.rs`, `test_support.rs` and a nested `tests/` directory. Keep the file-size check's
  separate exclusions. Reject missing or ambiguous ownership.

## Consequences

A package that cannot meet its cap must narrow its responsibility or obtain a reviewed decision
before connecting. Compatibility exports consume space. A single inventory makes that cost
visible and leaves the existing flat paths usable during incremental adoption.
