# Postgres Text Search Ranking Comparison

This document measures how the Postgres full-text search implementation (`crates/khive-db-postgres/src/text.rs`, migration `002-text-search.pgsql`) ranks results relative to the existing SQLite FTS5 implementation (`crates/khive-db/src/stores/text.rs`), as required by ADR-228 (R3).

The two backends do **not** produce identical rankings or identical match sets. They use different tokenization, stemming, field weighting, and scoring functions. The tables below record the exact measured differences on a fixed corpus so callers can see where behavior agrees and where it diverges.

## Ranking engines compared

| Engine | Tokenization & normalization | Indexed fields & weights | Scoring function |
| --- | --- | --- | --- |
| **Postgres** (`PostgresStores`) | Unicode NFC fold + `english` `tsvector` (Snowball stemming, English stop words) | `title` weight `A` (1.0), `body` weight `B` (0.4) | `ts_rank_cd(search_tsv, tsq, 1)` (cover density divided by `1 + log(length)`), tie-broken by `subject_id ASC`, min-max normalized to `[0.05, 1.0]` |
| **SQLite `trigram`** (`Fts5TextSearch`, production default) | Unicode NFC fold + FTS5 `trigram` tokenizer (case-insensitive 3-char substrings, no stemming, no stop words) | `title` weight `1.0`, `body` weight `1.0`, `record_kind` weight `0.0` | FTS5 BM25 + short-token reordering (1–2 char digits / uppercase pairs), min-max normalized to `[0.05, 1.0]` |
| **SQLite `unicode61`** (`Fts5TextSearch`, word-tokenizer reference) | Unicode NFC fold + FTS5 `unicode61` tokenizer (word boundaries, no stemming, no stop words) | `title` weight `1.0`, `body` weight `1.0`, `record_kind` weight `0.0` | FTS5 BM25 + short-token reordering, min-max normalized to `[0.05, 1.0]` |

## Benchmark corpus and reproduction

The corpus and queries are defined in [`crates/khive-db-postgres/tests/text_live/ranking.rs`](../../crates/khive-db-postgres/tests/text_live/ranking.rs) (`ranking_comparison_corpus_against_sqlite`):

- **32 short documents** (`D01`–`D32`, deterministic UUIDs `00000000-0000-4000-8000-000000000001` through `00000000-0000-4000-8000-000000000020`) spanning definitions, decisions, procedures, and observations in one namespace (`ranking_corpus`).
- **15 queries** (`Q01`–`Q15`) evaluated with `top_k = 5` and `snippet_chars = 0`, covering `Plain`, `Phrase`, and `AnyTerm` modes, English inflection, hyphenated crate names, short acronyms (`KV`), slash units (`900 GB/s`), `record_kind` filtering, and broad single-term queries with more than 5 matching documents (`Q13`–`Q15`).

To reproduce the numbers against a live Postgres 17 instance:

```sh
cd crates
KHIVE_TEST_POSTGRES_REQUIRED=1 \
KHIVE_TEST_POSTGRES_URL='postgres://postgres:postgres@127.0.0.1:54322/postgres?sslmode=disable' \
cargo test -p khive-db-postgres --features postgres --test live ranking_comparison_corpus_against_sqlite -- --nocapture
```

## Measured top-5 results and overlap

Overlap is reported as `|PG ∩ SQLite| / min(5, max(|PG|, |SQLite|))` beside the raw intersection count out of 5 (`|PG ∩ SQLite| / 5`), because narrow queries return fewer than 5 documents in total.

### Postgres vs SQLite FTS5 `trigram` (production default)

| Query | Mode | Filter | Query text | Postgres top-5 | SQLite `trigram` top-5 | Overlap (`∩`) | Order identical |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `Q01` | `Plain` | — | `postgres connection pooler` | `D02, D01, D03` | `D01, D02, D03` | 3/3 (3/5) | No (top-1 differs) |
| `Q02` | `Plain` | — | `transaction isolation` | `D04, D05` | `D04, D05` | 2/2 (2/5) | Yes |
| `Q03` | `Phrase` | — | `transaction mode pooler` | `D01` | `D01` | 1/1 (1/5) | Yes |
| `Q04` | `AnyTerm` | — | `checkpoint vacuum wal` | `D12, D14, D13, D31` | `D12, D14, D13, D31` | 4/4 (4/5) | Yes |
| `Q05` | `Plain` | — | `running migrations` | `D09, D11, D08` | *(empty)* | 0/3 (0/5) | No (SQLite misses) |
| `Q06` | `Plain` | — | `schema qualification` | `D07` | `D07` | 1/1 (1/5) | Yes |
| `Q07` | `Plain` | — | `khive-pack-memory` | `D15, D16` | `D15, D16, D17` | 2/3 (2/5) | No (extra hit in SQLite) |
| `Q08` | `Plain` | — | `immutable procedure version` | `D18, D19` | `D18, D19` | 2/2 (2/5) | Yes |
| `Q09` | `Plain` | — | `KV cache` | `D21, D22` | `D21, D22, D23` | 2/3 (2/5) | No (extra hit in SQLite) |
| `Q10` | `Plain` | `record_kind=definition` | `vector search` | `D24, D25` | `D24, D25` | 2/2 (2/5) | Yes |
| `Q11` | `Plain` | — | `900 GB/s` | `D29, D27, D28` | `D29, D28, D27` | 3/3 (3/5) | No (ranks 2–3 swapped) |
| `Q12` | `AnyTerm` | — | `snapshot backup restore` | `D30, D31, D32, D14, D04` | `D30, D31, D14, D32, D04` | 5/5 (5/5) | No (ranks 3–4 swapped) |
| `Q13` | `Plain` | — | `postgres` | `D25, D02, D03, D17, D30` | `D25, D02, D17, D03, D31` | 4/5 (4/5) | No (ranks 3–5 differ) |
| `Q14` | `Plain` | — | `transaction` | `D01, D04, D09, D03, D05` | `D01, D09, D04, D14, D03` | 4/5 (4/5) | No (ranks 2–5 differ) |
| `Q15` | `Plain` | — | `schema` | `D07, D09, D06, D08, D10` | `D07, D09, D06, D08, D31` | 4/5 (4/5) | No (rank 5 differs) |

Summary across the 15 queries against SQLite `trigram`:

- **Exact ordered list match:** 6 / 15 queries (`Q02`, `Q03`, `Q04`, `Q06`, `Q08`, `Q10`).
- **Top-1 agreement:** 13 / 15 queries (diverges on `Q01` and `Q05`).
- **Broad >5-hit cutoff queries (`Q12`–`Q15`):** 17 / 20 shared top-5 slots (85% set overlap; 4/5 on `Q13`, `Q14`, `Q15`, and 5/5 on `Q12`), with rank-order differences on all four queries.
- **Total shared hits across all 15 queries:** 39 shared documents out of 45 Postgres hits and 45 SQLite `trigram` hits (mean Jaccard over returned sets: 0.81).

### Postgres vs SQLite FTS5 `unicode61` (reference)

| Query | Postgres top-5 | SQLite `unicode61` top-5 | Overlap (`∩`) | Order identical |
| --- | --- | --- | --- | --- |
| `Q01` | `D02, D01, D03` | `D01, D02` | 2/3 (2/5) | No (`unicode61` misses plural `connections` in `D03`) |
| `Q02` | `D04, D05` | `D04, D05` | 2/2 (2/5) | Yes |
| `Q03` | `D01` | `D01` | 1/1 (1/5) | Yes |
| `Q04` | `D12, D14, D13, D31` | `D12, D14, D13, D31` | 4/4 (4/5) | Yes |
| `Q05` | `D09, D11, D08` | *(empty)* | 0/3 (0/5) | No |
| `Q06` | `D07` | `D07` | 1/1 (1/5) | Yes |
| `Q07` | `D15, D16` | `D15, D16, D17` | 2/3 (2/5) | No |
| `Q08` | `D18, D19` | `D18, D19` | 2/2 (2/5) | Yes |
| `Q09` | `D21, D22` | `D21, D22` | 2/2 (2/5) | Yes |
| `Q10` | `D24, D25` | `D24, D25` | 2/2 (2/5) | Yes |
| `Q11` | `D29, D27, D28` | `D29, D27, D28` | 3/3 (3/5) | Yes |
| `Q12` | `D30, D31, D32, D14, D04` | `D30, D31, D14, D04, D32` | 5/5 (5/5) | No |
| `Q13` | `D25, D02, D03, D17, D30` | `D25, D02, D17, D01, D03` | 4/5 (4/5) | No |
| `Q14` | `D01, D04, D09, D03, D05` | `D01, D09, D04, D05, D14` | 4/5 (4/5) | No |
| `Q15` | `D07, D09, D06, D08, D10` | `D07, D09, D08, D31, D06` | 4/5 (4/5) | No |

Summary against SQLite `unicode61`: 8 / 15 exact ordered matches, 13 / 15 top-1 agreement, 38 shared documents total.

## Measured causes of divergence

1. **English stemming (`Q01`, `Q05`, `Q12`, `Q15`).**
   Postgres uses the `english` dictionary, which stems `running` → `run`, `migrations` → `migrat`, `connections` → `connect`, `restoring` → `restor`, and `schemas` → `schema`. SQLite FTS5 (`trigram` and `unicode61`) performs no stemming: `Q05` (`running migrations`) returns `D09, D11, D08` on Postgres and zero hits on SQLite. On `Q01` (`postgres connection pooler`), `D03` only contains plural `connections`, which matches Postgres by stemming and SQLite `trigram` by substring, but misses SQLite `unicode61`.
2. **Title vs body weighting and cover density (`Q01`, `Q11`, `Q12`, `Q13`, `Q14`, `Q15`).**
   Postgres assigns weight `A` (1.0) to `title` and weight `B` (0.4) to `body` and scores with `ts_rank_cd(..., 1)` (cover density with log-length normalization, no corpus IDF). SQLite FTS5 uses BM25 with equal `1.0, 1.0` column weights and corpus IDF, and ignores term proximity.
   - On `Q01`, Postgres puts `D02` (`Stateless Postgres Connections`) ahead of `D01` (`Transaction-Mode Connection Pooler`) because `D02` has two title hits (`postgres`, `connections`) and an adjacent `connection pooler` cover in the body; SQLite BM25 ranks `D01` first due to `pooler`'s higher IDF in `D01`'s short title.
   - On `Q11` (`900 GB/s`), Postgres ranks `D27` (`900 GB/s` adjacent) ahead of `D28` (`6.8 GB/s ... 900 MB/s` separated); SQLite `trigram` BM25 ignores proximity and ranks shorter `D28` ahead of `D27`.
   - On `Q13`–`Q15`, all three single-term queries match 6–10 documents; Postgres and SQLite share 4 of the top 5 on each query, differing on the lower ranks where title weighting vs BM25 document-length saturation diverge (for example `Q15` places `D10` `"Concurrent Migration Runner"` at rank 5 on Postgres vs `D31` on SQLite).
3. **Hyphenated compound identifiers (`Q07`).**
   For `khive-pack-memory`, Postgres `plainto_tsquery('english', ...)` requires the compound hyphenated lexeme (`'khive-pack-memori'`) in addition to its split parts (`'khive' & 'pack' & 'memori'`), so only `D15` and `D16` match. SQLite emits an OR-alternative `(khive pack memory)` so `D17` (which mentions `khive-storage`, `pack`, and `memory` separately) also matches.
4. **Short tokens under 3 characters (`Q09`).**
   Postgres indexes `kv` directly as a lexeme and requires both `kv` and `cache` in `Plain` mode (`D21, D22`). SQLite's `trigram` tokenizer produces zero trigrams for `KV`, so `KV` drops out of the MATCH AND clause and admits `D23` (`Disk Cache Eviction`), which is merely ranked below `D21` and `D22` by the short-token reordering pass.
5. **Unspaced CJK substrings (not in `Q01`–`Q15`, documented behavioral difference).**
   Postgres's `english` parser treats a contiguous CJK run (such as `北京城`) as a single token, so a 2-character substring query (`北京`) will not match via `search_tsv` alone, whereas SQLite FTS5 `trigram` falls back to its bounded short-term substring scan. Exact-token CJK queries (such as `北京城`, including NFC-folded compatibility ideographs like `U+F963`) match on both backends.
6. **Exact lookups are unaffected (ADR-228 R4).**
   Callers that require deterministic exact resolution by id, key, or exact name must use the B-tree / unique index lookup paths, never ranked text search.
