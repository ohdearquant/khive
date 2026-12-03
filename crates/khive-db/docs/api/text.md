# Text Search (FTS5)

`SqliteTextSearch` (`crates/khive-db/src/stores/text.rs`) implements the
`TextSearch` capability trait over a SQLite FTS5 virtual table. This is the
function-specific technical reference for its write routing and the FTS5
query-sanitization pipeline, which has grown incrementally to close a series
of MATCH-expression syntax errors and false-negative matches.

## `with_writer` — WriterTask routing (ADR-067 Component A, Fork C slice 2)

See `crates/khive-db/src/stores/text.rs` — private method `with_writer`.

Resolves the pool-wide `WriterTask` at write time and routes through it when
available; a handle missed by construction outside Tokio is refreshed here.
Strict routing fails closed when no handle is available. Compatibility mode
falls back to the legacy standalone-connection / pool-mutex path and emits a
store-specific direct-route violation when the file-backed queue is enabled.

This is the routing point for `with_writer` callers whose closure is
DML-only (`delete_document`/`fts_delete`, `rebuild`/`fts_rebuild`): on the
flag-on path the closure runs inside the WriterTask's own transaction, so a
bare `BEGIN IMMEDIATE` would violate SQLite's nested-transaction rule.
`upsert_document`/`upsert_documents` (the single-doc and batch write methods)
perform the same write-time lookup before falling through this helper. A
non-strict `None` records only at the actual fallback seam; strict mode never
reaches it.

`rename_namespace` submits its DML-only read/delete/reinsert body through the
WriterTask when available, with the task owning the enclosing transaction. Its
compatibility fallback alone calls `with_writer_unmanaged` and supplies the
legacy explicit transaction; strict routing refuses before that fallback.

## Unicode normalization (NFC)

The text store folds text to Unicode Normalization Form C at both ends, through
one function, `fold_index_text`:

- At write, `insert_document_statement` (which every single-document insert,
  atomic unit and index repair builds on) and the batch upsert write `title` and
  `body` in NFC. `get_document` therefore returns the folded text.
- At read, `build_match_expr` folds the query before it is sanitized, so token
  lengths and phrase literals are taken from the same characters the columns
  hold. The short-token signals and each `term_stats` term are folded the same
  way. `count` reads no query text.

NFC joins canonically equivalent spellings: the CJK compatibility ideograph
U+F963 and its unified form U+5317 index and match as one character, as do a
decomposed `e` followed by U+0301 and the precomposed U+00E9. A character with no
canonical equivalent is left as it is, so simplified and traditional forms are
not converted into each other. Compatibility (NFKC) folding is not applied:
full-width Latin letters and ligatures keep their own spelling.

Rows indexed before the fold keep their stored spelling until they are written
again. `kkernel reindex --fts-only` rewrites every entity and note document of
the namespace it runs in.

## Short-term scan

The production tokenizer, `trigram`, indexes no term shorter than three
characters, so a query such as a one- or two-character CJK word, or `kv`, matches no row
through MATCH.
When every term of a query is shorter than three characters, the text store
answers it with a bounded substring scan after MATCH has run
(`stores/text/short_term_scan.rs`):

- **Terms.** A term is the literal MATCH quotes for it: the whole query in
  `Phrase` mode, each whitespace token in `AnyTerm` and `Plain` mode, after the
  NFC fold. A token that sanitizes to nothing is dropped, as MATCH drops it. A
  punctuated token is one term with its punctuation (`GB/s` is four
  characters, so that query is not short). ASCII letters match without case,
  as SQLite's `lower` folds them. Both `lower` and the term fold are
  ASCII-only, so a short non-ASCII term matches case-sensitively. `AnyTerm` keeps a row holding any term;
  `Plain` and `Phrase` keep a row holding every term.
- **Bound.** The scan reads at most a fixed number of the newest rows of the
  table, counted across every namespace, so its cost does not depend on the
  filter. The default is `DEFAULT_SHORT_TERM_SCAN_ROWS` (20,000);
  `TextSearch::search_report` takes the bound per call, and 0 turns the scan
  off. A matching row older than the bound is not found.
- **Report.** `search_report` returns `TextSearchReport { hits,
  short_term_scan }`. `short_term_scan` is `None` when the scan did not run and
  otherwise names `rows_examined`, `row_bound` and `stopped_at_bound`.
  `stopped_at_bound` is true when older rows exist beyond the ones read and the
  scan returned fewer hits than it was asked for, so a caller can tell an
  incomplete answer from an empty one. `search` and `search_with_options` run
  the scan with the default bound and return the hits alone.
- **Filter and order.** The scan applies the request's filter (namespaces,
  kinds, record kinds) with the same clause the MATCH arm uses, skips rows
  MATCH already returned, and fills only the room left under `top_k`. Its hits
  come after every MATCH hit, newest first, with scores that fall from 0.04 and
  stay above zero, below the 0.05 floor of a MATCH hit, and carry no snippet.
- **Mixed queries.** A query with any term of three or more characters is
  answered by MATCH alone. Under `trigram` a shorter term in it has no trigram
  and contributes nothing to the match.
- **Other tokenizers.** The scan runs only when the table's own definition
  names the `trigram` tokenizer. Under any other tokenizer short terms are
  indexed and MATCH answers them.

Which MATCH paths take the scan: the three gather modes of a search (ranked,
unranked, and ranked within a cap) all run it, through `search_report`.
`count` takes no query text; its only MATCH is the record-kind classifier, so
there is nothing to scan. `term_stats` reports what the index holds for each
term, and a short term holds nothing under `trigram`; a bounded scan count
beside index counts would mix a sample with a census, so it reports the index
only.

## FTS5 query sanitization pipeline

Three private functions cooperate to turn a raw user query into a safe FTS5
MATCH expression:

### `sanitize_fts5_query` — the primary two-pass sanitizer

See `crates/khive-db/src/stores/text.rs` — private fn `sanitize_fts5_query`.

1. **Replace** grouping/separator chars with spaces so adjacent tokens are
   not merged. This prevents `NEAR(smile,5)` from becoming `NEARsmile5`. It
   also keeps punctuated identifiers searchable: `khive-pack-memory` becomes
   `khive pack memory`, not `khivepackmemory`.
   Chars replaced with space: `(`, `)`, `,`, `:`, `-`, `.`, `/`
   (`/` added: FTS5's MATCH-expression parser rejects a bareword containing
   `/` as a syntax error, e.g. the throughput query `GB/s`)
2. **Remove** remaining FTS5 operator characters (`~`, `!` added; issue
   #388: `$` added — FTS5's MATCH-expression parser treats a bareword
   starting with, containing, or consisting solely of `$` as a syntax error
   regardless of tokenizer, e.g. the DSL-doc query `$prev.id`):
   `*`, `"`, `'`, `+`, `^`, `~`, `!`, `$`, `\0`, control characters

After character processing, split on whitespace and remove FTS5 keyword
tokens: AND, OR, NOT, NEAR.

### `sanitize_fts5_query_legacy_merged` — pre-#397 compatibility

See `crates/khive-db/src/stores/text.rs` — private fn `sanitize_fts5_query_legacy_merged`.

Hyphen and dot are stripped outright instead of being space-split, so
`khive-pack-memory` normalizes to the single merged bareword
`khivepackmemory` rather than three terms. Slash is still space-split
because this fallback only preserves the pre-#397 hyphen/dot behavior and
must not create a `GBs` alias for `GB/s`.

Used only to build the merged-form OR-alternative in
`sanitize_fts5_token_group` — never as the sole sanitized query. Content
indexed before #397, or under a tokenizer whose own token-splitting rules
collapse punctuation differently than the current space-split pass, may
still carry this merged token; kept as a fallback match term so those
documents stay reachable.

### `sanitize_fts5_token_group` — per-token OR-alternative assembly (#397)

See `crates/khive-db/src/stores/text.rs` — private fn `sanitize_fts5_token_group`.

#397 split punctuated identifiers (`khive-pack-memory` -> three terms
`khive pack memory`, ANDed together) so they are searchable as distinct
words. That is correct against content indexed with word-splitting
tokenizers (`unicode61`, and multi-word `trigram` content where each word is
long enough to trigram on its own), but two more cases need covering when
punctuation actually causes a split:

- A query for content that only ever matched the pre-#397 merged bareword
  (`khivepackmemory`) would silently stop matching — kept reachable via the
  legacy-merged alternative. The merged form is dropped only when it is a
  literal duplicate of an alternative already emitted into the expression
  (the split AND-group's own space-joined content, or the quoted literal
  phrase) — not merely when it equals the *concatenation* of the split
  terms, which for an ordinary punctuated identifier is always true and
  would suppress the legacy alternative unconditionally, leaving rows
  stored under the pre-#397 merged token unreachable under `unicode61`.
- Under the production `trigram` tokenizer, a split segment shorter than
  `FTS5_TRIGRAM_MIN_SAFE_LEN` (e.g. the `07`/`10` in a `2026-07-10` date)
  tokenizes to zero trigrams and silently drops out of its AND clause,
  broadening the match to anything sharing the longer segment (any `2026`,
  not just that date). Neither the plain split AND-group nor the merged
  form avoids this — both were checked empirically against a live
  `tokenize='trigram'` table and both either broaden or simply fail to
  match. The fix that works is a literal phrase-quoted alternative: FTS5
  matches it by exact substring under `trigram` (confirmed: quoting
  `"2026-07-10"` discriminates the exact day) and by exact adjacent
  sub-tokens under word tokenizers. So when any split segment is
  trigram-unsafe, the split AND-group is dropped entirely rather than
  paired with the merged/phrase alternatives — an OR would still admit its
  broadened matches. Retrieval stays correct (still matches the right
  content, still discriminates) at the cost of requiring adjacency for that
  token — the trade-off intended by the fix (khive #397): correctness over
  a marginally more lenient match.
- Punctuation outside the legacy sanitizer, such as `#`, `%`, and `=`, is
  invalid or meaningful FTS5 bareword syntax. Bareword alternatives are
  emitted only when every term is safe; the quoted phrase preserves the
  literal spelling for all other input.

All emitted readings are additive OR-alternatives otherwise — the result is
never a narrower match than any single (safe) form alone.
