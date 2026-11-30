"""Time model-key discovery for field-limited provenance purges on stock SQLite."""

import sqlite3
from pathlib import Path
from statistics import median
from time import perf_counter


ROOT = Path(__file__).resolve().parents[2]
SCHEMA = ROOT / "crates/khive-db/sql/043-vector-provenance.sql"
DISCOVERY = ROOT / "crates/khive-runtime/sql/vector_purge_model_keys.sql"
PREVIOUS = (
    "SELECT DISTINCT model_key FROM main.vector_provenance "
    "WHERE model_key = ?1 COLLATE NOCASE AND namespace = ?2"
)


def measure(db, models, discovery):
    # The former query runs once per discovered vec0 table. The new query
    # reads all exact spellings once and groups them by the validated ASCII key.
    def previous():
        return {
            model: {row[0] for row in db.execute(PREVIOUS, (model, "local"))}
            for model in models
        }

    def current():
        result = {model: set() for model in models}
        for (key,) in db.execute(discovery):
            folded = key.lower()
            if folded in result:
                result[folded].add(key)
        return result

    assert previous() == current()
    samples = {"previous": [], "current": []}
    for repeat in range(5):
        runs = (("previous", previous), ("current", current))
        for name, read in (reversed(runs) if repeat % 2 else runs):
            start = perf_counter()
            read()
            samples[name].append((perf_counter() - start) * 1000)
    return median(samples["previous"]), median(samples["current"])


def main():
    db = sqlite3.connect(":memory:")
    db.executescript(SCHEMA.read_text())
    models = [f"model_{n:02}" for n in range(32)]
    db.executemany(
        "INSERT INTO vector_provenance(model_key, subject_id, namespace, embedding_digest) "
        "VALUES (?, ?, ?, ?)",
        (
            (
                models[n % 32].upper() if n % 64 < 32 else models[n % 32],
                str(n), "foreign" if n % 5 == 0 else "local", "a" * 64,
            )
            for n in range(100_000)
        ),
    )
    db.commit()
    discovery = DISCOVERY.read_text()
    print(f"SQLite {sqlite3.sqlite_version}, 100000 rows, 64 distinct spellings")
    db.execute("BEGIN IMMEDIATE")
    for row in db.execute("EXPLAIN QUERY PLAN " + discovery):
        print(row[3])
    for count in (1, len(models)):
        old, new = measure(db, models[:count], discovery)
        print(f"Models: {count}, previous {old:.3f} ms, current {new:.3f} ms (median)")
    db.rollback()
    db.close()


if __name__ == "__main__":
    main()
