# Postgres Text Search Ranking Comparison

This document measures how the Postgres full-text search implementation (`crates/khive-db-postgres/src/text.rs`, migration `002-text-search.pgsql`) ranks results relative to the existing SQLite FTS5 implementation (`crates/khive-db/src/stores/text.rs`), as required by ADR-228 (R3).

The two backends do **not** produce identical rankings or identical match sets. They use different tokenization, stemming, field weighting, and scoring functions. The tables below record the exact measured differences on a fixed corpus so callers can see where behavior agrees and where it diverges.

## Ranking engines compared

| Engine                                                              | Tokenization & normalization                                                                                                                                                                                                                                                                                        | Indexed fields & weights                                              | Scoring function                                                                                                                            |
| ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| **Postgres** (`PostgresStores`)                                     | Unicode NFC fold + dual GIN `tsvector` columns: `search_tsv` (`english` Snowball stemming + stop words over CJK/Latin boundary-split text for pure ASCII queries) and `search_ngram_tsv` (positional CJK unigrams + bigrams and lowercased `simple` non-CJK tokens for CJK, mixed CJK+Latin, and non-ASCII queries) | `title` weight `A` (1.0), `body` weight `B` (0.4)                     | `ts_rank_cd(tsv, tsq, 1)` (cover density divided by `1 + log(length)`), tie-broken by `subject_id ASC`, min-max normalized to `[0.05, 1.0]` |
| **SQLite `trigram`** (`Fts5TextSearch`, production default)         | Unicode NFC fold + FTS5 `trigram` tokenizer (case-insensitive 3-char substrings, no stemming, no stop words)                                                                                                                                                                                                        | `title` weight `1.0`, `body` weight `1.0`, `record_kind` weight `0.0` | FTS5 BM25 + short-token reordering (1–2 char digits / uppercase pairs), min-max normalized to `[0.05, 1.0]`                                 |
| **SQLite `unicode61`** (`Fts5TextSearch`, word-tokenizer reference) | Unicode NFC fold + FTS5 `unicode61` tokenizer (word boundaries, no stemming, no stop words)                                                                                                                                                                                                                         | `title` weight `1.0`, `body` weight `1.0`, `record_kind` weight `0.0` | FTS5 BM25 + short-token reordering, min-max normalized to `[0.05, 1.0]`                                                                     |

## Benchmark corpus and reproduction

The corpus and queries are defined in [`crates/khive-db-postgres/tests/text_live/ranking.rs`](../../crates/khive-db-postgres/tests/text_live/ranking.rs) (`ranking_comparison_corpus_against_sqlite`):

- **32 short documents** (`D01`–`D32`, deterministic UUIDs `00000000-0000-4000-8000-000000000001` for `id = 1` through `00000000-0000-4000-8000-000000000020` for `id = 32`, hex `0x01`–`0x20`) spanning definitions, decisions, procedures, and observations in one namespace (`ranking_corpus`).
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

| Query | Mode      | Filter                   | Query text                    | Postgres top-5            | SQLite `trigram` top-5    | Overlap (`∩`) | Order identical          |
| ----- | --------- | ------------------------ | ----------------------------- | ------------------------- | ------------------------- | ------------- | ------------------------ |
| `Q01` | `Plain`   | —                        | `postgres connection pooler`  | `D02, D01, D03`           | `D01, D02, D03`           | 3/3 (3/5)     | No (top-1 differs)       |
| `Q02` | `Plain`   | —                        | `transaction isolation`       | `D04, D05`                | `D04, D05`                | 2/2 (2/5)     | Yes                      |
| `Q03` | `Phrase`  | —                        | `transaction mode pooler`     | `D01`                     | `D01`                     | 1/1 (1/5)     | Yes                      |
| `Q04` | `AnyTerm` | —                        | `checkpoint vacuum wal`       | `D12, D14, D13, D31`      | `D12, D14, D13, D31`      | 4/4 (4/5)     | Yes                      |
| `Q05` | `Plain`   | —                        | `running migrations`          | `D09, D11, D08`           | _(empty)_                 | 0/3 (0/5)     | No (SQLite misses)       |
| `Q06` | `Plain`   | —                        | `schema qualification`        | `D07`                     | `D07`                     | 1/1 (1/5)     | Yes                      |
| `Q07` | `Plain`   | —                        | `khive-pack-memory`           | `D15, D16`                | `D15, D16, D17`           | 2/3 (2/5)     | No (extra hit in SQLite) |
| `Q08` | `Plain`   | —                        | `immutable procedure version` | `D18, D19`                | `D18, D19`                | 2/2 (2/5)     | Yes                      |
| `Q09` | `Plain`   | —                        | `KV cache`                    | `D21, D22`                | `D21, D22, D23`           | 2/3 (2/5)     | No (extra hit in SQLite) |
| `Q10` | `Plain`   | `record_kind=definition` | `vector search`               | `D24, D25`                | `D24, D25`                | 2/2 (2/5)     | Yes                      |
| `Q11` | `Plain`   | —                        | `900 GB/s`                    | `D29, D27, D28`           | `D29, D28, D27`           | 3/3 (3/5)     | No (ranks 2–3 swapped)   |
| `Q12` | `AnyTerm` | —                        | `snapshot backup restore`     | `D30, D31, D32, D14, D04` | `D30, D31, D14, D32, D04` | 5/5 (5/5)     | No (ranks 3–4 swapped)   |
| `Q13` | `Plain`   | —                        | `postgres`                    | `D25, D02, D03, D17, D30` | `D25, D02, D17, D03, D31` | 4/5 (4/5)     | No (ranks 3–5 differ)    |
| `Q14` | `Plain`   | —                        | `transaction`                 | `D01, D04, D09, D03, D05` | `D01, D09, D04, D14, D03` | 4/5 (4/5)     | No (ranks 2–5 differ)    |
| `Q15` | `Plain`   | —                        | `schema`                      | `D07, D09, D06, D08, D10` | `D07, D09, D06, D08, D31` | 4/5 (4/5)     | No (rank 5 differs)      |

Summary across the 15 queries against SQLite `trigram`:

- **Exact ordered list match:** 6 / 15 queries (`Q02`, `Q03`, `Q04`, `Q06`, `Q08`, `Q10`).
- **Top-1 agreement:** 13 / 15 queries (diverges on `Q01` and `Q05`).
- **Broad >5-hit cutoff queries (`Q12`–`Q15`):** 17 / 20 shared top-5 slots (85% set overlap; 4/5 on `Q13`, `Q14`, `Q15`, and 5/5 on `Q12`), with rank-order differences on all four queries.
- **Total shared hits across all 15 queries:** 39 shared documents out of 45 Postgres hits and 44 SQLite `trigram` hits (mean Jaccard over returned sets: 0.82).

### Postgres vs SQLite FTS5 `unicode61` (reference)

| Query | Postgres top-5            | SQLite `unicode61` top-5  | Overlap (`∩`) | Order identical                                       |
| ----- | ------------------------- | ------------------------- | ------------- | ----------------------------------------------------- |
| `Q01` | `D02, D01, D03`           | `D01, D02`                | 2/3 (2/5)     | No (`unicode61` misses plural `connections` in `D03`) |
| `Q02` | `D04, D05`                | `D04, D05`                | 2/2 (2/5)     | Yes                                                   |
| `Q03` | `D01`                     | `D01`                     | 1/1 (1/5)     | Yes                                                   |
| `Q04` | `D12, D14, D13, D31`      | `D12, D14, D13, D31`      | 4/4 (4/5)     | Yes                                                   |
| `Q05` | `D09, D11, D08`           | _(empty)_                 | 0/3 (0/5)     | No                                                    |
| `Q06` | `D07`                     | `D07`                     | 1/1 (1/5)     | Yes                                                   |
| `Q07` | `D15, D16`                | `D15, D16, D17`           | 2/3 (2/5)     | No                                                    |
| `Q08` | `D18, D19`                | `D18, D19`                | 2/2 (2/5)     | Yes                                                   |
| `Q09` | `D21, D22`                | `D21, D22`                | 2/2 (2/5)     | Yes                                                   |
| `Q10` | `D24, D25`                | `D24, D25`                | 2/2 (2/5)     | Yes                                                   |
| `Q11` | `D29, D27, D28`           | `D29, D27, D28`           | 3/3 (3/5)     | Yes                                                   |
| `Q12` | `D30, D31, D32, D14, D04` | `D30, D31, D14, D04, D32` | 5/5 (5/5)     | No                                                    |
| `Q13` | `D25, D02, D03, D17, D30` | `D25, D02, D17, D01, D03` | 4/5 (4/5)     | No                                                    |
| `Q14` | `D01, D04, D09, D03, D05` | `D01, D09, D04, D05, D14` | 4/5 (4/5)     | No                                                    |
| `Q15` | `D07, D09, D06, D08, D10` | `D07, D09, D08, D31, D06` | 4/5 (4/5)     | No                                                    |

Summary against SQLite `unicode61`: 8 / 15 exact ordered matches, 13 / 15 top-1 agreement, 38 shared documents out of 45 Postgres hits and 42 SQLite `unicode61` hits.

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
5. **CJK, mixed CJK+Latin, and non-English queries.**
   Handled through the dual-column mechanism (`search_ngram_tsv` plus CJK/Latin boundary splitting on `search_tsv`); see the dedicated CJK & multilingual section below for the mechanism rationale and measured comparison against SQLite.
6. **Exact lookups are unaffected (ADR-228 R4).**
   Callers that require deterministic exact resolution by id, key, or exact name must use the B-tree / unique index lookup paths, never ranked text search.

## CJK and multilingual search

### Mechanism choice and justification

Two candidate mechanisms were evaluated on stock Postgres 17 (`en_US.UTF-8`, ICU `en-US`, with only the `pg_trgm` extension already installed by migration `002-text-search.pgsql`) behind the transaction-mode pooler:

1. **Second query path over `pg_trgm` (`gin_trgm_ops`): rejected as the primary CJK search path.**
   Live probing on this Postgres 17 server (`pg_trgm_multibyte_cjk_behavior_under_server_collation` in `crates/khive-db-postgres/tests/text_live/mod.rs`) shows why `pg_trgm` alone cannot satisfy CJK substring search or ranking:
   - `pg_trgm` extracts 3-character trigrams per word padded with two leading spaces and one trailing space. For the 6-character Chinese run `中国北京城市`, `show_trgm` emits 7 hashed trigrams; for the 2-character query `北京`, `show_trgm` emits 3 trigrams (`'  北'`, `' 北京'`, `'北京 '`, each quoted to show its padding).
   - Overlap `show_trgm('中国北京城市') && show_trgm('北京')` is **`false`**, `similarity('中国北京城市', '北京')` is **`0.0`**, and `word_similarity('北京', '中国北京城市')` is **`0.0`**. `pg_trgm` only overlaps a 2-character CJK query at a word-start boundary (such as `北京` against `北京城`) via leading space padding.
   - Consequently, `ILIKE '%北京%'` extracts zero trigrams from a 2-character interior pattern and degrades to a full sequential scan; 1-character CJK queries have the same problem; and even 3-character interior substrings (`北京城` inside `中国北京城市`) produce `similarity = 0.1` and `word_similarity = 0.25`, both below `pg_trgm`'s default `%` (0.3) and `<%` (0.6) thresholds.
   - Separately, Postgres's default text search parser treats contiguous CJK+Latin text such as `東京とPostgresの連携` or `한국어SQLite테스트` as a single `word` token, so pure-Latin queries (`Postgres`, `SQLite`, `KV`, `Rust`) miss mixed-script documents unless the index splits CJK/Latin boundaries at write time.

2. **Maintained positional n-gram `tsvector` column (`search_ngram_tsv`) + CJK/Latin boundary splitting on `search_tsv`: chosen.**
   Migration `002-text-search.pgsql` maintains two GIN-indexed `tsvector` columns on `{schema}.text_documents`, populated on every upsert inside the write transaction with no extra extensions and no session state:
   - **`search_tsv` (`english`)**: runs `to_tsvector('english', ...)` over `title` (weight `A`) and `body` (weight `B`) after inserting a space only at CJK ↔ non-CJK alphanumeric boundaries. For pure English documents (no CJK characters), the input string is borrowed unchanged, keeping English indexing identical and preserving `Q01`–`Q15` rankings. For mixed CJK+Latin documents (`東京とPostgresの連携`, `KVキャッシュ量子化`, `北京Rust開発`, `한국어SQLite테스트`), Latin/ASCII tokens are extracted cleanly so pure-Latin queries match them through `search_tsv`.
   - **`search_ngram_tsv` (language-neutral positional unigrams + bigrams + `simple` words)**: indexes every CJK character `c_i` as both unigram `c_i` and (when `i + 1 < L`) bigram `c_i c_{i+1}` at the same position `p + i`, and every non-CJK word (Latin, European accented letters, Cyrillic, Greek, Arabic, Hebrew, Devanagari, digits) as a single lowercased lexeme at `p`, with `title` at weight `A`, `body` at weight `B`, and a 1-position gap between `title` and `body` so `Phrase` queries never bridge across fields.
   - **Query routing**:
     - Pure ASCII queries use `search_tsv` (`english`), preserving English Snowball stemming, English stop words (`"the and of"` → empty), and exact `Q01`–`Q15` rankings.
     - Queries containing any CJK character or any non-ASCII alphabetic character use `search_ngram_tsv`:
       - 1-character CJK queries emit `'c'` (single-key GIN lookup).
       - 2-character CJK queries emit `'c0c1'` (single-key GIN lookup with zero false-positive rechecks).
       - `L >= 3` CJK runs emit consecutive bigrams `'c0c1' <-> 'c1c2' <-> ...` spanning `L` positions, chained to adjacent segments with `<2>` (after an `L >= 2` CJK run) or `<->` (after a word or 1-char CJK run).
       - `Plain` AND-joins per-whitespace-token clauses (`&`), `AnyTerm` OR-joins them (`|`), and `Phrase` chains all segments in positional order.
       - Non-English alphabetic queries with non-ASCII letters (French `un an de recherche sur les bases de données`, Spanish `búsqueda no encontrada`, German `Überprüfung der Straße`, Russian, Greek, Arabic, Hebrew, Devanagari) bypass English stop-word deletion and English Snowball stemming.
       - _Documented trade-off_: because `TextSearchRequest` carries no language tag, a pure-ASCII non-English word that is also an English stop word (such as French `an` or `or` queried alone with no accented words) still routes to `english` so English stop-word behavior does not regress.

### CJK benchmark corpus and reproduction

The CJK and mixed-script corpus is defined in [`crates/khive-db-postgres/tests/text_live/ranking.rs`](../../crates/khive-db-postgres/tests/text_live/ranking.rs) (`cjk_ranking_comparison_corpus_against_sqlite`):

- **18 short documents** (`C01`–`C18`, deterministic UUIDs `00000000-0000-4000-8000-000000000101` for `id = 1` through `00000000-0000-4000-8000-000000000112` for `id = 18`, hex `0x101`–`0x112`) spanning Simplified Chinese (`C01`–`C06`), Japanese Kanji/Hiragana/Katakana (`C07`–`C12`), Korean spaced and agglutinative text (`C13`–`C18`), and unspaced mixed CJK+Latin titles and bodies (`C03`, `C06`, `C08`, `C09`, `C10`, `C14`, `C15`).
- **12 queries** (`CQ01`–`CQ12`) evaluated with `top_k = 5` and `snippet_chars = 0` across `Plain`, `Phrase`, and `AnyTerm` modes.

To reproduce against Postgres 17:

```sh
cd crates
KHIVE_TEST_POSTGRES_REQUIRED=1 \
KHIVE_TEST_POSTGRES_URL='postgres://postgres:postgres@127.0.0.1:54322/postgres?sslmode=disable' \
cargo test -p khive-db-postgres --features postgres --test live cjk_ranking_comparison_corpus_against_sqlite -- --nocapture
```

### Measured CJK top-5 results and overlap

| Query  | Mode      | Query text         | Postgres top-5            | SQLite `trigram` top-5    | `∩` vs `trigram` | SQLite `unicode61` top-5 | `∩` vs `unicode61` |
| ------ | --------- | ------------------ | ------------------------- | ------------------------- | ---------------- | ------------------------ | ------------------ |
| `CQ01` | `Plain`   | `北京`             | `C03, C01, C05, C02`      | `C05, C03, C02, C01`      | 4/4 (4/5)        | _(empty)_                | 0/4 (0/5)          |
| `CQ02` | `Plain`   | `城市规划`         | `C01`                     | `C01`                     | 1/1 (1/5)        | _(empty)_                | 0/1 (0/5)          |
| `CQ03` | `Plain`   | `北京 方案`        | `C05, C02, C01`           | `C05, C02, C01`           | 3/3 (3/5)        | _(empty)_                | 0/3 (0/5)          |
| `CQ04` | `Phrase`  | `北京 城市`        | `C01, C02`                | _(empty)_                 | 0/2 (0/5)        | _(empty)_                | 0/2 (0/5)          |
| `CQ05` | `Plain`   | `検索`             | `C07, C09, C10, C08, C12` | `C12, C10, C09, C08, C07` | 5/5 (5/5)        | _(empty)_                | 0/5 (0/5)          |
| `CQ06` | `Plain`   | `タワー`           | `C07, C11`                | `C07, C11`                | 2/2 (2/5)        | _(empty)_                | 0/2 (0/5)          |
| `CQ07` | `Plain`   | `全文検索`         | `C07, C09, C12`           | `C07, C12, C09`           | 3/3 (3/5)        | _(empty)_                | 0/3 (0/5)          |
| `CQ08` | `Plain`   | `데이터베이스`     | `C14, C15, C16`           | `C14, C16, C15`           | 3/3 (3/5)        | `C14`                    | 1/3 (1/5)          |
| `CQ09` | `Phrase`  | `한국어 검색 엔진` | `C13`                     | `C13`                     | 1/1 (1/5)        | `C13`                    | 1/1 (1/5)          |
| `CQ10` | `Plain`   | `東京 Postgres`    | `C08, C09`                | `C06, C08, C09, C15`      | 2/4 (2/5)        | _(empty)_                | 0/2 (0/5)          |
| `CQ11` | `Phrase`  | `東京とPostgres`   | `C08`                     | `C08`                     | 1/1 (1/5)        | _(empty)_                | 0/1 (0/5)          |
| `CQ12` | `AnyTerm` | `北京 タワー 검색` | `C13, C18, C03, C01, C07` | `C07, C11`                | 1/5 (1/5)        | `C13, C18, C15, C17`     | 2/5 (2/5)          |

Summary across the 12 CJK and mixed-script queries:

- **Postgres vs SQLite `trigram` (production default):** 26 shared documents out of 32 Postgres hits and 29 SQLite `trigram` hits; identical result set on 9 / 12 queries, identical ordered list on 5 / 12 queries (`CQ02`, `CQ03`, `CQ06`, `CQ09`, `CQ11`), top-1 agreement on 7 / 12 queries.
- **Postgres vs SQLite `unicode61` (reference):** 4 shared documents out of 32 Postgres hits and 6 SQLite `unicode61` hits; `unicode61` returns zero hits on 9 / 12 queries because it only matches space-delimited tokens.

Measured causes of CJK divergence between Postgres and SQLite `trigram`:

1. **2-character CJK ranking (`CQ01`, `CQ05`).**
   Postgres indexes 2-character CJK bigrams directly in `search_ngram_tsv` and ranks them with `ts_rank_cd` (title weight `A`, body weight `B`), placing title+body hits (`C03`, `C01` for `北京`; `C07` for `検索`) at the top. SQLite `trigram` cannot index terms under 3 characters and falls back to `short_term_scan`, which returns the same matching sets in newest-`rowid` order (`C05, C03, C02, C01` and `C12, C10, C09, C08, C07`).
2. **2-character CJK terms mixed with ≥ 3-character terms (`CQ10`, `CQ12`).**
   When a query mixes a 2-character CJK term with a ≥ 3-character term, SQLite `trigram` neither indexes the 2-character term nor triggers `short_term_scan`:
   - In `Plain` mode (`CQ10`: `東京 Postgres`), SQLite drops `東京` from the `MATCH` AND-clause and returns non-Tokyo documents (`C06`, `C15`) alongside `C08` and `C09`; Postgres enforces both terms and returns only `C08, C09`.
   - In `AnyTerm` mode (`CQ12`: `北京 タワー 검색`), SQLite drops `北京` and `검색`, matching only `タワー` (`C07, C11`); Postgres matches all three scripts (`C13, C18, C03, C01, C07`).
3. **Spaced CJK phrases against unspaced runs (`CQ04`).**
   For `Phrase` query `北京 城市`, Postgres checks consecutive token adjacency (`'北京' <2> '城市'`) and matches `中国北京城市规划` (`C01`) and `中国北京城市建设` (`C02`) while rejecting non-adjacent occurrences. SQLite `trigram` requires a literal ASCII space inside `"北京 城市"` and returns zero hits on unspaced Chinese text.
4. **3+ character CJK BM25 vs cover-density ordering (`CQ07`, `CQ08`).**
   On `全文検索` (`CQ07`) and Korean `데이터베이스` (`CQ08`, matching both standalone and particle-suffixed `데이터베이스에서` / `데이터베이스의`), Postgres and SQLite `trigram` return the exact same document sets and the same top-1 hit (`C07` and `C14`), swapping ranks 2–3 due to cover-density length normalization vs FTS5 BM25.
