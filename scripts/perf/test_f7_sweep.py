import contextlib
import io
import json
import os
import pathlib
import sys
import tempfile
import types
import unittest

sys.path.insert(0, os.path.dirname(__file__))
import bench_load_harness as harness
import f7_sweep as sweep
import writer_attempt_report as war

BITS = 20
PREFIX = 7
STARTUP = {"kind": "startup", "ts_utc": "2026-11-18T00:00:00.000Z", "sqlite": {"version": "3.54.1"}}


def args(**overrides):
    base = dict(workers=[100, 200], workers_per_tenant=5, rate_per_worker=2.0, seconds=3.0, mix="f7", mode="bench",
                packs=None, worker_timeout=60.0, loss_limit=0.01, void_retries=1, util_limit=0.70,
                queue_p99_limit_micros=None, burst_every=5.0, burst_deadline_ms=None)
    base.update(overrides)
    return types.SimpleNamespace(**base)


class FakeHarness:
    """Writes what one harness run would: the report and the daemon's sink file. `drops` per run name."""

    def __init__(self, drops=(), stray_rows=(), latency=None, burst_finish=None, states=None, failing=()):
        self.drops, self.stray_rows, self.latency = dict(drops), set(stray_rows), latency or {}
        self.burst_finish = burst_finish or {}
        self.states, self.failing = states or {}, set(failing)
        self.argvs = []

    def __call__(self, argv, stdout=None, stderr=None):
        self.argvs.append(argv)
        run_dir = pathlib.Path(argv[argv.index("--report") + 1]).parent
        name = run_dir.name
        log_on = "--writer-attempt-log" in argv
        lat = self.latency.get(name, 100)
        states = self.states.get(name, ["completed"] * 4)
        records = [{"sequence": i, "request_id": (PREFIX << BITS) | i, "op": "stream.append", "state": states[i],
                    "latency_us": lat + i, "burst": None} for i in range(4)]
        counts = {state: states.count(state) for state in ("completed", "failed", "refused", "outstanding")}
        smoke = "FAIL" if counts["outstanding"] or name in self.failing else "PASS"
        if "--burst-size" in argv:
            for row in records[2:]:
                row.update(burst=1, scheduled_s=1.0, finished_s=1.0 + self.burst_finish.get(name, 0.01))
        errors = [harness.format_worker_error(0, i, harness.DRAIN_TIMEOUT_CRASH)
                  for i, state in enumerate(states) if state == "outstanding"]
        if name in self.failing:
            errors.append(harness.format_worker_error(0, 0, "daemon exited with code 137"))
        report = {"smoke_result": smoke, "smoke_errors": errors, "arrival": {
            "request_id_prefix": PREFIX, "request_id_sequence_bits": BITS, "records": records,
            "observed_duration_s": 1.0, "counts": {"submitted": 4, **counts},
            "sink_heartbeat_ms": 1000, "sink_settle_s": 3.0,
            "window_utc": {"start": "2026-11-18T00:00:00.000Z", "end": "2026-11-18T00:00:01.000Z"}}}
        (run_dir / "harness.json").write_text(json.dumps(report))
        sink = run_dir / "sink"
        sink.mkdir()
        lines = [STARTUP]
        if log_on or name in self.stray_rows:
            for i in range(4):
                lines.append({"kind": "writer_attempt", "ts_utc": "2026-11-18T00:00:00.500Z", "attempt_seq": i + 1,
                              "request_id": (PREFIX << BITS) | i, "outcome": "ok", "queue_wait_micros": 5,
                              "transaction_acquire_micros": 1, "body_micros": 10, "commit_micros": 4})
        lines.append({"kind": "heartbeat", "ts_utc": "2026-11-18T00:00:05.000Z"})
        if self.drops.get(name):
            lines.append({"kind": "sink_error_summary", "error": f"sink drops since last summary: {self.drops[name]}"})
        (sink / "writer_timeouts.1.ndjson").write_text("\n".join(json.dumps(x) for x in lines) + "\n")
        return types.SimpleNamespace(returncode=0 if smoke == "PASS" else 1)


class PlanTests(unittest.TestCase):
    def test_aa_pair_first_then_sweep_then_alternating_pairs(self):
        runs = sweep.plan_runs([100, 200, 400], aa=True, paired_workers=100, paired_rounds=3)
        self.assertEqual([r["name"] for r in runs],
                         ["aa-1", "aa-2", "sweep-100", "sweep-200", "sweep-400",
                          "pair-1-off", "pair-1-on", "pair-2-on", "pair-2-off", "pair-3-off", "pair-3-on"])
        self.assertTrue(all(r["workers"] == 100 for r in runs if r["role"] in ("aa", "pair")))
        self.assertEqual([r["attempt_log"] for r in runs if r["role"] == "pair"],
                         [False, True, True, False, False, True])

    def test_argv_sizes_the_run_and_sets_the_log_only_on_its_arm(self):
        run_dir = pathlib.Path("/x/sweep-200")
        on = sweep.harness_argv({"workers": 200, "attempt_log": True}, run_dir, args(), python="py")
        off = sweep.harness_argv({"workers": 200, "attempt_log": False}, run_dir, args(), python="py")

        def flag(argv, name):
            return argv[argv.index(name) + 1]

        self.assertEqual((flag(on, "--tenants"), flag(on, "--ops-per-worker"), flag(on, "--arrival-rate")),
                         ("40", "6", "400.0"))
        self.assertEqual(flag(on, "--sink-dir"), "/x/sweep-200/sink")
        self.assertIn("--writer-attempt-log", on)
        self.assertNotIn("--writer-attempt-log", off)
        with self.assertRaisesRegex(ValueError, "do not split"):
            sweep.harness_argv({"workers": 101, "attempt_log": True}, run_dir, args(), python="py")


class BurstTests(unittest.TestCase):
    def test_burst_runs_close_the_plan_and_carry_their_size(self):
        runs = sweep.plan_runs([100], aa=False, paired_workers=50, paired_rounds=0, burst_sizes=[10, 40])
        self.assertEqual([(r["name"], r["workers"]) for r in runs[-2:]], [("burst-10", 50), ("burst-40", 50)])
        argv = sweep.harness_argv(runs[-1], pathlib.Path("/x/burst-40"), args(), python="py")
        self.assertEqual(argv[argv.index("--burst-size") + 1:argv.index("--burst-size") + 4],
                         ["40", "--burst-every", "5.0"])
        self.assertNotIn("--burst-size", sweep.harness_argv(runs[0], pathlib.Path("/x/s"), args(), python="py"))

    def test_knee_is_the_first_size_with_a_missed_burst(self):
        fake = FakeHarness(burst_finish={"burst-10": 0.01, "burst-40": 0.5, "burst-80": 0.7})
        lines = []
        with tempfile.TemporaryDirectory() as tmp:
            runs = sweep.plan_runs([100], aa=False, paired_workers=100, paired_rounds=0, burst_sizes=[10, 40, 80])
            summary, rc = sweep.execute(runs, pathlib.Path(tmp), args(burst_deadline_ms=100.0), spawn=fake,
                                        emit=lines.append)
        self.assertEqual(rc, 0)
        self.assertIn("bursts=1 missed=1 drain_missed=1 refused_only=0 refused_arrivals=0 "
                      "drain_p99_ms=500.0 deadline_ms=100", lines[2])
        self.assertEqual(lines[-1],
                         "burst-drain knee at deadline 100 ms: size 40 (first size with a burst that drained late)")

    def test_a_size_with_refusals_and_a_late_drain_is_the_knee(self):
        records = [{"burst": 1, "state": "completed", "scheduled_s": 1.0, "finished_s": 1.5} for _ in range(39)]
        records.append({"burst": 1, "state": "refused", "scheduled_s": 1.0, "finished_s": 1.0})
        refused_and_late = war.burst_drain(records, 0.1)
        fast = war.burst_drain([{"burst": 1, "state": "completed", "scheduled_s": 1.0, "finished_s": 1.01}], 0.1)
        self.assertEqual(sweep.knee_line([(10, fast), (40, refused_and_late)], 0.1),
                         "burst-drain knee at deadline 100 ms: size 40 (first size with a burst that drained late)")

    def test_refusal_only_bursts_are_named_apart(self):
        records = [{"burst": 1, "state": "completed", "scheduled_s": 1.0, "finished_s": 1.01},
                   {"burst": 1, "state": "refused", "scheduled_s": 1.0, "finished_s": 1.0}]
        refusal_only = war.burst_drain(records, 0.1)
        self.assertEqual((refusal_only["drain_missed"], refusal_only["refused_only"]), (0, 1))
        self.assertEqual(sweep.knee_line([(10, refusal_only), (40, refusal_only)], 0.1),
                         "burst-drain knee at deadline 100 ms: none up to size 40; "
                         "bursts missed only through refused arrivals at size 10, 40")

    def test_burst_sizes_at_or_over_the_worker_pool_are_refused(self):
        base = ["--out", "/x/o", "--rate-per-worker", "1", "--burst-deadline-ms", "100", "--paired-workers", "50"]
        self.assertEqual(sweep.parse_args(base + ["--burst-sizes", "10,49"]).burst_sizes, [10, 49])
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(SystemExit):
            sweep.parse_args(base + ["--burst-sizes", "10,50"])
        self.assertIn("--burst-sizes must stay below --paired-workers", err.getvalue())

    def test_burst_run_without_burst_rows_is_broken(self):
        class NoBurst(FakeHarness):
            def __call__(self, argv, stdout=None, stderr=None):
                return super().__call__([a for a in argv if a != "--burst-size"], stdout, stderr)
        with tempfile.TemporaryDirectory() as tmp:
            runs = sweep.plan_runs([100], aa=False, paired_workers=100, paired_rounds=0, burst_sizes=[10])[1:]
            _, rc = sweep.execute(runs, pathlib.Path(tmp), args(burst_deadline_ms=100.0), spawn=NoBurst(),
                                  emit=lambda _: None)
        self.assertEqual(rc, 2)


class ExecuteTests(unittest.TestCase):
    def run_plan(self, fake, **overrides):
        lines = []
        with tempfile.TemporaryDirectory() as tmp:
            runs = sweep.plan_runs([100], aa=False, paired_workers=100, paired_rounds=2)
            summary, rc = sweep.execute(runs, pathlib.Path(tmp), args(**overrides), spawn=fake, emit=lines.append)
            names = sorted(os.listdir(tmp))
        return summary, rc, lines, names

    def test_each_log_run_prints_its_loss_accounting_and_the_cost_line_closes(self):
        fake = FakeHarness(latency={"pair-1-off": 100, "pair-1-on": 130, "pair-2-on": 150, "pair-2-off": 110})
        summary, rc, lines, _ = self.run_plan(fake)
        self.assertEqual(rc, 0)
        self.assertIn("[sweep-100] workers=100 attempts expected=4 written=4 gaps=0 dropped=0 loss_upper=0.0000",
                      lines[0])
        self.assertIn("verdict=WITHIN", lines[0])
        self.assertIn("refused=0", lines[0])
        self.assertEqual(lines[1], "[pair-1-off] workers=100 attempt log off; arrivals 4 completed 4 "
                         "failed 0 refused 0 outstanding 0")
        self.assertTrue(lines[-1].startswith("attempt-log cost, on minus off, pooled over 2 rounds: stream.append"))
        self.assertEqual(summary["paired_cost"]["classes"]["stream.append"]["off"]["n"], 8)
        self.assertEqual(lines[-2], "sink heartbeat 1000 ms and settle 3.0 s on every run, both paired arms included")
        self.assertEqual(summary["sink_conditions"], [(1000, 3.0)])

    def test_closing_lines_include_refused_arrivals_without_changing_counts(self):
        states = ["completed", "completed", "completed", "refused"]
        _, rc, lines, _ = self.run_plan(FakeHarness(states={"pair-1-off": states}))
        self.assertEqual(rc, 0)
        self.assertEqual(lines[1], "[pair-1-off] workers=100 attempt log off; arrivals 4 completed 3 "
                         "failed 0 refused 1 outstanding 0")
        reading = {"verdict": "OFF", "arrival": {"counts": {
            "submitted": 6000, "completed": 5980, "failed": 0, "refused": 20, "outstanding": 0,
        }}}
        before = json.dumps(reading, sort_keys=True)
        self.assertEqual(sweep.run_line({"name": "pair-1-off", "workers": 100}, reading),
                         "[pair-1-off] workers=100 attempt log off; arrivals 6000 completed 5980 "
                         "failed 0 refused 20 outstanding 0")
        self.assertEqual(json.dumps(reading, sort_keys=True), before)
        reading.update(verdict="WITHIN", point={
            "loss": {"expected": 5980, "written": 5980, "gaps": 0, "dropped": 0, "loss_upper": 0.0},
            "utilization": 0.5, "queue_wait_micros": {"p99": 5}, "verdict": "WITHIN", "verdict_reason": None,
        })
        before = json.dumps(reading, sort_keys=True)
        self.assertEqual(sweep.run_line({"name": "pair-1-on", "workers": 100}, reading),
                         "[pair-1-on] workers=100 attempts expected=5980 written=5980 gaps=0 dropped=0 "
                         "loss_upper=0.0000 utilization=0.500 queue_wait_p99_us=5 refused=20 verdict=WITHIN")
        self.assertEqual(json.dumps(reading, sort_keys=True), before)

    def test_void_point_runs_again_and_keeps_the_void_run_on_record(self):
        summary, rc, lines, names = self.run_plan(FakeHarness(drops={"sweep-100": 1}))
        self.assertEqual(rc, 0)
        self.assertEqual([r["verdict"] for r in summary["runs"]][:2], ["VOID", "WITHIN"])
        self.assertIn("sweep-100-retry1", names)

    def test_still_void_after_retries_is_no_reading(self):
        fake = FakeHarness(drops={"sweep-100": 1, "sweep-100-retry1": 1})
        _, rc, lines, _ = self.run_plan(fake)
        self.assertEqual(rc, 1)
        self.assertIn("[sweep-100] still VOID after 1 retries; no reading at this point", lines)

    def test_a_void_pair_run_runs_its_whole_round_again_in_order(self):
        summary, rc, _, _ = self.run_plan(FakeHarness(drops={"pair-1-on": 1}))
        self.assertEqual(rc, 0)
        paired = [r["name"] for r in summary["runs"] if r["role"] == "pair"]
        self.assertEqual(paired, ["pair-1-off", "pair-1-on", "pair-1-off-retry1", "pair-1-on-retry1",
                                  "pair-2-on", "pair-2-off"])
        self.assertEqual(summary["paired_cost"]["rounds"], 2)
        self.assertEqual(summary["paired_cost"]["classes"]["stream.append"]["off"]["n"], 8)
        self.assertEqual(summary["paired_cost"]["classes"]["stream.append"]["on"]["n"], 8)

    def test_a_round_still_void_after_retries_leaves_both_arms(self):
        off_retry_states = ["completed", "completed", "completed", "outstanding"]
        fake = FakeHarness(drops={"pair-1-on": 1, "pair-1-on-retry1": 1},
                           states={"pair-1-off-retry1": off_retry_states})
        summary, rc, lines, _ = self.run_plan(fake)
        self.assertEqual(rc, 1)
        self.assertIn("[pair-1] still VOID after 1 retries; no reading at this round; the round leaves both arms",
                      lines)
        self.assertEqual(summary["paired_cost"]["rounds"], 1)
        self.assertEqual(summary["paired_cost"]["classes"]["stream.append"]["off"]["n"], 4)
        self.assertNotIn("dropped_paired_latency", summary)

    def test_a_drain_timeout_is_a_reading_outside_the_envelope(self):
        states = ["completed", "completed", "outstanding", "outstanding"]
        summary, rc, lines, _ = self.run_plan(FakeHarness(states={"sweep-100": states}))
        self.assertEqual(rc, 0)
        self.assertEqual(summary["runs"][0]["verdict"], "OUTSIDE")
        self.assertIn("(2 of 4 arrivals outstanding at the drain timeout)", lines[0])

    def test_failed_arrivals_put_the_point_outside(self):
        states = ["completed", "failed", "completed", "completed"]
        summary, _, lines, _ = self.run_plan(FakeHarness(states={"sweep-100": states}))
        self.assertEqual(summary["runs"][0]["verdict"], "OUTSIDE")
        self.assertIn("(1 of 4 arrivals failed)", lines[0])

    def test_a_pair_round_with_unfinished_arrivals_leaves_both_arms(self):
        states = ["completed", "failed", "completed", "outstanding"]
        fake = FakeHarness(states={"pair-2-off": states}, latency={"pair-2-off": 1000, "pair-2-on": 2400})
        summary, rc, lines, _ = self.run_plan(fake)
        self.assertEqual(rc, 0)
        self.assertIn("[pair-2] pair-2-off had failed or outstanding arrivals; the round leaves both arms", lines)
        self.assertEqual(summary["paired_cost"]["rounds"], 1)
        self.assertIn("paired arm: 1 of 2 rounds left both arms for failed or outstanding arrivals; the cost line "
                      "covers the clean rounds only", lines)
        self.assertEqual(summary["paired_rounds"], {"planned": 2, "unclean": 1})
        self.assertEqual(summary["paired_cost"]["classes"]["stream.append"]["off"]["p99"], 103)
        dropped = summary["dropped_paired_latency"]
        self.assertEqual(dropped["rounds"], 1)
        op = dropped["classes"]["stream.append"]
        self.assertEqual((op["off"]["n"], op["off"]["p50"], op["off"]["p99"]), (2, 1002, 1002))
        self.assertEqual((op["on"]["n"], op["on"]["p50"], op["on"]["p99"]), (4, 2402, 2403))
        self.assertIn("completed client latency for dropped paired rounds (count=1) | stream.append "
                      "(off n=2 p50=1002 us p99=1002 us, on n=4 p50=2402 us p99=2403 us)", lines)

    def test_no_clean_paired_round_is_no_reading(self):
        states = ["outstanding"] * 4
        summary, rc, lines, _ = self.run_plan(FakeHarness(states={"pair-1-off": states, "pair-2-off": states}))
        self.assertEqual(rc, 1)
        self.assertIn("paired arm: none of 2 rounds was clean; no cost line", lines)
        self.assertIsNone(summary["paired_cost"])
        self.assertFalse(any(line.startswith("attempt-log cost") for line in lines))
        op = summary["dropped_paired_latency"]["classes"]["stream.append"]
        self.assertEqual(op["off"], {"n": 0})
        self.assertEqual(op["on"]["n"], 8)
        self.assertIsNone(op["p50_cost_us"])
        self.assertIn("completed client latency for dropped paired rounds (count=2) | stream.append "
                      "(off n=0, on n=8 p50=102 us p99=103 us)", lines)

    def test_a_harness_that_failed_with_nothing_outstanding_is_broken(self):
        summary, rc, lines, _ = self.run_plan(FakeHarness(failing={"sweep-100"}))
        self.assertEqual(rc, 2)
        self.assertIn("[sweep-100] BROKEN: sweep-100: the harness exited 1 with smoke_result=FAIL", lines[-1])
        self.assertEqual(summary["runs"][-1]["verdict"], "BROKEN")

    def test_broken_later_point_retains_readings_and_pairs_at_highest_valid_point(self):
        class BootstrapTimeout(FakeHarness):
            def __call__(self, argv, stdout=None, stderr=None):
                report = pathlib.Path(argv[argv.index("--report") + 1])
                if report.parent.name == "sweep-400":
                    self.argvs.append(argv)
                    report.write_text(json.dumps({"smoke_result": "FAIL", "arrival": {},
                                                  "smoke_errors": ["TimeoutError: bootstrap timed out"]}))
                    return types.SimpleNamespace(returncode=1)
                return super().__call__(argv, stdout, stderr)

        for highest_verdict in ("WITHIN", "OUTSIDE"):
            with self.subTest(highest_verdict=highest_verdict), tempfile.TemporaryDirectory() as tmp:
                states = ["completed", "failed", "completed", "completed"]
                fake = BootstrapTimeout(states={"sweep-200": states} if highest_verdict == "OUTSIDE" else {})
                runs = sweep.plan_runs([200, 100, 400, 800], aa=False, paired_workers=400, paired_rounds=2)
                original_plan = [dict(run) for run in runs]
                lines = []
                summary, rc = sweep.execute(runs, pathlib.Path(tmp), args(), spawn=fake, emit=lines.append)
                self.assertEqual(rc, 2)
                self.assertEqual(runs, original_plan)
                self.assertEqual([(r["name"], r["verdict"]) for r in summary["runs"][:3]],
                                 [("sweep-200", highest_verdict), ("sweep-100", "WITHIN"),
                                  ("sweep-400", "BROKEN")])
                self.assertIn("TimeoutError: bootstrap timed out", summary["runs"][2]["reason"])
                paired = [r for r in summary["runs"] if r["role"] == "pair"]
                self.assertEqual([r["name"] for r in paired],
                                 ["pair-1-off", "pair-1-on", "pair-2-on", "pair-2-off"])
                self.assertEqual([r["workers"] for r in paired], [200] * 4)
                self.assertEqual(summary["paired_cost"]["rounds"], 2)
                paired_argv = fake.argvs[3:]
                self.assertEqual(len(paired_argv), 4)
                self.assertTrue(all(argv[argv.index("--workers") + 1] == "200" and
                                    argv[argv.index("--arrival-rate") + 1] == "400.0"
                                    for argv in paired_argv))
                self.assertFalse((pathlib.Path(tmp) / "sweep-800").exists())
                self.assertIn("paired arm after BROKEN sweep: highest valid point workers=200 rate_per_s=400",
                              lines)

    def test_a_harness_that_failed_otherwise_beside_a_drain_timeout_is_broken(self):
        states = ["completed", "completed", "completed", "outstanding"]
        summary, rc, lines, _ = self.run_plan(FakeHarness(states={"sweep-100": states}, failing={"sweep-100"}))
        self.assertEqual(rc, 2)
        self.assertIn("for a reason other than a drain timeout alone", lines[-1])
        self.assertIn("daemon exited with code 137", lines[-1])
        self.assertEqual(summary["runs"][-1]["verdict"], "BROKEN")

    def test_a_drain_timeout_with_no_error_named_is_broken(self):
        with tempfile.TemporaryDirectory() as tmp:
            run_dir = pathlib.Path(tmp)
            report = {"smoke_result": "FAIL", "smoke_errors": [], "arrival": {
                "records": [{"state": "outstanding"}], "counts": {"submitted": 1, "outstanding": 1}}}
            (run_dir / "harness.json").write_text(json.dumps(report))
            with self.assertRaisesRegex(war.ReportError, "other than a drain timeout"):
                sweep.read_run({"name": "x", "attempt_log": False}, run_dir, loss_limit=0.01, util_limit=0.7,
                               queue_p99_limit_micros=None, harness_rc=1)

    def test_a_harness_that_wrote_no_report_is_broken(self):
        summary, rc, lines, _ = self.run_plan(lambda argv, stdout=None, stderr=None: types.SimpleNamespace(returncode=2))
        self.assertEqual(rc, 2)
        self.assertIn("[sweep-100] BROKEN: sweep-100: the harness exited 2 and left no readable report "
                      "(FileNotFoundError", lines[-1])
        self.assertEqual(summary["runs"][-1]["verdict"], "BROKEN")

    def test_a_harness_report_that_is_not_an_object_is_broken(self):
        with tempfile.TemporaryDirectory() as tmp:
            run_dir = pathlib.Path(tmp)
            (run_dir / "harness.json").write_text("[]")
            with self.assertRaisesRegex(war.ReportError, "the harness report is a list, not an object"):
                sweep.read_run({"name": "x", "attempt_log": False}, run_dir, loss_limit=0.01, util_limit=0.7,
                               queue_p99_limit_micros=None, harness_rc=0)

    def test_read_run_requires_the_harness_exit_status(self):
        with self.assertRaisesRegex(TypeError, "harness_rc"):
            sweep.read_run(
                {"name": "x", "attempt_log": False}, pathlib.Path("."), loss_limit=0.01,
                util_limit=0.7, queue_p99_limit_micros=None,
            )

    def test_a_pair_from_two_rounds_is_refused(self):
        plan = sweep.plan_runs([100], aa=False, paired_workers=100, paired_rounds=2)
        by_name = {run["name"]: run for run in plan}
        runs = [by_name[name] for name in ("sweep-100", "pair-1-on", "pair-2-off", "pair-1-off", "pair-2-on")]
        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "same round"):
            sweep.execute(runs, pathlib.Path(tmp), args(), spawn=FakeHarness(), emit=lambda _: None)

    def test_attempt_rows_in_a_log_off_run_break_the_paired_arm(self):
        summary, rc, lines, _ = self.run_plan(FakeHarness(stray_rows={"pair-1-off"}))
        self.assertEqual(rc, 2)
        self.assertIn("attempt log off, but the sink holds 4 writer_attempt rows", lines[-1])
        self.assertEqual(summary["runs"][-1]["verdict"], "BROKEN")
        self.assertIsNone(summary["paired_cost"])


OVERLOAD = {"workers": 50, "rate_per_s": 500.0, "ceiling_per_s": 200.0, "queue_capacity": 8, "deadline_ms": 100}


class OverloadHarness(FakeHarness):
    def __init__(self, alter=None, **kwargs):
        super().__init__(states={"overload": ["completed", "failed", "completed", "failed"]}, **kwargs)
        self.alter = alter

    def __call__(self, argv, stdout=None, stderr=None):
        if "--write-routing" in argv:
            name = pathlib.Path(argv[argv.index("--report") + 1]).parent.name
            self.states[name] = ["completed", "failed", "completed", "failed"]
        result = super().__call__(argv, stdout, stderr)
        if "--write-routing" not in argv:
            return result
        path = pathlib.Path(argv[argv.index("--report") + 1])
        report = json.loads(path.read_text())
        arrival = report["arrival"]
        arrival["configured_rate_per_s"] = float(argv[argv.index("--arrival-rate") + 1])
        arrival["writer_admission"] = {
            "routing": argv[argv.index("--write-routing") + 1],
            "queue_capacity": int(argv[argv.index("--write-queue-capacity") + 1]),
            "deadline_ms": int(argv[argv.index("--write-admission-deadline-ms") + 1]),
            "saturation_deadline_echo_mismatches": [],
        }
        arrival["classes"] = {}
        for offset, op in ((0, "stream.append"), (2, "memory.remember")):
            for row in arrival["records"][offset:offset + 2]:
                row["op"] = op
            arrival["classes"][op] = {
                "submitted": 2, "completed": 1, "failed": 1, "refused": 0, "outstanding": 0,
                "store_refused": 1, "outcome_unknown": 0, "other_failed": 0,
                "queue_saturated": 1, "late_admission": None,
                "saturation_reply_roundtrip_micros": 110000,
            }
        if self.alter:
            self.alter(arrival)
        if "--writer-capture-arrivals" in argv:
            start = arrival["request_id_prefix"] << arrival["request_id_sequence_bits"]
            arrival["writer_capture"] = {"request_id_min": start,
                                         "request_id_max_exclusive": start + len(arrival["records"])}
            sink_path = path.parent / "sink" / "writer_timeouts.1.ndjson"
            rows = [json.loads(line) for line in sink_path.read_text().splitlines()]
            for row in rows:
                if row["kind"] == "startup":
                    row.update({"capture_" + key: value for key, value in arrival["writer_capture"].items()})
            sink_path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        path.write_text(json.dumps(report))
        return result


class OverloadTests(unittest.TestCase):
    def reading(self, alter=None, timing=None):
        run = {**OVERLOAD, "name": "overload", "role": "overload", "attempt_log": True}
        with tempfile.TemporaryDirectory() as tmp:
            directory = pathlib.Path(tmp)
            fake = OverloadHarness(alter)
            fake(sweep.harness_argv(run, directory, args(), python="py"))
            arrival = json.loads((directory / "harness.json").read_text())["arrival"]
        return sweep.overload_report(run, arrival, timing)

    def test_plan_and_argv_isolate_explicit_overload_from_existing_arms(self):
        old = sweep.plan_runs([100], aa=True, paired_workers=50, paired_rounds=1, burst_sizes=[10])
        plan = sweep.plan_runs([100], aa=True, paired_workers=50, paired_rounds=1, burst_sizes=[10],
                               overload=OVERLOAD)
        self.assertEqual(plan[:-1], old)
        self.assertEqual(plan[-1]["role"], "overload")
        argv = sweep.harness_argv(plan[-1], pathlib.Path("/x/overload"), args(), python="py")

        def flag(key):
            return argv[argv.index(key) + 1]

        self.assertEqual((flag("--workers"), flag("--tenants"), flag("--ops-per-worker"), flag("--arrival-rate")),
                         ("50", "10", "30", "500.0"))
        self.assertEqual((flag("--write-routing"), flag("--write-queue-capacity"),
                          flag("--write-admission-deadline-ms")), ("strict", "8", "100"))
        self.assertNotIn("--burst-size", argv)
        self.assertIn("--writer-capture-arrivals", argv)
        self.assertTrue(all("--writer-capture-arrivals" not in
                            sweep.harness_argv(run, pathlib.Path("/x/ordinary"), args(), python="py") for run in old))
        self.assertNotIn("--write-routing", sweep.harness_argv(old[0], pathlib.Path("/x/aa"), args(), python="py"))

    def test_overload_parameters_are_complete_finite_and_above_supplied_ceiling(self):
        base = ["--out", "/x/o", "--rate-per-worker", "1"]
        options = ["--overload-workers", "50", "--overload-rate", "500", "--overload-ceiling", "200",
                   "--overload-queue-capacity", "8", "--overload-admission-deadline-ms", "100"]
        self.assertIsNone(sweep.parse_args(base).overload)
        self.assertEqual(sweep.parse_args(base + options).overload, OVERLOAD)
        for index, bad in ((1, "0"), (1, "51"), (3, "200"), (3, "inf"), (5, "nan"), (5, "0"),
                           (7, "0"), (9, "99"), (9, "10001")):
            changed = options.copy()
            changed[index] = bad
            with self.subTest(index=index, bad=bad), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                sweep.parse_args(base + changed)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            sweep.parse_args(base + options[:-2])

    def test_store_saturation_is_distinct_from_unknown_and_deadline_is_not_invented(self):
        report = self.reading()
        self.assertEqual(report["load_acceptance"], "PASS")
        self.assertEqual(report["verdict"], "INCOMPLETE")
        self.assertEqual(report["admission_deadline_acceptance"], "UNVERIFIED")
        self.assertIsNone(report["totals"]["late_admission"])
        self.assertEqual(report["totals"]["store_refused"], 2)
        self.assertEqual(report["totals"]["outcome_unknown"], 0)
        self.assertEqual(report["classes"]["stream.append"]["saturation_reply_roundtrip_micros"], 110000)
        self.assertEqual(report["writer_admission"]["deadline_ms"], 100)
        self.assertEqual(report["baseline_source"], "caller-supplied measurement")
        # Even a reported zero is not proof of actual queue-admission timing.
        zero = self.reading(lambda a: [r.update(late_admission=0) for r in a["classes"].values()])
        self.assertEqual(zero["admission_deadline_acceptance"], "UNVERIFIED")

    def test_other_store_refusals_do_not_demonstrate_queue_saturation(self):
        report = self.reading(lambda a: [r.update(queue_saturated=0, saturation_reply_roundtrip_micros=None)
                                        for r in a["classes"].values()])
        self.assertEqual(report["load_acceptance"], "FAIL")
        self.assertIn("no typed queue saturation", report["load_failures"][0])

    @staticmethod
    def harness_refusal(arrival):
        row = arrival["classes"]["memory.remember"]
        row.update(failed=0, refused=1, store_refused=0, queue_saturated=0,
                   saturation_reply_roundtrip_micros=None)
        arrival["counts"]["failed"] -= 1
        arrival["counts"]["refused"] += 1
        arrival["records"][3]["state"] = "refused"

    def test_overload_harness_refusal_is_counted_without_inventing_store_or_timing_evidence(self):
        complete = {"complete": True, "late_by_class": {}}
        report = self.reading(self.harness_refusal, complete)
        self.assertEqual(report["verdict"], "PASS")
        self.assertEqual(report["load_failures"], [])
        self.assertEqual(report["totals"]["refused"], 1)
        self.assertEqual(report["totals"]["store_refused"], 1)
        self.assertEqual(report["totals"]["queue_saturated"], 1)
        self.assertEqual(report["classes"]["memory.remember"]["refused"], 1)
        self.assertEqual(report["classes"]["memory.remember"]["store_refused"], 0)
        incomplete = self.reading(self.harness_refusal)
        self.assertEqual(incomplete["load_acceptance"], "PASS")
        self.assertEqual(incomplete["verdict"], "INCOMPLETE")
        self.assertEqual(incomplete["admission_deadline_acceptance"], "UNVERIFIED")

        def no_saturation(arrival):
            self.harness_refusal(arrival)
            arrival["classes"]["stream.append"].update(queue_saturated=0,
                                                       saturation_reply_roundtrip_micros=None)

        unexercised = self.reading(no_saturation, complete)
        self.assertEqual(unexercised["verdict"], "FAIL")
        self.assertIn("no typed queue saturation", unexercised["load_failures"][0])

        def wrong_echo(arrival):
            self.harness_refusal(arrival)
            arrival["writer_admission"]["saturation_deadline_echo_mismatches"] = [123]

        self.assertEqual(self.reading(wrong_echo, complete)["verdict"], "FAIL")
        late = self.reading(self.harness_refusal, {"complete": True, "late_by_class": {"stream.append": 1}})
        self.assertEqual(late["load_acceptance"], "PASS")
        self.assertEqual(late["admission_deadline_acceptance"], "FAIL")
        self.assertEqual(late["verdict"], "FAIL")

    def test_unknown_outstanding_and_other_failure_fail_load_acceptance(self):
        for field in ("outcome_unknown", "outstanding", "other_failed"):
            def alter(arrival):
                row = arrival["classes"]["memory.remember"]
                row.update(store_refused=0, queue_saturated=0, saturation_reply_roundtrip_micros=None)
                row[field] = 1
                if field == "outstanding":
                    row["failed"] = 0
                    arrival["counts"]["failed"] -= 1
                    arrival["counts"][field] += 1
                    arrival["records"][3]["state"] = field
            with self.subTest(field=field):
                report = self.reading(alter, {"complete": True, "late_by_class": {}})
                self.assertEqual(report["load_acceptance"], "FAIL")
                self.assertEqual(report["verdict"], "FAIL")
                self.assertIn(f"{field}=1", report["load_failures"])
        late = self.reading(lambda a: a["classes"]["stream.append"].update(late_admission=1))
        self.assertEqual(late["admission_deadline_acceptance"], "FAIL")
        self.assertEqual(late["verdict"], "FAIL")

    def test_settings_partition_and_missing_evidence_cannot_pass(self):
        mutations = [
            lambda a: a["writer_admission"].update(routing="legacy"),
            lambda a: a["writer_admission"].update(deadline_ms=101),
            lambda a: a["writer_admission"].pop("saturation_deadline_echo_mismatches"),
            lambda a: a.update(configured_rate_per_s=200),
            lambda a: a["classes"]["stream.append"].update(store_refused=0),
            lambda a: a["classes"]["stream.append"].update(queue_saturated=2),
            lambda a: a["classes"]["stream.append"].update(other_failed=True),
            lambda a: a["classes"]["stream.append"].pop("late_admission"),
            lambda a: a["classes"].pop("memory.remember"),
            lambda a: a["counts"].update(failed=3),
            lambda a: a["records"][0].update(state="refused"),
            lambda a: a["classes"]["stream.append"].update(saturation_reply_roundtrip_micros=None),
        ]
        for i, alter in enumerate(mutations):
            with self.subTest(mutation=i), self.assertRaises(war.ReportError):
                self.reading(alter)
        echo = self.reading(lambda a: a["writer_admission"].update(saturation_deadline_echo_mismatches=[123]))
        self.assertEqual(echo["load_acceptance"], "FAIL")

    def test_execute_keeps_old_point_evidence_and_nonzero_incomplete_overload(self):
        fake, lines = OverloadHarness(), []
        with tempfile.TemporaryDirectory() as tmp:
            plan = sweep.plan_runs([100], aa=False, paired_workers=50, paired_rounds=0, overload=OVERLOAD)
            summary, rc = sweep.execute(plan, pathlib.Path(tmp), args(), spawn=fake, emit=lines.append)
        self.assertEqual(rc, 1)
        self.assertEqual([r["verdict"] for r in summary["runs"]], ["WITHIN", "INCOMPLETE"])
        overloaded = summary["runs"][1]
        self.assertEqual(overloaded["point"]["verdict"], "OUTSIDE")
        self.assertEqual(overloaded["overload"]["load_acceptance"], "PASS")
        self.assertIn("deadline_acceptance=UNVERIFIED", lines[1])
        self.assertIn("outcome_unknown=0", lines[1])

    def test_overload_reports_saturation_excess_and_preserves_the_strict_admission_gate(self):
        fake = OverloadHarness()
        plan = sweep.plan_runs([100], aa=False, paired_workers=50, paired_rounds=0, overload=OVERLOAD)[1:]
        for excess, deadline_status, expected_rc in ((0, "PASS", 0), (1, "FAIL", 1)):
            def spawn(argv, stdout=None, stderr=None):
                result = fake(argv, stdout, stderr)
                directory = pathlib.Path(argv[argv.index("--report") + 1]).parent
                sink = directory / "sink" / "writer_timeouts.1.ndjson"
                rows = [json.loads(line) for line in sink.read_text().splitlines()]
                for row in rows:
                    if row["kind"] == "writer_attempt":
                        row["admission_timeout_micros"] = 100_000
                        row["admission_wait_micros"] = 100_000 + excess if row["attempt_seq"] == 1 else 10
                for seq, wait in ((0, 100_001), (1, 100_009)):
                    rows.append({"kind": "queue_saturation", "request_id": (PREFIX << BITS) | seq,
                                 "admission_wait_micros": wait, "admission_timeout_micros": 100_000})
                sink.write_text("".join(json.dumps(row) + "\n" for row in rows))
                return result

            lines = []
            with self.subTest(excess=excess), tempfile.TemporaryDirectory() as tmp:
                summary, rc = sweep.execute(plan, pathlib.Path(tmp), args(), spawn=spawn, emit=lines.append)
                self.assertEqual(rc, expected_rc)
                report = summary["runs"][0]["overload"]
                self.assertEqual(report["admission_deadline_acceptance"], deadline_status)
                self.assertEqual(report["totals"]["late_admission"], excess)
                self.assertEqual(report["admission_timing"]["saturated_then_completed"], 1)
                self.assertIn("saturated_requests=2 saturated_then_completed=1", lines[0])
                self.assertIn("saturation_wait_excess_us p50=9 p99=9 max=9", lines[0])

    def test_overload_preserves_loss_retry_and_daemon_crash_refusal(self):
        plan = sweep.plan_runs([100], aa=False, paired_workers=50, paired_rounds=0, overload=OVERLOAD)[1:]
        with tempfile.TemporaryDirectory() as tmp:
            fake = OverloadHarness(drops={"overload": 1, "overload-retry1": 1})
            summary, rc = sweep.execute(plan, pathlib.Path(tmp), args(), spawn=fake, emit=lambda _: None)
        self.assertEqual(rc, 1)
        self.assertEqual([r["verdict"] for r in summary["runs"]], ["VOID", "VOID"])
        with tempfile.TemporaryDirectory() as tmp:
            summary, rc = sweep.execute(plan, pathlib.Path(tmp), args(), spawn=OverloadHarness(failing={"overload"}),
                                        emit=lambda _: None)
        self.assertEqual(rc, 2)
        self.assertEqual(summary["runs"][0]["verdict"], "BROKEN")

    def test_every_overload_sink_segment_must_confirm_its_measured_cohort(self):
        plan = sweep.plan_runs([100], aa=False, paired_workers=50, paired_rounds=0, overload=OVERLOAD)[1:]
        for field in ("capture_request_id_min", "capture_request_id_max_exclusive"):
            for change in ("missing", "mismatch", "later_segment"):
                def spawn(argv, stdout=None, stderr=None):
                    result = OverloadHarness()(argv, stdout, stderr)
                    sink = pathlib.Path(argv[argv.index("--report") + 1]).parent / "sink" / "writer_timeouts.1.ndjson"
                    rows = [json.loads(line) for line in sink.read_text().splitlines()]
                    if change == "missing":
                        rows[0].pop(field)
                    elif change == "mismatch":
                        rows[0][field] += 1
                    else:
                        rows.append(dict(STARTUP))
                    sink.write_text("".join(json.dumps(row) + "\n" for row in rows))
                    return result

                with self.subTest(field=field, change=change), tempfile.TemporaryDirectory() as tmp:
                    summary, rc = sweep.execute(plan, pathlib.Path(tmp), args(), spawn=spawn, emit=lambda _: None)
                    self.assertEqual(rc, 2)
                    self.assertEqual(summary["runs"][0]["verdict"], "BROKEN")
                    self.assertIn("did not confirm", summary["runs"][0]["reason"])

    def test_capture_requires_exact_dense_integer_arrival_ids_not_just_declared_bounds(self):
        records = [{"sequence": sequence, "request_id": (PREFIX << BITS) + sequence} for sequence in range(2)]
        arrival = {"request_id_prefix": PREFIX, "request_id_sequence_bits": BITS, "records": records,
                   "writer_capture": {"request_id_min": PREFIX << BITS,
                                      "request_id_max_exclusive": (PREFIX << BITS) + 2}}
        mutations = [lambda a: a.update(records={}), lambda a: a["records"].__setitem__(0, None),
                     lambda a: a["records"][0].pop("request_id"),
                     lambda a: a["records"][0].update(sequence=False),
                     lambda a: a["records"][1].update(sequence=0),
                     lambda a: a["records"][1].update(sequence=2),
                     lambda a: a["records"][0].update(request_id=str(PREFIX << BITS)),
                     lambda a: a["records"][0].update(request_id=True),
                     lambda a: a["records"][1].update(request_id=PREFIX << BITS),
                     lambda a: a["records"][1].update(request_id=(PREFIX << BITS) + 2)]
        for index, mutate in enumerate(mutations):
            changed = json.loads(json.dumps(arrival))
            mutate(changed)
            with self.subTest(index=index), self.assertRaises(war.ReportError):
                sweep.verify_capture_scope(changed, {})

    def test_capture_rejects_unscoped_producer_rows_despite_a_matching_startup(self):
        start = PREFIX << BITS
        arrival = {"request_id_prefix": PREFIX, "request_id_sequence_bits": BITS,
                   "records": [{"sequence": sequence, "request_id": start + sequence} for sequence in range(2)],
                   "writer_capture": {"request_id_min": start, "request_id_max_exclusive": start + 2}}
        startup = {**STARTUP, "capture_request_id_min": start, "capture_request_id_max_exclusive": start + 2}
        for kind in ("writer_attempt", "queue_saturation"):
            for bad_id in (None, False, str(start), start - 1, start + 2):
                row = {"kind": kind, "request_id": bad_id}
                with self.subTest(kind=kind, bad_id=bad_id), self.assertRaisesRegex(war.ReportError, "outside"):
                    sweep.verify_capture_scope(arrival, {"one": [json.dumps(startup), json.dumps(row)]})
            with self.subTest(kind=kind, missing=True), self.assertRaisesRegex(war.ReportError, "outside"):
                sweep.verify_capture_scope(arrival, {"one": [json.dumps(startup), json.dumps({"kind": kind})]})
        # Multiple attempts and refusals for one arrival remain visible; unrelated diagnostic kinds are unchanged.
        rows = [startup, {"kind": "slow_write", "request_id": None}]
        rows.extend({"kind": kind, "request_id": request_id}
                    for kind in ("writer_attempt", "queue_saturation") for request_id in (start, start, start + 1))
        sweep.verify_capture_scope(arrival, {"one": [json.dumps(row) for row in rows]})

    def test_any_measured_attempt_or_saturation_drop_prevents_a_pass_even_below_loss_limit(self):
        plan = sweep.plan_runs([100], aa=False, paired_workers=50, paired_rounds=0, overload=OVERLOAD)[1:]
        for kind in ("writer_attempt", "queue_saturation"):
            for late in (False, True):
                def spawn(argv, stdout=None, stderr=None):
                    result = OverloadHarness()(argv, stdout, stderr)
                    report_path = pathlib.Path(argv[argv.index("--report") + 1])
                    harness_report = json.loads(report_path.read_text())
                    for arrival in harness_report["arrival"]["records"]:
                        if arrival["state"] == "failed":
                            arrival["error_code"] = "writer_queue_saturated"
                    report_path.write_text(json.dumps(harness_report))
                    sink = report_path.parent / "sink" / "writer_timeouts.1.ndjson"
                    rows = [json.loads(line) for line in sink.read_text().splitlines()]
                    for row in rows:
                        if row["kind"] == "writer_attempt":
                            row.update(admission_timeout_micros=100_000,
                                       admission_wait_micros=100_001 if late and row["attempt_seq"] == 1 else 10)
                    # Many attempts may share one arrival ID. Keep the exact loss below 1%, while every
                    # arrival still has visible timing, so only the lost producer row prevents completeness.
                    template = rows[1]
                    rows.extend({**template, "attempt_seq": sequence} for sequence in range(5, 201))
                    rows.extend({"kind": "queue_saturation", "request_id": (PREFIX << BITS) | sequence,
                                 "admission_wait_micros": 100_000, "admission_timeout_micros": 100_000}
                                for sequence in (1, 3))
                    rows.append({"kind": "sink_error_summary", "error": "sink drops since last summary: 1",
                                 "dropped_by_kind": {kind: 1}})
                    sink.write_text("".join(json.dumps(row) + "\n" for row in rows))
                    return result

                with self.subTest(kind=kind, late=late), tempfile.TemporaryDirectory() as tmp:
                    summary, rc = sweep.execute(plan, pathlib.Path(tmp), args(), spawn=spawn, emit=lambda _: None)
                    self.assertEqual(rc, 1)
                    run = summary["runs"][0]
                    self.assertLess(run["point"]["loss"]["loss_upper"], 0.01)
                    self.assertEqual(run["verdict"], "FAIL" if late else "INCOMPLETE")
                    report = run["overload"]
                    self.assertEqual(report["load_acceptance"], "PASS")
                    self.assertEqual(report["admission_deadline_acceptance"], "FAIL" if late else "UNVERIFIED")
                    self.assertTrue(report["admission_timing"]["sink_incomplete"])
                    self.assertEqual(report["admission_timing"]["missing_request_ids"], [])
                    self.assertIsNotNone(report["admission_evidence_gap"])


if __name__ == "__main__":
    unittest.main()
