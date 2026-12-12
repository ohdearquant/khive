# ADR-227: Python Distribution

- **Status:** Accepted 2026-12-09
- **Date:** 2026-12-09
- **Supersedes:** [ADR-026](ADR-026-rust-binary-packaging.md)

## Context and scope

The npm packages described by ADR-026 are no longer built or published. The Python
client needs a distribution that supports a local daemon where available and a remote
service on other platforms. The daemon transport is Unix-only
([`serve.rs`](../../crates/khive-mcp/src/serve.rs)).

## Decision

Publish one distribution, `khive`, on PyPI at the workspace version. Platform wheels
for x86-64 and ARM64 Linux and macOS carry the `kkernel` binary in the wheel scripts
directory, alongside the environment's Python executable when installed. The release
reads platform tags from each binary. Linux builds target a glibc 2.31 floor; a binary
requiring a newer glibc version or a shared library outside the manylinux set is refused.

Windows and every other platform receive the pure wheel, containing the client and HTTP
transport to a remote service, without a local binary. Windows remains on the pure wheel
until a Windows transport for the daemon exists.

The wheel's `kkernel` is built with the `operations` Cargo feature, including the
knowledge graph, forms and operation packs. The daemon chooses which of the included
packs to load when it starts.

The client searches for `kkernel` in the `KKERNEL` environment variable, then in
the environment's normal and user scripts directories, and finally on `PATH`. When
`KKERNEL` is unset, this order gives the wheel's binary precedence over another
`kkernel` on `PATH`.

`Khive.local()` is opt-in and POSIX-only. When no daemon answers on the socket, it
starts `kkernel mcp --daemon` using the found binary; it never starts one over a live
daemon. A handle stops only the daemon it started. If startup fails, the error reports
the daemon's own refusal text. The cloud transport remains separate and unchanged.

PyPI publication uses the repository's PyPI token from the wheel workflow. A published release
uploads only when the repository variable `PYPI_PUBLISH` is `true`. A manual run of the workflow
builds and checks the ref it is given and never uploads. A release builds wheels only when its
commit is already on main; otherwise the workflow fails before any build.

## Consequences

Supported Linux and macOS installations can start a local daemon without a separate
binary installation. Other platforms can use the HTTP client with a remote service.
The pure wheel does not provide a local daemon binary.

## Acceptance

The wheel release produces and checks the pure wheel and each listed platform wheel,
refuses binaries outside the specified Linux compatibility limits, and applies the
publication gate above. Local startup reports daemon startup failures and preserves an
existing daemon. On Windows, the pure `py3-none-any` wheel installs and
`find_kkernel` raises `BinaryNotFoundError` when `KKERNEL` is unset and `PATH` is empty.
