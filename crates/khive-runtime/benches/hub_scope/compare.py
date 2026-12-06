#!/usr/bin/env python3
"""Compare two owner-run Criterion hub outputs; refuse missing/empty evidence."""

import argparse
import json
import math
import re
from pathlib import Path

CASE = re.compile(r"runtime_hub_scope/(neighbors|traverse)/(1|3)_backends/(1000|10000)_neighbors")
EXPECTED = {(verb, backends, degree) for verb in ("neighbors", "traverse")
            for backends in (1, 3) for degree in (1000, 10000)}


def read_run(directory):
    rows = {}
    for metadata in directory.rglob("new/benchmark.json"):
        data = json.loads(metadata.read_text())
        match = CASE.fullmatch(data.get("full_id", ""))
        if match is None:
            continue
        key = (match[1], int(match[2]), int(match[3]))
        if key in rows:
            raise ValueError(f"duplicate scenario: {key}")
        estimates = json.loads(metadata.with_name("estimates.json").read_text())
        samples = json.loads(metadata.with_name("sample.json").read_text())
        iterations, times = samples["iters"], samples["times"]
        if len(iterations) < 10 or len(iterations) != len(times):
            raise ValueError(f"qualified ten-sample run required: {key}")
        if not all(isinstance(value, (int, float)) and not isinstance(value, bool)
                   and math.isfinite(value) and value > 0 for value in iterations + times):
            raise ValueError(f"invalid or zero measurement: {key}")
        median = estimates["median"]
        for value in (median["point_estimate"], median["confidence_interval"]["lower_bound"],
                      median["confidence_interval"]["upper_bound"]):
            if not isinstance(value, (int, float)) or isinstance(value, bool) or not math.isfinite(value) or value <= 0:
                raise ValueError(f"invalid median estimate: {key}")
        rows[key] = {"median_ns": median, "samples": len(iterations),
                     "iterations": sum(iterations), "evidence": str(metadata.parent)}
    if set(rows) != EXPECTED:
        raise ValueError(f"expected exactly eight scenarios; missing={sorted(EXPECTED - set(rows))}")
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", type=Path, required=True)
    parser.add_argument("--after", type=Path, required=True)
    parser.add_argument("--before-revision", required=True)
    parser.add_argument("--after-revision", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    for revision in (args.before_revision, args.after_revision):
        if not re.fullmatch(r"[0-9a-f]{40}", revision):
            parser.error("each revision must be an exact 40-hex commit")
    before, after = read_run(args.before), read_run(args.after)
    rows = []
    for key in sorted(EXPECTED):
        old, new = before[key], after[key]
        rows.append({"operation": key[0], "backends": key[1], "hub_degree": key[2],
                     "before": old, "after": new,
                     "median_ratio": new["median_ns"]["point_estimate"] / old["median_ns"]["point_estimate"]})
    args.output.write_text(json.dumps({"before_revision": args.before_revision,
                                      "after_revision": args.after_revision,
                                      "statistic": "Criterion median estimate, nanoseconds; ratio is advisory",
                                      "rows": rows}, indent=2) + "\n")
    print("| Operation | Backends | Hub degree | Before median (ms) | After median (ms) | Ratio |")
    print("| --- | --- | --- | --- | --- | --- |")
    for row in rows:
        old = row["before"]["median_ns"]["point_estimate"] / 1_000_000
        new = row["after"]["median_ns"]["point_estimate"] / 1_000_000
        print(f"| {row['operation']} | {row['backends']} | {row['hub_degree']} | {old:.6f} | {new:.6f} | {row['median_ratio']:.4f} |")


if __name__ == "__main__":
    main()
