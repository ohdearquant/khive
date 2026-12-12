# Reindex stale vectors

`kkernel reindex --stale-only` keeps a vector only when its stored text fingerprint
matches the current prepared document text. Missing vectors, changed text and
unknown provenance are re-embedded. The command's stale-selection counts retain
those four categories.

For each staged record group and model, reindex requests batch provenance from
the existing model/namespace-bound vector handle. SQLite shares one reader,
sidecar probe and prepared point statement across unique IDs. This changes read
work, not the meaning of the judgments or the embedding/write path.

If a backend reports batch provenance as unsupported, reindex retains the
per-record read fallback: a point Unsupported is unknown, while a missing vector
is missing. Other batch or point errors remain errors; they do not become unknown
provenance or an empty successful pass. A generic backend's default batch can
still perform individual point reads, so the batching API alone is not evidence
of fewer backend acquisitions.
