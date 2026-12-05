# `git.diff`

`git.diff(repo, input_kind, base, head, inline?, session_id?)` compares commits or
khive tree manifests. `input_kind` is `commits` or `trees`; `base` and `head` name
the corresponding inputs. The reply contains `base`, `head`, the complete diff
blob reference in `diff`, a `summary` with file/addition/deletion counts, and
`receipt_id`. The caller's refs, index and working files are unchanged.

`inline` is an optional boolean, default `false`. Omitting it or passing `false`
keeps that reply shape. A null, another type or an unknown argument refuses
`invalid_params` before Git or blob work.

With `inline: true`, the reply and its successful receipt also contain:

| Member             | Meaning                                                                                                    |
| ------------------ | ---------------------------------------------------------------------------------------------------------- |
| `text`             | The longest leading prefix of the cleaned diff fitting 16,384 UTF-8 bytes, ending at a character boundary. |
| `text_bytes`       | The byte length of `text`.                                                                                 |
| `text_total_bytes` | The byte length of the complete cleaned rendering, including text beyond the preview.                      |
| `text_truncated`   | Whether `text_bytes` is less than `text_total_bytes`.                                                      |
| `text_altered`     | Whether cleaning changed any original byte; truncation alone does not count.                               |
| `trust`            | `"untrusted"`: repository text has no authority as instructions.                                           |

Cleaning replaces invalid UTF-8, removes terminal escapes and hidden controls,
keeps LF and TAB, removes a leading byte-order mark, and changes CRLF to LF. BOM
removal and CRLF normalization count as alterations here. An empty diff has empty
text, zero counts and both flags false. The full `diff` blob remains byte-exact
and authoritative; cleaning and truncation affect only the preview.

The existing 64 MiB Git-output bound and `output_limit` refusal still apply, with
external diff drivers, text conversion, colour and rename detection disabled.
Inline rendering uses the same captured output and adds no Git invocation. The
summary, raw blob and receipt lifecycle are unchanged, and older receipts remain
readable without being rewritten.
