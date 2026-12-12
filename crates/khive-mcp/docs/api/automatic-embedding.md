# Automatic embedding during serving

The selected configuration file can disable built-in automatic embedding:

```toml
[embed]
auto_embed = false
```

MCP server construction applies this setting after validating the selected file and
comparing legacy embedding declarations with the configured engines. It uses the same
built-in model suppression as `--no-embed`: ordinary writes, startup backfill and
query-vector fallback have no built-in provider to call. Explicit custom provider
registration keeps its existing behavior.

Omitting `auto_embed` or setting it to `true` preserves the configured engines. The
existing `--no-embed` / `KHIVE_NO_EMBED` control still forces them off. No force-on
setting is introduced. Invalid declarations remain errors; disabling automatic
embedding does not bypass configuration validation.

Library hosts constructing a serving runtime use
`khive_mcp::serve::resolve_serving_runtime_config`, or its variants that retain the
database anchor and deferred actor ownership. Their `RuntimeConfigInputs` retain the
existing explicit no-embed choice. Engine declarations are compared before suppression,
so disabling serving does not manufacture a legacy model or dimension mismatch.

Explicit maintenance uses `resolve_runtime_config` and its existing variants. That
resolver retains the selected engines when `auto_embed` is false; its explicit
`no_embed` input still disables them. This preserves explicit reindex independently
of the automatic serving policy. A host must choose the resolver for the work it runs.

The effective engine set continues to participate in daemon configuration identity.
A serving configuration whose engines were disabled cannot silently reuse a daemon
serving the enabled engine set. Entity field selection and the legacy model,
dimensions and device declarations retain their existing diagnostics.
