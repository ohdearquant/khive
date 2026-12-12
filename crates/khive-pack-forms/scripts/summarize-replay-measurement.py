#!/usr/bin/env python3
"""Summarize an actual successful #7313 owner run; refuse incomplete/zero-test logs."""

import json
import re
import statistics
import sys
from pathlib import Path

PREFIX = "forms_replay_measurement "
ITEMS = (32, 128, 512)
RULES = (8, 32, 128)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def nonnegative_integer(value):
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def summarize(path):
    text = path.read_text(encoding="utf-8")
    text = re.sub(r"\x1b\[[0-9;]*m", "", text)
    require(
        re.search(r"test result: ok\. 1 passed; 0 failed; 0 ignored;", text),
        "the exact ignored selector must finish with one passed test",
    )
    rows = [json.loads(line.split(PREFIX, 1)[1]) for line in text.splitlines() if PREFIX in line]
    configs = [row for row in rows if row.get("kind") == "configuration"]
    require(len(configs) == 1, "expected one configuration record")
    config = configs[0]
    expected = {
        "schema": 1,
        "items": list(ITEMS),
        "rules": list(RULES),
        "validation_warmups": 2,
        "validation_samples": 5,
        "validation_batch": 10,
        "replay_warmups": 1,
        "replay_samples": 3,
        "timing_unit": "nanoseconds",
    }
    for key, value in expected.items():
        require(config.get(key) == value, f"unexpected {key} configuration")

    shapes = {}
    validation = {}
    replay = {}
    for row in rows:
        kind = row.get("kind")
        if kind == "configuration":
            continue
        pair = (row.get("items"), row.get("rules"))
        require(pair[0] in ITEMS and pair[1] in RULES, "unexpected matrix shape")
        if kind == "shape":
            require(pair not in shapes, "duplicate shape record")
            require(row.get("leaves") == pair[1], "expected one scoped leaf per rule")
            for key in ("nodes", "edges", "json_bytes"):
                require(nonnegative_integer(row.get(key)) and row[key] > 0, f"invalid {key}")
            require(row.get("log") == 0, "fixture unexpectedly contains decision log entries")
            shapes[pair] = row
        elif kind == "validation":
            key = (*pair, row.get("sample"))
            require(key not in validation and key[2] in range(5), "duplicate/invalid validation sample")
            require(row.get("iterations") == 10, "unexpected validation batch length")
            for name in ("necessity_ns", "premises_ns", "origin_ns", "all_ns"):
                require(nonnegative_integer(row.get(name)), f"invalid {name}")
            validation[key] = row
        elif kind == "replay":
            key = (*pair, row.get("sample"))
            require(key not in replay and key[2] in range(3), "duplicate/invalid replay sample")
            require(nonnegative_integer(row.get("elapsed_ns")), "invalid replay time")
            replay[key] = row
        else:
            raise ValueError(f"unexpected record kind: {kind!r}")

    pairs = {(items, rules) for items in ITEMS for rules in RULES}
    require(set(shapes) == pairs, "the run did not complete all nine shapes")
    require(set(validation) == {(*pair, sample) for pair in pairs for sample in range(5)},
            "expected all 45 validation samples")
    require(set(replay) == {(*pair, sample) for pair in pairs for sample in range(3)},
            "expected all 27 replay samples")

    result = []
    for pair in sorted(pairs):
        row = dict(shapes[pair])
        row.pop("kind")
        samples = [validation[(*pair, sample)] for sample in range(5)]
        for name in ("necessity", "premises", "origin", "all"):
            row[f"{name}_median_ns_per_call"] = statistics.median(
                sample[f"{name}_ns"] / sample["iterations"] for sample in samples
            )
        times = [replay[(*pair, sample)]["elapsed_ns"] for sample in range(3)]
        row["replay_median_ns"] = statistics.median(times)
        row["replay_min_ns"] = min(times)
        row["replay_max_ns"] = max(times)
        row["premises_ns_per_leaf_node_edge"] = (
            row["premises_median_ns_per_call"] / (row["leaves"] * (row["nodes"] + row["edges"]))
        )
        result.append(row)
    return {"log": str(path), "configuration": config, "measurements": result}


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: summarize-replay-measurement.py OWNER_RUN.log")
    try:
        print(json.dumps(summarize(Path(sys.argv[1])), indent=2))
    except (OSError, ValueError, TypeError, KeyError) as error:
        raise SystemExit(f"measurement not complete: {error}") from error
