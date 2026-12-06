# Automatic embedding

`[embed] auto_embed = false` suppresses automatic embedding-model initialization
for `kkernel mcp`, `kkernel exec`, and the daemon request from `kkernel kg apply`.
This includes single- and multi-backend MCP startup, exec's daemon forwarding and local fallback, and the daemon identity
used by `exec --plan`. The default is `true`. MCP's explicit `--no-embed` still
suppresses initialization regardless of this setting.

```toml
[embed]
auto_embed = false

[[engines]]
name = "all-minilm-l6-v2"
```

The configuration continues to declare its engines. Explicit `kkernel reindex`
and engine/vector maintenance use those configured engines; automatic serving
policy does not disable an operator's explicit embedding operation. Existing
configuration validation and legacy-model comparison run before serving
suppression, so disabling automatic work does not hide an invalid declaration.

Exec and KG apply compute their daemon identities using the same serving policy
as MCP. Exec also applies this policy when constructing a local runtime.
A daemon with a different effective embedding configuration does not silently
accept that identity as equivalent.

The local `git-ingest` and `code-ingest` commands initialize their configured
engines independently of the serving policy.
`entity-type-backfill` explicitly disables embedding initialization for its
classification and repair work.
