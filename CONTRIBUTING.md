# Contributing to khive

## Getting Started

### Prerequisites

- Rust toolchain (stable, via [rustup](https://rustup.rs/))
- Deno (for CLI and documentation tools)

### Build

```sh
cd crates
cargo build --workspace
```

### Test

```sh
# Rust tests
cd crates
cargo test --workspace

# Deno CLI tests
cd cli
deno task test
```

### Lint and Format

```sh
# Rust
cd crates
cargo fmt --all
cargo clippy --workspace -- -D warnings

# Deno / docs
deno fmt docs/
```

### CI

The full CI pipeline is in `scripts/ci.sh` and can be run locally with:

```sh
make ci
```

The Rust test and doctest phases run under a fresh temporary `HOME`, while preserving the
caller's `CARGO_HOME` and `RUSTUP_HOME`. This keeps the store-isolation tripwire meaningful on a
workstation that is also running a khive daemon: accidental default-path writes are detected in
the temporary home, and unrelated writes to the operator's live `~/.khive` store cannot make the
suite fail. Tests that need persistent fixtures must pass an explicit temporary `db_path` rather
than depend on the operator's home directory.

Individual targets: `make check`, `make clippy`, `make test`, `make fmt`.

A pull request that changes only crate source under `crates/` and Markdown runs its build, test and
clippy phases for the crates it changed and every crate that depends on them, and skips the coverage
jobs; `CI gate` reports the scope it took. The dependents come from the workspace's own code map, and
`scripts/ci-test-scope.py` states the rules. A change to a workflow, a CI script (including
`scripts/ci.sh`), a `Cargo.toml` or `Cargo.lock`, cargo and toolchain configuration, or any path
outside crate source runs the full suite, and so does every push to `main`.

Pull requests from this repository's own `work/` branches are built and tested on a dedicated host
before review. Related changes can be combined in a `train/` pull request, which runs the ordinary
pull-request checks on the proposed merged tree. The optional benchmark and audit workflows skip
same-repository `work/` pull requests and run for `train/` pull requests. Existing integration push
triggers and post-merge `main` checks remain in place.

## Pull Request Workflow

1. Fork the repository and create a feature branch from `main`.
2. Make your changes. All new public APIs require tests.
3. Ensure `cargo test --workspace` and `cargo clippy --workspace -- -D warnings` pass.
4. Open a pull request against `main`. Describe what changed and why.

### Verb Contract Changes

A pull request that adds, removes, or changes a verb's request or response field must
name its governing ADR change in the PR body. The same rule applies to documented
response behavior, including budgets and ordering. Link the ADR amendment in the
same diff or the separate amendment PR, and identify the clauses it changes. Use the
verb's API documentation and architecture records to identify the governing ADRs.

Do not merge a contract change without that reference. The governing amendment must
be accepted before its dependent implementation merges; preparing an implementation
does not accept a Proposed amendment. For a refactor or fix that preserves the
contract, explicitly state that the contract is unchanged and give the relevant
evidence in the PR body.

If this rule catches a second contract drift incident, file a separate issue for a
lint that maps verbs to their governing ADRs and checks the PR's changes and stated
contract preservation.

## Architecture

Design decisions are recorded as Architecture Decision Records (ADRs) in
[`docs/adr/`](docs/adr/). Read `docs/adr/README.md` for an index and the
ADR format. Non-trivial changes to crate boundaries, public APIs, or the
pack system should be accompanied by a new or updated ADR.

## Code Style

- Follow standard Rust idioms. Clippy with `-D warnings` is enforced in CI.
- Keep public API surface minimal and well-documented.
- Avoid `unwrap()` in library code; propagate errors with `thiserror` types.
- New packs must implement `PackRuntime` and register via `inventory::submit!`.

## License

Contributions are accepted under the [Apache-2.0 license](LICENSE).
