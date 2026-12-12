# Recall exclusions

`memory.recall` accepts `exclude_ids`, an optional array of full UUID strings:

```text
memory.recall(query="deployment decision", limit=5, exclude_ids=["87fc679f-199d-45da-897c-8e95ec26956b"])
```

Use the `full_id` from an earlier result. Prefixes, names, malformed UUIDs, and
non-string array members are refused. Complete UUID spellings accepted by the UUID
parser refer to the same identity; duplicate entries have no extra effect. An
omitted, null, or empty array excludes nothing. IDs are compared directly with
retrieved memory IDs, without a lookup or a disclosure of whether a supplied ID
exists. Unknown or unreadable IDs therefore have no effect.

Exclusion happens after visibility, liveness, expiry, and memory-kind hydration,
before fusion assigns ranks. Excluded memories also do not count toward the
number of eligible candidates used to decide whether to widen retrieval. A first
candidate window filled by previously seen IDs can therefore widen and fill the
requested page from the next eligible memories instead of filtering an already
limited result.

Refill remains bounded by the existing candidate cap, retry-round limit, corpus
exhaustion, and request deadline. Other filters, scoring, and the token budget
still apply. A caller that disables widening or exhausts these bounds can receive
fewer than `limit` results even when a larger search could find more. This option
does not introduce pagination or an unbounded corpus scan.

The excluded memories are not changed, deleted, or suppressed for other callers.
Only selected results enter the recall's existing serving event and ledger. Tag
filters, `exclude_tags`, `prefer_tags`, namespace scope, and result presentation
keep their existing semantics. The `memory.recall_fuse` diagnostic applies the
same ID exclusion before fusion; raw candidate collection still shows its raw
retrieval stage.
