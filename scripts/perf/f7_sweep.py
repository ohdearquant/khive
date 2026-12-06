#!/usr/bin/env python3
"""Run the F7 writer sweep: one load-harness run per point, each against its own scratch daemon.

The run order is fixed before the first run and written to plan.json in the output directory:

  1. A/A: the first process count twice, back to back, attempt log on. The difference between the two bounds the
     noise of the harness itself at that count.
  2. Sweep: every process count once, attempt log on.
  3. Paired arm at --paired-workers: --paired-rounds rounds of one run with the attempt log off and one with it on,
     adjacent in time. The order flips each round (off-on, on-off, ...) so drift does not land on one arm. Client
     latency is pooled per arm over the rounds, and the cost line states on minus off at p50 and p99 per op class.
  4. Burst points, when --burst-sizes is given: one run per size at --paired-workers, attempt log on, with that many
     extra arrivals at one instant every --burst-every seconds on top of the steady rate. Each run states how many
     bursts missed the --burst-deadline-ms drain deadline (late, or any arrival refused, failed or unfinished) and how
     many drained late (completed arrivals past the deadline, or an arrival that was not refused never completing,
     whatever the refusals). The knee line names the smallest size with a burst that drained late, and names apart
     the sizes whose bursts missed only through refused arrivals. Bursts add arrivals to a run of fixed length, so a
     burst run offers fewer seconds than a sweep run at the same rate.
  5. Optional overload arm: explicit worker count, total rate, measured baseline ceiling, queue capacity and
     admission deadline. It runs in another scratch daemon with strict writer routing. Its report separates store
     refusals from harness refusals and uncertain outcomes for every class. Harness refusals remain counted but
     do not fail this overload-only check; actual typed queue saturation must still be observed. Unknown outcomes,
     other failures and outstanding requests fail it. The supplied ceiling is not measured by this script, and
     harness-refused arrivals do not prove that offered load reached the daemon. Queue-capacity admission is not
     total request latency: missing admission evidence stays
     UNVERIFIED even when all requests drained and typed store refusals were observed.
     Only this arm scopes attempt/saturation capture to its preallocated request-ID range. Setup and read-back
     keep their ordinary calls but do not consume that telemetry budget. Every sink startup must confirm the range.

Each run gets its own directory under --out with the harness report (harness.json), the harness log and the sink
directory the daemon wrote (sink/), which is kept. Every attempt-log run prints the attempts expected, rows written,
sequence gaps, drop counter and loss bound, then its point verdict (writer_attempt_report.py). A run whose loss bound
is over --loss-limit is VOID and runs again, up to --void-retries more times; the void runs stay on the record. In the
paired arm the whole round runs again, off and on in the same order, so the two stay adjacent. A round still VOID
after its retries leaves both arms. For rounds with failed or outstanding arrivals, the sweep reports completed
client latency separately for both arms. The cost line pools clean rounds. A run with the attempt log off must
leave no writer_attempt row in its sink: one there means the variable reached a daemon it should not have, and
the paired arm is BROKEN.

A BROKEN sweep point retains all earlier readings and stops the remaining sweep. When an earlier sweep point was
WITHIN or OUTSIDE, the planned paired rounds still run at the highest such process count, and the sweep still exits
2. Their actual count is recorded in summary.json. With no valid earlier point, the sweep stops immediately.

Every run, both paired arms included, shortens the sink heartbeat and waits for it to settle before teardown
(bench_load_harness.py SINK_HEARTBEAT_MS and SINK_SETTLE_S), which a default daemon does not do. The closing lines
state the heartbeat and settle the runs recorded.

The script reports; it never asserts an envelope. Exit 0 when every point has a reading, 1 when a point is still
VOID after its retries or no paired round was clean enough to pool, 2 when an input could not support a reading
(BROKEN). An overload arm with failed or incomplete acceptance also exits 1. A line before the cost line says how many paired rounds left both arms for failed or outstanding arrivals.
"""

from __future__ import annotations

import argparse
import json
import math
import pathlib
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import writer_attempt_report as war  # noqa: E402

HARNESS = pathlib.Path(__file__).parent / "bench_load_harness.py"


def plan_runs(workers, *, aa, paired_workers, paired_rounds, burst_sizes=(), overload=None):
    """The ordered list of runs: A/A pair at the first count, the sweep, the alternating paired arm, the bursts."""
    if not workers:
        raise ValueError("at least one process count is needed")
    runs = []
    if aa:
        runs += [{"name": "aa-1", "workers": workers[0], "attempt_log": True, "role": "aa"},
                 {"name": "aa-2", "workers": workers[0], "attempt_log": True, "role": "aa"}]
    runs += [{"name": f"sweep-{w}", "workers": w, "attempt_log": True, "role": "sweep"} for w in workers]
    for r in range(paired_rounds):
        order = (False, True) if r % 2 == 0 else (True, False)
        for log_on in order:
            runs.append({"name": f"pair-{r + 1}-{'on' if log_on else 'off'}", "workers": paired_workers,
                         "attempt_log": log_on, "role": "pair", "round": r + 1})
    runs += [{"name": f"burst-{b}", "workers": paired_workers, "attempt_log": True, "role": "burst", "burst_size": b}
             for b in burst_sizes]
    if overload is not None:
        runs.append({**overload, "name": "overload", "attempt_log": True, "role": "overload"})
    return runs


def harness_argv(run, run_dir, args, python=sys.executable):
    workers = run["workers"]
    if workers % args.workers_per_tenant:
        raise ValueError(f"{workers} processes do not split into tenants of {args.workers_per_tenant}")
    rate = run["rate_per_s"] if run.get("role") == "overload" else workers * args.rate_per_worker
    ops_per_worker = max(1, math.ceil(rate * args.seconds / workers)) if run.get("role") == "overload" else max(
        1, math.ceil(args.rate_per_worker * args.seconds))
    argv = [python, str(HARNESS), "--mode", args.mode, "--workers", str(workers),
            "--tenants", str(workers // args.workers_per_tenant), "--ops-per-worker", str(ops_per_worker),
            "--arrival-rate", repr(rate), "--mix", args.mix,
            "--worker-timeout", repr(args.worker_timeout),
            "--sink-dir", str(run_dir / "sink"), "--report", str(run_dir / "harness.json")]
    if args.packs:
        argv += ["--packs", args.packs]
    if run["attempt_log"]:
        argv.append("--writer-attempt-log")
    if run.get("burst_size"):
        argv += ["--burst-size", str(run["burst_size"]), "--burst-every", repr(args.burst_every)]
    if run.get("role") == "overload":
        argv += ["--writer-capture-arrivals", "--write-routing", "strict", "--write-queue-capacity", str(run["queue_capacity"]),
                 "--write-admission-deadline-ms", str(run["deadline_ms"])]
    return argv


def overload_report(run, arrival, timing=None):
    """Validate class accounting without confusing response duration with capacity-admission wait."""
    expected = {"routing": "strict", "queue_capacity": run["queue_capacity"], "deadline_ms": run["deadline_ms"]}
    admission = arrival.get("writer_admission")
    if not isinstance(admission, dict) or any(type(admission.get(k)) is not type(v) or admission[k] != v
                                               for k, v in expected.items()):
        raise war.ReportError("overload writer admission settings do not match the explicit run plan")
    if arrival.get("configured_rate_per_s") != run["rate_per_s"]:
        raise war.ReportError("overload offered rate does not match the explicit run plan")
    echoes = admission.get("saturation_deadline_echo_mismatches")
    if not isinstance(echoes, list):
        raise war.ReportError("overload report has no typed saturation deadline echo evidence")
    classes = arrival.get("classes")
    if not isinstance(classes, dict) or not classes:
        raise war.ReportError("overload report has no per-class outcome accounting")
    keys = ("submitted", "completed", "failed", "refused", "outstanding", "store_refused", "outcome_unknown",
            "other_failed", "queue_saturated")
    totals = dict.fromkeys(keys, 0)
    details, observed_late, missing_late = {}, 0, False
    records = arrival.get("records")
    if not isinstance(records, list) or any(not isinstance(r, dict) or r.get("op") not in classes for r in records):
        raise war.ReportError("overload arrival records do not match reported classes")
    for op, row in classes.items():
        if not isinstance(row, dict) or any(type(row.get(k)) is not int or row[k] < 0 for k in keys):
            raise war.ReportError(f"overload {op}: missing or invalid outcome count")
        if row["failed"] != row["store_refused"] + row["outcome_unknown"] + row["other_failed"]:
            raise war.ReportError(f"overload {op}: failed outcomes do not match their typed partition")
        if row["submitted"] != sum(row[k] for k in ("completed", "failed", "refused", "outstanding")):
            raise war.ReportError(f"overload {op}: arrival outcomes do not conserve submitted requests")
        if row["queue_saturated"] > row["store_refused"]:
            raise war.ReportError(f"overload {op}: saturation count exceeds store refusals")
        if "late_admission" not in row or (row["late_admission"] is not None and
                (type(row["late_admission"]) is not int or not 0 <= row["late_admission"] <=
                 row["submitted"] - row["refused"])):
            raise war.ReportError(f"overload {op}: invalid or missing admission evidence")
        late = row["late_admission"] if timing is None else (
            timing["late_by_class"].get(op, 0) if timing["complete"] or op in timing["late_by_class"] else None
        )
        missing_late |= late is None
        observed_late += late or 0
        matched = [r for r in records if r["op"] == op]
        if row["submitted"] != len(matched) or any(row[k] != sum(r.get("state") == k for r in matched)
                                                  for k in ("completed", "failed", "refused", "outstanding")):
            raise war.ReportError(f"overload {op}: class counts do not match arrival records")
        roundtrip = row.get("saturation_reply_roundtrip_micros")
        if row["queue_saturated"] and (type(roundtrip) not in (int, float) or
                                       not math.isfinite(roundtrip) or roundtrip < 0):
            raise war.ReportError(f"overload {op}: missing or invalid saturation roundtrip")
        for key in keys:
            totals[key] += row[key]
        details[op] = {**{k: row[k] for k in keys}, "late_admission": late,
                       "saturation_reply_roundtrip_micros": roundtrip}
    counts = arrival.get("counts")
    if not isinstance(counts, dict) or any(type(counts.get(k)) is not int or counts[k] != totals[k]
                                          for k in ("submitted", "completed", "failed", "refused", "outstanding")):
        raise war.ReportError("overload class totals do not match the arrival totals")
    if totals["submitted"] == 0:
        raise war.ReportError("overload arm offered no requests")
    failures = []
    # This isolated arm intentionally overloads admission. Keep harness refusals
    # visible, while requiring real store saturation independently below.
    for key in ("outcome_unknown", "outstanding", "other_failed"):
        if totals[key]:
            failures.append(f"{key}={totals[key]}")
    if not totals["queue_saturated"]:
        failures.append("no typed queue saturation observed; supplied load did not demonstrate saturation")
    if echoes:
        failures.append("typed saturation deadline does not match the configured bound")
    totals["late_admission"] = None if missing_late else observed_late
    timing_complete = timing is not None and timing["complete"]
    deadline = "FAIL" if observed_late else ("PASS" if timing_complete else "UNVERIFIED")
    return {"verdict": "FAIL" if failures or deadline == "FAIL" else ("PASS" if timing_complete else "INCOMPLETE"),
            "load_acceptance": "FAIL" if failures else "PASS", "load_failures": failures,
            "admission_deadline_acceptance": deadline,
            "admission_timing": timing,
            "admission_evidence_gap": None if timing_complete else "Complete per-request queue-capacity timing was "
                                                                  "unavailable in the writer sink.",
            "writer_admission": {**expected, "saturation_deadline_echo_mismatches": echoes},
            "offered_rate_per_s": run["rate_per_s"],
            "baseline_ceiling_per_s": run["ceiling_per_s"], "baseline_source": "caller-supplied measurement",
            "classes": details, "totals": totals}


def verify_capture_scope(arrival, sink):
    """Require producer confirmation before interpreting an overload's scoped evidence."""
    prefix = arrival.get("request_id_prefix")
    records = arrival.get("records")
    if not isinstance(records, list) or any(not isinstance(row, dict) for row in records):
        raise war.ReportError("overload capture needs an ordered list of arrival records")
    count = len(records)
    if (type(prefix) is not int or not 0 < prefix < (1 << 32)
            or arrival.get("request_id_sequence_bits") != 20 or not 0 < count <= (1 << 20)):
        raise war.ReportError("overload capture needs a valid 32-bit prefix and bounded 20-bit arrival sequence")
    start = prefix << 20
    if any(type(row.get("sequence")) is not int or row["sequence"] != sequence
           or type(row.get("request_id")) is not int or row["request_id"] != start + sequence
           for sequence, row in enumerate(records)):
        raise war.ReportError("overload capture records must carry the exact dense sequence and request-ID cohort")
    expected = {"request_id_min": start, "request_id_max_exclusive": start + count}
    capture = arrival.get("writer_capture")
    if not isinstance(capture, dict) or any(type(capture.get(k)) is not int or capture[k] != v
                                            for k, v in expected.items()):
        raise war.ReportError("overload capture range does not match its planned arrivals")
    for name, lines in sink.items():
        for segment in war.parse_sink_lines(lines):
            startup = segment["startup"] or {}
            if any(type(startup.get("capture_" + k)) is not int or startup["capture_" + k] != v
                   for k, v in expected.items()):
                raise war.ReportError(f"overload sink {name} did not confirm the requested capture range")
            for row in segment["attempts"] + segment["saturations"]:
                request_id = row.get("request_id")
                if type(request_id) is not int or not start <= request_id < start + count:
                    raise war.ReportError(f"overload sink {name} emitted {row['kind']} outside its confirmed cohort")


def read_sink(sink_dir):
    files = sorted(pathlib.Path(sink_dir).glob("writer_timeouts.*.ndjson"))
    return {f.name: f.read_text().splitlines() for f in files}


def attempt_rows(sink):
    return sum(len(segment["attempts"]) for lines in sink.values() for segment in war.parse_sink_lines(lines))


# bench_load_harness.DRAIN_TIMEOUT_CRASH; a test compares the two.
DRAIN_TIMEOUT_CRASH = "open-loop drain exceeded --worker-timeout"


def drain_timeout_only(harness, harness_rc):
    """True when the harness failed only because arrivals were outstanding at its drain timeout.

    A drain-timeout-only report has outstanding arrivals and no separate worker or daemon failure."""
    errors = harness.get("smoke_errors") or []
    outstanding = (harness.get("arrival") or {}).get("counts", {}).get("outstanding")
    return (bool(outstanding) and harness_rc in (0, 1) and bool(errors)
            and all(str(error).endswith(f": {DRAIN_TIMEOUT_CRASH}") for error in errors))


def read_run(run, run_dir, *, loss_limit, util_limit, queue_p99_limit_micros, harness_rc, burst_deadline_s=None):
    """One run's reading: the point report for a log-on run, client latency and a row count for a log-off run.

    A harness that failed for any reason but arrivals left outstanding at its drain timeout supports no reading,
    including a run where that timeout came with another error. A drain timeout alone is a reading: the point says
    how many arrivals never finished."""
    try:
        harness = json.loads((run_dir / "harness.json").read_text())
    except (OSError, ValueError) as exc:
        raise war.ReportError(f"{run['name']}: the harness exited {harness_rc} and left no readable report "
                              f"({type(exc).__name__}: {exc}); its output is in harness.log") from exc
    if not isinstance(harness, dict):
        raise war.ReportError(f"{run['name']}: the harness report is a {type(harness).__name__}, not an object")
    arrival = harness.get("arrival") or {}
    if not arrival.get("records"):
        raise war.ReportError(f"{run['name']}: the harness report holds no arrival records "
                              f"(smoke_result={harness.get('smoke_result')}, errors={harness.get('smoke_errors')})")
    if (harness_rc != 0 or harness.get("smoke_result") != "PASS") and not drain_timeout_only(harness, harness_rc):
        raise war.ReportError(f"{run['name']}: the harness exited {harness_rc} with "
                              f"smoke_result={harness.get('smoke_result')} for a reason other than a drain timeout "
                              f"alone (errors={harness.get('smoke_errors')})")
    sink = read_sink(run_dir / "sink")
    if run.get("role") == "overload":
        verify_capture_scope(arrival, sink)
    if not run["attempt_log"]:
        rows = attempt_rows(sink)
        if rows:
            raise war.ReportError(f"{run['name']}: attempt log off, but the sink holds {rows} writer_attempt rows")
        return {"verdict": "OFF", "arrival": arrival, "sink_files": sorted(sink)}
    point = war.build_point_report(arrival, sink, loss_limit=loss_limit, util_limit=util_limit,
                                   queue_p99_limit_micros=queue_p99_limit_micros, burst_deadline_s=burst_deadline_s)
    if run.get("burst_size") and not point["burst_drain"]:
        raise war.ReportError(f"{run['name']}: a burst run whose arrival records carry no burst")
    if run.get("role") == "overload":
        timing = war.admission_deadline_evidence(arrival["records"], sink, deadline_ms=run["deadline_ms"],
                                                 dropped=point["loss"]["dropped"])
        overload = overload_report(run, arrival, timing)
        return {"verdict": "VOID" if point["verdict"] == "VOID" else overload["verdict"],
                "arrival": arrival, "point": point, "overload": overload}
    return {"verdict": point["verdict"], "arrival": arrival, "point": point}


def unfinished(arrival):
    counts = arrival.get("counts") or {}
    return counts.get("failed", 0) + counts.get("outstanding", 0)


def run_line(run, reading):
    head = f"[{run['name']}] workers={run['workers']}"
    if reading["verdict"] == "OFF":
        counts = reading["arrival"].get("counts", {})
        return (f"{head} attempt log off; arrivals {counts.get('submitted')} completed {counts.get('completed')} "
                f"failed {counts.get('failed', 0)} refused {counts.get('refused', 0)} "
                f"outstanding {counts.get('outstanding', 0)}")
    point = reading["point"]
    loss = point["loss"]
    if "overload" in reading:
        report = reading["overload"]
        counts = "; ".join(f"{op}: " + ", ".join(f"{k}={row[k]}" for k in
                            ("completed", "store_refused", "queue_saturated", "outcome_unknown", "other_failed", "refused",
                             "outstanding", "late_admission")) for op, row in report["classes"].items())
        timing = report["admission_timing"]
        saturation = ""
        if timing is not None:
            saturation = (f"; saturated_requests={len(timing['saturated_request_ids'])} "
                          f"saturated_then_completed={timing['saturated_then_completed']}")
            excess = timing["saturation_wait_excess_micros"]
            if excess["n"]:
                saturation += (f" saturation_wait_excess_us p50={excess['p50']} "
                               f"p99={excess['p99']} max={excess['max']}")
        return (f"{head} overload verdict={reading['verdict']} load={report['load_acceptance']} "
                f"admission_deadline_ms={report['writer_admission']['deadline_ms']} "
                f"deadline_acceptance={report['admission_deadline_acceptance']} "
                f"loss_upper={loss['loss_upper']:.4f}; {counts}{saturation}"
                + (f"; {report['admission_evidence_gap']}" if report["admission_evidence_gap"] else ""))
    return (f"{head} attempts expected={loss['expected']} written={loss['written']} gaps={loss['gaps']} "
            f"dropped={loss['dropped']} loss_upper={loss['loss_upper']:.4f} utilization={point['utilization']:.3f} "
            f"queue_wait_p99_us={point['queue_wait_micros'].get('p99')} "
            f"refused={reading['arrival'].get('counts', {}).get('refused', 0)} verdict={point['verdict']}"
            + (f" ({point['verdict_reason']})" if point["verdict_reason"] else "")
            + (burst_text(point["burst_drain"]) if point.get("burst_drain") else ""))


def burst_text(drain):
    p99 = drain["drain_s"].get("p99")
    return (f"; bursts={drain['bursts']} missed={drain['missed']} drain_missed={drain['drain_missed']} "
            f"refused_only={drain['refused_only']} refused_arrivals={drain['refused_arrivals']} "
            f"drain_p99_ms={'none' if p99 is None else round(p99 * 1000, 3)} deadline_ms={drain['deadline_s'] * 1000:g}")


def knee_line(burst_points, deadline_s):
    """The smallest size with a burst that drained late, whatever its refusals, or the largest size tried when none
    did. Sizes with a burst that missed only through refused arrivals are named apart."""
    missed = sorted(size for size, drain in burst_points if drain["drain_missed"])
    refused = sorted(size for size, drain in burst_points if drain["refused_only"])
    tried = sorted(size for size, _ in burst_points)
    head = f"burst-drain knee at deadline {deadline_s * 1000:g} ms: "
    line = head + (f"size {missed[0]} (first size with a burst that drained late)" if missed
                   else f"none up to size {tried[-1]}")
    if refused:
        line += f"; bursts missed only through refused arrivals at size {', '.join(map(str, refused))}"
    return line


def sink_line(conditions):
    """The sink heartbeat and settle every run used; a default daemon heartbeats every 5 minutes."""
    if len(conditions) == 1:
        hb, settle = conditions[0]
        if hb is None or settle is None:
            return "sink heartbeat and settle not recorded by the harness"
        return f"sink heartbeat {hb} ms and settle {settle} s on every run, both paired arms included"
    parts = [f"heartbeat {hb} ms settle {st} s" for hb, st in conditions]
    return "sink conditions differ between runs: " + "; ".join(parts)


def cost_line(cost):
    parts = []
    for op, entry in cost["classes"].items():
        parts.append(f"{op} p50 {entry['p50_cost_us']} us, p99 {entry['p99_cost_us']} us "
                     f"(off n={entry['off'].get('n')}, on n={entry['on'].get('n')})")
    return f"attempt-log cost, on minus off, pooled over {cost['rounds']} rounds: " + "; ".join(parts)


def dropped_latency_line(latency):
    def arm(name, stats):
        count = stats["n"]
        if not count:
            return f"{name} n=0"
        return f"{name} n={count} p50={stats['p50']} us p99={stats['p99']} us"

    parts = [
        f"{op} ({arm('off', entry['off'])}, {arm('on', entry['on'])})"
        for op, entry in latency["classes"].items()
    ]
    rounds = latency["rounds"]
    if not parts:
        return f"no completed client samples across {rounds} dropped paired rounds"
    return f"completed client latency for dropped paired rounds (count={rounds}) | " + ", ".join(parts)


def run_once(run, name, out, args, spawn, deadline_s):
    """One harness run under `name`: (record entry, reading or None when the inputs could not support a reading)."""
    run_dir = out / name
    run_dir.mkdir(parents=True, exist_ok=False)
    argv = harness_argv(run, run_dir, args)
    with open(run_dir / "harness.log", "wb") as log:
        harness_rc = spawn(argv, stdout=log, stderr=subprocess.STDOUT).returncode
    entry = {**run, "name": name, "dir": str(run_dir), "harness_rc": harness_rc}
    try:
        reading = read_run(dict(run, name=name), run_dir, loss_limit=args.loss_limit, util_limit=args.util_limit,
                           queue_p99_limit_micros=args.queue_p99_limit_micros, burst_deadline_s=deadline_s,
                           harness_rc=harness_rc)
    except war.ReportError as exc:
        return {**entry, "verdict": "BROKEN", "reason": str(exc)}, exc
    entry.update(verdict=reading["verdict"], point=reading.get("point"))
    if "overload" in reading:
        entry["overload"] = reading["overload"]
    return entry, reading


def run_group(group, out, args, *, spawn, deadline_s, emit):
    """Return all attempts and readings, plus the first non-VOID group, a terminal error, or None at retry exhaustion."""
    entries, seen = [], []
    for tries in range(args.void_retries + 1):
        readings = []
        for run in group:
            name = run["name"] if tries == 0 else f"{run['name']}-retry{tries}"
            entry, reading = run_once(run, name, out, args, spawn, deadline_s)
            entries.append(entry)
            if isinstance(reading, war.ReportError):
                emit(f"[{name}] BROKEN: {reading}")
                return entries, seen, reading
            emit(run_line(dict(run, name=name), reading))
            readings.append(reading)
            seen.append(reading)
        if all(reading["verdict"] != "VOID" for reading in readings):
            return entries, seen, readings
    return entries, seen, None


def execute(runs, out, args, *, spawn=subprocess.run, emit=print):
    """Run the plan in order and return (record, rc). `spawn` runs one harness argv; it is replaced in tests.

    A paired round is its two runs, off and on, adjacent in time. When either is VOID the whole round runs again in
    the same order, so the partners stay adjacent; a round still VOID after --void-retries leaves both arms, and so
    does a round in which either run had failed or outstanding arrivals, so the cost line pools clean rounds only."""
    record, pairs, bursts, seen, rc = [], {"off": [], "on": []}, [], [], 0
    dropped_pairs = {"off": [], "on": []}
    rounds = {"planned": 0, "unclean": 0}
    deadline_s = None if args.burst_deadline_ms is None else args.burst_deadline_ms / 1000
    i = 0
    while i < len(runs):
        paired = runs[i]["role"] == "pair"
        group = runs[i:i + 2] if paired else runs[i:i + 1]
        i += len(group)
        if paired and (len(group) != 2 or group[1]["role"] != "pair"
                       or group[0].get("round") != group[1].get("round")
                       or group[0]["attempt_log"] == group[1]["attempt_log"]):
            raise ValueError(f"paired runs must come as one off and one on run of the same round: {group}")
        label = f"pair-{group[0]['round']}" if paired else group[0]["name"]
        if paired:
            rounds["planned"] += 1
        entries, observed, readings = run_group(group, out, args, spawn=spawn, deadline_s=deadline_s, emit=emit)
        record.extend(entries)
        seen.extend(observed)
        if isinstance(readings, war.ReportError):
            valid_workers = [run["workers"] for run in record
                             if run["role"] == "sweep" and run["verdict"] in ("WITHIN", "OUTSIDE")]
            remaining_pairs = [run for run in runs[i:] if run["role"] == "pair"]
            if group[0]["role"] != "sweep" or not valid_workers or not remaining_pairs:
                return {"runs": record, "paired_cost": None}, 2
            paired_workers = max(valid_workers)
            runs = [dict(run, workers=paired_workers) for run in remaining_pairs]
            i, rc = 0, 2
            emit(f"paired arm after BROKEN sweep: highest valid point workers={paired_workers} "
                 f"rate_per_s={paired_workers * args.rate_per_worker:g}")
            continue
        if readings is None:
            what = "round" if paired else "point"
            emit(f"[{label}] still VOID after {args.void_retries} retries; no reading at this {what}"
                 + ("; the round leaves both arms" if what == "round" else ""))
            rc = max(rc, 1)
            continue
        if paired:
            unclean = [run["name"] for run, reading in zip(group, readings) if unfinished(reading["arrival"])]
            pool = pairs
            if unclean:
                emit(f"[{label}] {', '.join(unclean)} had failed or outstanding arrivals; the round leaves both arms")
                rounds["unclean"] += 1
                pool = dropped_pairs
            for run, reading in zip(group, readings):
                pool["on" if run["attempt_log"] else "off"].append(reading["arrival"])
        elif group[0]["role"] == "overload":
            if readings[0]["overload"]["verdict"] != "PASS":
                rc = max(rc, 1)
        elif group[0]["role"] == "burst":
            bursts.append((group[0]["burst_size"], readings[0]["point"]["burst_drain"]))
    sink = sorted({(r["arrival"].get("sink_heartbeat_ms"), r["arrival"].get("sink_settle_s")) for r in seen},
                  key=repr)
    if sink:
        emit(sink_line(sink))
    dropped_latency = None
    if rounds["unclean"]:
        emit(f"paired arm: {rounds['unclean']} of {rounds['planned']} rounds left both arms for failed or "
             f"outstanding arrivals; the cost line covers the clean rounds only")
        dropped_latency = war.paired_latency_cost(dropped_pairs["off"], dropped_pairs["on"])
        emit(dropped_latency_line(dropped_latency))
    cost = None
    if rounds["planned"] and not (pairs["off"] or pairs["on"]):
        emit(f"paired arm: none of {rounds['planned']} rounds was clean; no cost line")
        rc = max(rc, 1)
    if pairs["off"] or pairs["on"]:
        try:
            cost = war.paired_latency_cost(pairs["off"], pairs["on"])
            emit(cost_line(cost))
        except war.ReportError as exc:
            emit(f"paired arm BROKEN: {exc}")
            rc = 2
    if bursts:
        emit(knee_line(bursts, deadline_s))
    summary = {"runs": record, "paired_cost": cost, "sink_conditions": sink, "paired_rounds": rounds}
    if dropped_latency is not None:
        summary["dropped_paired_latency"] = dropped_latency
    return summary, rc


def parse_args(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", required=True, help="new directory for the plan, every run and the summary")
    ap.add_argument("--workers", default="100,200,400", help="comma-separated process counts")
    ap.add_argument("--workers-per-tenant", type=int, default=5)
    ap.add_argument("--rate-per-worker", type=float, required=True, help="arrivals per second per process")
    ap.add_argument("--seconds", type=float, default=60.0, help="offered duration of each run")
    ap.add_argument("--mix", default="f7")
    ap.add_argument("--mode", choices=["real", "bench"], default="bench")
    ap.add_argument("--packs", default=None)
    ap.add_argument("--worker-timeout", type=float, default=300.0)
    ap.add_argument("--no-aa", action="store_true", help="skip the A/A pair")
    ap.add_argument("--paired-workers", type=int, default=100)
    ap.add_argument("--paired-rounds", type=int, default=3)
    ap.add_argument("--burst-sizes", default="", help="comma-separated burst sizes; empty runs no burst points")
    ap.add_argument("--burst-every", type=float, default=5.0, help="seconds between bursts")
    ap.add_argument("--burst-deadline-ms", type=float, default=None, help="drain deadline; required with bursts")
    ap.add_argument("--overload-workers", type=int, help="workers in a separate strict-routing overload run")
    ap.add_argument("--overload-rate", type=float, help="total offered requests/s for the overload run")
    ap.add_argument("--overload-ceiling", type=float, help="caller-measured baseline ceiling in requests/s")
    ap.add_argument("--overload-queue-capacity", type=int, help="explicit positive writer queue capacity")
    ap.add_argument("--overload-admission-deadline-ms", type=int, help="queue admission deadline, 100..10000 ms")
    ap.add_argument("--loss-limit", type=float, default=0.01)
    ap.add_argument("--void-retries", type=int, default=2)
    ap.add_argument("--util-limit", type=float, default=0.70)
    ap.add_argument("--queue-p99-limit-ms", type=float, default=None)
    args = ap.parse_args(argv)
    args.workers = [int(w) for w in args.workers.split(",") if w.strip()]
    args.burst_sizes = [int(b) for b in args.burst_sizes.split(",") if b.strip()]
    if args.burst_sizes and (min(args.burst_sizes) <= 0 or not math.isfinite(args.burst_every)
                             or args.burst_every <= 0 or not (args.burst_deadline_ms or 0) > 0):
        ap.error("--burst-sizes needs positive sizes, a positive --burst-every and a positive --burst-deadline-ms")
    if args.burst_sizes and max(args.burst_sizes) >= args.paired_workers:
        ap.error("--burst-sizes must stay below --paired-workers: a burst at or over the worker pool is refused by "
                 "the client whatever the writer does. A smaller burst can still meet refusals while steady arrivals "
                 "hold workers, so each run counts them per burst and the knee line names those sizes apart")
    args.queue_p99_limit_micros = None if args.queue_p99_limit_ms is None else args.queue_p99_limit_ms * 1000
    if not math.isfinite(args.rate_per_worker) or args.rate_per_worker <= 0 or args.seconds <= 0:
        ap.error("--rate-per-worker and --seconds must be positive")
    if args.paired_rounds < 0 or args.void_retries < 0:
        ap.error("--paired-rounds and --void-retries must be nonnegative")
    supplied = (args.overload_workers, args.overload_rate, args.overload_ceiling, args.overload_queue_capacity,
                args.overload_admission_deadline_ms)
    args.overload = None
    if any(value is not None for value in supplied):
        if any(value is None for value in supplied):
            ap.error("overload requires workers, rate, ceiling, queue capacity and admission deadline together")
        if (args.overload_workers <= 0 or args.workers_per_tenant <= 0
                or args.overload_workers % args.workers_per_tenant or args.overload_queue_capacity <= 0):
            ap.error("overload workers and queue capacity must be positive; workers must divide into tenants")
        if (not math.isfinite(args.overload_rate) or not math.isfinite(args.overload_ceiling)
                or not 0 < args.overload_ceiling < args.overload_rate):
            ap.error("overload rate must exceed a finite positive caller-measured ceiling")
        if not 100 <= args.overload_admission_deadline_ms <= 10000:
            ap.error("overload admission deadline must be in 100..10000 ms")
        if not math.isfinite(args.seconds) or not math.isfinite(args.worker_timeout) or args.worker_timeout <= 0:
            ap.error("overload duration and drain timeout must be finite and positive")
        args.overload = {"workers": args.overload_workers, "rate_per_s": args.overload_rate,
                         "ceiling_per_s": args.overload_ceiling, "queue_capacity": args.overload_queue_capacity,
                         "deadline_ms": args.overload_admission_deadline_ms}
    return args


def main(argv=None):
    args = parse_args(argv)
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=False)
    runs = plan_runs(args.workers, aa=not args.no_aa, paired_workers=args.paired_workers,
                     paired_rounds=args.paired_rounds, burst_sizes=args.burst_sizes, overload=args.overload)
    (out / "plan.json").write_text(json.dumps({"argv": sys.argv, "runs": runs}, indent=1))
    summary, rc = execute(runs, out, args)
    (out / "summary.json").write_text(json.dumps(summary, indent=1, default=str))
    return rc


if __name__ == "__main__":
    sys.exit(main())
