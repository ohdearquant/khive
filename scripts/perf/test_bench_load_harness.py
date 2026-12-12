"""Deterministic arrival, accounting, lifecycle and legacy-report fixtures."""

import ast
import contextlib
import io
import json
import os
import pathlib
import re
import tempfile
import unittest
import threading
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import Mock, patch

from scripts.perf import bench_load_harness as harness


# Exact error repr captured in overload/harness.log line 222. Keep the complete
# wire evidence: retryability alone must not override an unknown disposition.
LINE_222_ERROR = (
    "{'capability': None, 'code': 'writer_queue_saturated', "
    "'domain_disposition': 'unknown', 'kind': 'unavailable', "
    "'message': 'storage: write queue full: timed out after 250ms waiting for writer task capacity', "
    "'operation': None, 'retry_after_ms': 250, 'retryable': True, "
    "'scope': 'writer_admission', 'stage': 'writer_queue_saturated', 'timeout_ms': 250}"
)


class VirtualClock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now

    def sleep(self, delay):
        self.now += delay


class SlowFuture:
    def __init__(self, clock, ready, fn, args):
        self.clock, self.ready, self.fn, self.args = clock, ready, fn, args
        self.value = None

    def done(self):
        return self.clock() >= self.ready

    def result(self, timeout=None):
        # A blocking wait consumes virtual service time, making the closed-loop
        # mutation observable without threads or wall-clock timing assertions.
        self.clock.now = max(self.clock.now, self.ready)
        if self.value is None:
            self.value = self.fn(*self.args)
        return self.value


class SlowServicePool:
    def __init__(self, clock, delays):
        self.clock, self.delays = clock, iter(delays)
        self.submitted = []

    def submit(self, fn, *args):
        future = SlowFuture(self.clock, self.clock() + next(self.delays), fn, args)
        self.submitted.append(future)
        return future


class ImmediateFuture:
    def __init__(self, fn, args):
        try:
            self.value, self.error = fn(*args), None
        except BaseException as exc:
            self.value, self.error = None, exc

    def result(self, timeout=None):
        if self.error is not None:
            raise self.error
        return self.value


class ImmediatePool:
    def __init__(self, **kwargs):
        self.shutdowns = []

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False

    def submit(self, fn, *args):
        return ImmediateFuture(fn, args)

    def shutdown(self, **kwargs):
        self.shutdowns.append(kwargs)


class SetupServicePool(ImmediatePool):
    """Four simulated startup service slots, with real future timeout semantics."""

    def __init__(self, clock, duration):
        super().__init__()
        self.clock, self.duration = clock, duration
        self.slots = [clock()] * 4
        self.submissions = self.pending = self.max_pending = 0
        self.deadlines = []

    def submit(self, fn, *args):
        slot = min(range(len(self.slots)), key=self.slots.__getitem__)
        duration = self.duration(args[2]) if callable(self.duration) else self.duration
        ready = max(self.clock(), self.slots[slot]) + duration
        self.slots[slot] = ready
        self.submissions += 1
        self.pending += 1
        self.max_pending = max(self.max_pending, self.pending)
        self.deadlines.append(args[-1])
        pool = self

        class Future:
            def result(self, timeout=None):
                remaining = max(0.0, ready - pool.clock())
                if timeout is not None and remaining > timeout:
                    pool.clock.sleep(timeout)
                    raise harness.FutureTimeoutError("simulated setup exceeded its deadline")
                pool.clock.sleep(remaining)
                pool.pending -= 1
                return fn(*args)

        return Future()


class OpenLoopArrivalTests(unittest.TestCase):
    def drive(self, delays, operations, workers=1, drain_timeout=1.0, failures=(), request_id_prefix=None,
              schedule=None):
        clock = VirtualClock()
        pool = SlowServicePool(clock, delays)
        connections = [(None, harness.WorkerResult(0, idx)) for idx in range(workers)]
        self.served_request_ids = []

        def service(proc, tenant, sequence, request_id=None):
            self.served_request_ids.append((sequence, request_id))
            return harness.OpOutcome("memory.recall", sequence not in failures, 40,
                                     "fake service failure" if sequence in failures else None)

        with patch.dict(harness._OP_NAMES, {service: "memory.recall"}):
            report = harness._drive_open_loop(
                connections, pool, 10.0, operations, drain_timeout,
                pick_op=lambda: service, clock=clock, sleep=clock.sleep,
                request_id_prefix=request_id_prefix, schedule=schedule,
            )
        return report

    def test_burst_schedule_sets_each_arrival_time_and_labels_its_burst(self):
        schedule = harness.arrival_schedule(5, 10.0, burst_size=2, burst_every_s=0.15)
        self.assertEqual(schedule, [(0.0, None), (0.1, None), (0.15, 1), (0.15, 1), (0.2, None)])
        report = self.drive([0.01] * 5, 5, workers=3, schedule=schedule)
        self.assertEqual([(round(r["scheduled_s"], 6), r["burst"]) for r in report["records"]],
                         [(0.0, None), (0.1, None), (0.15, 1), (0.15, 1), (0.2, None)])
        self.assertAlmostEqual(report["offered_duration_s"], 0.3)
        plain = self.drive([0.01] * 2, 2)
        self.assertEqual([r["burst"] for r in plain["records"]], [None, None])
        with self.assertRaisesRegex(ValueError, "one entry per operation"):
            self.drive([0.01] * 2, 2, schedule=schedule)

    def test_arrival_schedule_caps_the_last_burst_and_refuses_a_burst_without_an_interval(self):
        self.assertEqual(harness.arrival_schedule(3, 1.0, burst_size=5, burst_every_s=0.5),
                         [(0.0, None), (0.5, 1), (0.5, 1)])
        self.assertEqual(harness.arrival_schedule(2, 4.0), [(0.0, None), (0.25, None)])
        for size, every in ((3, 0.0), (3, float("nan")), (-1, 1.0)):
            with self.assertRaisesRegex(ValueError, "positive size"):
                harness.arrival_schedule(4, 1.0, burst_size=size, burst_every_s=every)

    def test_each_arrival_carries_its_run_unique_request_id_to_the_service(self):
        report = self.drive([0.01] * 3, 3, request_id_prefix=0xABC)
        expected = [(0xABC << 20) | sequence for sequence in range(3)]
        self.assertEqual([row["request_id"] for row in report["records"]], expected)
        self.assertEqual(self.served_request_ids, list(zip(range(3), expected)))
        self.assertEqual(report["request_id_prefix"], 0xABC)

    def test_refused_arrival_keeps_its_request_id_and_no_prefix_means_no_ids(self):
        refused = self.drive([0.4] * 2, 2, request_id_prefix=7)
        self.assertEqual([row["state"] for row in refused["records"]], ["completed", "refused"])
        self.assertEqual(refused["records"][1]["request_id"], (7 << 20) | 1)
        plain = self.drive([0.01], 1)
        self.assertIsNone(plain["records"][0]["request_id"])
        self.assertEqual(self.served_request_ids, [(0, None)])

    def test_request_id_sequence_must_fit_its_bits(self):
        self.assertEqual(harness.arrival_request_id(1, (1 << 20) - 1), (1 << 21) - 1)
        with self.assertRaisesRegex(ValueError, "does not fit"):
            harness.arrival_request_id(1, 1 << 20)
        with self.assertRaisesRegex(ValueError, "carry request ids"):
            harness._drive_open_loop([], None, 1.0, (1 << 20) + 1, 0, request_id_prefix=1)

    def test_slow_completions_do_not_move_arrivals(self):
        report = self.drive([0.4] * 4, 4)
        records = report["records"]
        self.assertEqual([round(row["scheduled_s"], 6) for row in records], [0.0, 0.1, 0.2, 0.3])
        self.assertEqual([round(row["offered_s"], 6) for row in records], [0.0, 0.1, 0.2, 0.3])
        self.assertEqual([row["state"] for row in records], ["completed", "refused", "refused", "refused"])
        self.assertEqual(report["counts"], {"completed": 1, "failed": 0, "refused": 3, "outstanding": 0, "submitted": 4})

    def test_terminal_partition_and_per_class_rates_include_refusal_and_outstanding(self):
        report = self.drive([0.05, 2.0, 0.05, 2.0], 5, workers=2, drain_timeout=0.0, failures=(2,))
        counts = report["counts"]
        self.assertEqual(counts, {"completed": 1, "failed": 1, "refused": 1, "outstanding": 2, "submitted": 5})
        self.assertEqual(counts["submitted"], sum(counts[key] for key in ("completed", "failed", "refused", "outstanding")))
        self.assertEqual(report["max_in_flight"], 2)
        self.assertEqual(report["status"], "drain_timeout")
        recall = report["classes"]["memory.recall"]
        self.assertEqual(recall["offered_rate_per_s"], 10.0)
        self.assertEqual(recall["achieved_rate_per_s"], 2.0)
        self.assertEqual(set(report["classes"]), {"memory.recall", "knowledge.search", "knowledge.compose", "memory.remember", "create"})
        self.assertEqual(report["classes"]["create"]["submitted"], 0)
        self.assertEqual(report["warmup_boundary"]["monotonic_s"], 0.0)
        self.assertEqual(report["warmup_boundary"]["discarded_arrivals"], 0)

    def test_zero_arrivals_and_invalid_rate_do_not_dispatch(self):
        report = self.drive([], 0)
        self.assertEqual(report["records"], [])
        self.assertEqual(report["counts"], {"completed": 0, "failed": 0, "refused": 0, "outstanding": 0, "submitted": 0})
        self.assertEqual(report["classes"]["memory.remember"]["offered_rate_per_s"], 0.0)
        for rate in (0.0, -1.0, float("inf"), float("nan")):
            with self.subTest(rate=rate), self.assertRaisesRegex(ValueError, "arrival rate"):
                harness._drive_open_loop([], None, rate, 1, 0)

    def test_open_loop_distinguishes_typed_store_failure_from_rpc_and_harness_failure(self):
        clock = VirtualClock()
        pool = SlowServicePool(clock, [0, 0, 0, 0])
        worker = (None, harness.WorkerResult(0, 0))

        def update(proc, tenant, sequence, request_id=None):
            return harness._timed_call(proc, "update", {"id": "fixture"}, request_id)

        responses = [
            harness.mbc.VerbFailure("update", {"code": "writer_queue_saturated", "retryable": True,
                                               "timeout_ms": 100}),
            harness.mbc.VerbFailure("update", {"code": "writer_task_terminated",
                                               "request_state": "side_effects_unknown"}),
            RuntimeError("untyped message mentions writer_queue_saturated"),
            {"updated": True},
        ]
        with patch.dict(harness._OP_NAMES, {update: "update"}), \
                patch.object(harness.bpd, "_call_verb", side_effect=responses):
            report = harness._drive_open_loop(
                [worker], pool, 10, 4, 1, pick_op=lambda: update, menu=[(update, 1)],
                clock=clock, sleep=clock.sleep, request_id_prefix=5,
            )

        counts = report["classes"]["update"]
        self.assertEqual({key: counts[key] for key in (
            "completed", "refused", "failed", "store_refused", "outcome_unknown", "other_failed",
            "queue_saturated",
        )}, {"completed": 1, "refused": 0, "failed": 3, "store_refused": 1,
             "outcome_unknown": 1, "other_failed": 1, "queue_saturated": 1})
        self.assertEqual(report["records"][0]["timeout_ms"], 100)
        self.assertEqual(counts["saturation_reply_roundtrip_micros"], report["records"][0]["latency_us"])
        self.assertIsNone(report["records"][2]["error_code"])


class OpenLoopLifecycleTests(unittest.TestCase):
    def test_readback_negative_control_reverts_exactly_one_verified_update(self):
        tenant = 2
        identifiers = ["195bc608-e9ce-489b-95cf-f3be632d407b", "32a5a7f2-5abe-4d7e-9208-20c888b87a40"]
        store = {}
        worker = harness.WorkerResult(tenant, 0)
        records = []
        for index, ident in enumerate(identifiers):
            args = {"id": ident, "description": f"acknowledged effect {index}"}
            store[ident] = {**args, "full_id": ident, "kind": "concept", "namespace": "local",
                            "name": f"f7-readback-t{tenant}-{index}"}
            outcome = harness.OpOutcome("update", True, 1)
            outcome.ack = harness.br.capture_ack(index + 1, tenant, "update", args, {"id": ident})
            worker.outcomes.append(outcome)
            records.append({"request_id": index + 1, "state": "completed", "op": "update", "tenant": tenant})
        arrival = {"counts": {"outstanding": 0}, "records": records, "classes": {"update": {}}}

        def call(proc, verb, args, presentation):
            self.assertEqual((proc, presentation), ("tenant-2-leader", "verbose"))
            if verb == "update":
                self.assertEqual(args["id"], identifiers[0])
                store[args["id"]]["description"] = args["description"]
            else:
                self.assertEqual(verb, "get")
            return store[args["id"]]

        with patch.object(harness.bpd, "_call_verb", side_effect=call):
            harness._verify_open_loop_acks([("tenant-2-leader", worker)], ImmediatePool(), arrival, 1, True)
        result = arrival["readback"]
        self.assertTrue(result["passed"])
        self.assertEqual(result["missing_request_ids"], [1])
        self.assertEqual(result["missing_requests"][0]["effects"],
                         [{"id": identifiers[0], "reason": "record description differs"}])
        store[identifiers[0]]["description"] = "acknowledged effect 0"

        def reverse_with_wrong_namespace(proc, verb, args, presentation):
            if verb == "update":
                store[identifiers[0]]["namespace"] = "unrelated"
            return call(proc, verb, args, presentation)

        with patch.object(harness.bpd, "_call_verb", side_effect=reverse_with_wrong_namespace):
            harness._verify_open_loop_acks([("tenant-2-leader", worker)], ImmediatePool(), arrival, 1, True)
        self.assertEqual(arrival["readback"]["missing_request_ids"], [1])
        self.assertFalse(arrival["readback"]["passed"])
        self.assertEqual(result["classes"]["update"],
                         {"acknowledged": 2, "found": 1, "missing": 1, "unverified": 0})

    def test_message_readback_uses_resolved_actor_and_original_receipt_pool(self):
        actor, recipient = "resolved-fixture-actor", "tenant_2_peer"
        inbound = "195bc608-e9ce-489b-95cf-f3be632d407b"
        outbound = "32a5a7f2-5abe-4d7e-9208-20c888b87a40"
        planned = {"comm.send": 1, "comm.mark_read": 1}
        pool = harness.deque()
        process = Mock()
        stored = {
            inbound: {"full_id": inbound, "kind": "message", "namespace": "local",
                      "content": "receipt fixture 0",
                      "properties": {"direction": "inbound", "from_actor": actor, "to_actor": actor, "read": True}},
            outbound: {"full_id": outbound, "kind": "message", "namespace": "local",
                       "content": "acknowledged message",
                       "properties": {"direction": "outbound", "from_actor": actor, "to_actor": recipient}},
        }
        calls = []

        def call(proc, verb, args, presentation=None):
            self.assertIs(proc, process)
            calls.append(verb)
            if verb == "whoami":
                return {"actor_id": actor}
            if verb == "comm.send":
                self.assertEqual(args, {"to": actor, "content": "receipt fixture 0", "self_send": True})
                return {"full_id": outbound, "from": actor, "to": actor}
            if verb == "comm.inbox":
                return {"messages": [{"full_id": inbound}], "has_more": False}
            self.assertEqual((verb, presentation), ("get", "verbose"))
            return stored[args["id"]]

        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(harness, "_spawn_worker_proc", return_value=process),
            patch.object(harness.bpd, "_handshake"),
            patch.object(harness, "_attribution_probe"),
            patch.object(harness.bpd, "_call_verb", side_effect=call),
        ):
            worker = harness._prepare_open_worker(
                "fake", 2, 0, {}, "warn", directory, {}, threading.Event(),
                planned=planned, receipt_pool=pool, capture_acks=True,
            )
            self.assertEqual(calls, ["whoami", "comm.send", "comm.inbox"])
            self.assertEqual(pool.popleft(), inbound)
            self.assertFalse(pool)
            arrivals = [
                ("comm.send", {"to": recipient, "content": "acknowledged message"},
                 {"full_id": outbound, "from": actor, "to": recipient}),
                ("comm.mark_read", {"ids": [inbound]},
                 {"status": "success", "marked_count": 1,
                  "results": [{"full_id": inbound, "status": "success", "read": True}]}),
            ]
            records = []
            for request_id, (verb, args, result) in enumerate(arrivals, start=1):
                outcome = harness.OpOutcome(verb, True, 1)
                outcome.ack = harness.br.capture_ack(request_id, 2, verb, args, result)
                worker[1].outcomes.append(outcome)
                records.append({"request_id": request_id, "state": "completed", "op": verb, "tenant": 2})
            arrival = {"counts": {"outstanding": 0}, "records": records, "classes": {op: {} for op in planned}}
            harness._verify_open_loop_acks([worker], ImmediatePool(), arrival, 1, False)
            self.assertTrue(arrival["readback"]["passed"])
            self.assertEqual(arrival["readback"]["found"], 2)

            stored[outbound]["properties"]["from_actor"] = "unexpected-sender"
            harness._verify_open_loop_acks([worker], ImmediatePool(), arrival, 1, False)
            readback = arrival["readback"]
            self.assertFalse(readback["passed"])
            self.assertEqual(readback["missing_request_ids"], [1])
            self.assertEqual(readback["missing_requests"][0]["effects"],
                             [{"id": outbound, "reason": "record property from_actor differs"}])

    def test_readback_drain_timeout_or_uncaptured_success_cannot_pass(self):
        arrival = {"counts": {"outstanding": 1}, "classes": {"update": {}},
                   "records": [{"request_id": 9, "op": "update", "tenant": 0, "state": "completed"}]}
        worker = harness.WorkerResult(0, 0)
        with patch.object(harness.bpd, "_call_verb") as call:
            harness._verify_open_loop_acks([("leader", worker)], ImmediatePool(), arrival, 1, False)
            arrival["counts"]["outstanding"] = 0
            harness._verify_open_loop_acks([("leader", worker)], ImmediatePool(), arrival, 1, False)
            call.assert_not_called()
        self.assertEqual(arrival["readback"]["unverified_request_ids"], [9])
        self.assertFalse(arrival["readback"]["passed"])

    def test_worker_handshakes_and_attribution_precede_arrival_zero(self):
        events, registry = [], {}
        pool = ImmediatePool()
        processes = [Mock(), Mock()]
        for proc in processes:
            proc.poll.return_value = None

        def handshake(proc):
            events.append("handshake")

        def attribution(proc, tenant):
            events.append("attribution")
            return {"status": "consistent", "attributed_actor": "tenant_0"}

        def drive(workers, selected_pool, rate, operations, timeout, request_id_prefix=None, pick_op=None, menu=None,
                  schedule=None):
            self.assertIs(menu, harness._OP_MENU)
            self.assertEqual(len([pick_op() for _ in range(operations)]), operations)
            self.assertIsInstance(request_id_prefix, int)
            self.assertTrue(0 < request_id_prefix < (1 << 32))
            self.assertEqual(events, ["handshake", "attribution", "handshake"])
            self.assertIs(selected_pool, pool)
            self.assertEqual(len(workers), 2)
            events.append("arrivals")
            return {"counts": {"outstanding": 0}}

        with patch.object(harness, "ThreadPoolExecutor", return_value=pool), \
                patch.object(harness, "_spawn_worker_proc", side_effect=processes), \
                patch.object(harness.bpd, "_handshake", side_effect=handshake), \
                patch.object(harness, "_attribution_probe", side_effect=attribution), \
                patch.object(harness, "_drive_open_loop", side_effect=drive):
            results, _ = harness._run_open_workers(
                "fake", [(0, 0), (0, 1)], {}, "warn", "/fake", registry, 4, 10.0, 1.0,
                daemon_pid=321,
            )
        self.assertEqual(events[-1], "arrivals")
        self.assertEqual(len(results), 2)
        for proc in processes:
            proc.kill.assert_called_once()
            proc.wait.assert_called_once_with(timeout=5)
        self.assertEqual(pool.shutdowns, [{"wait": False, "cancel_futures": True}, {"wait": True, "cancel_futures": True}])

    def test_300_worker_setup_is_bounded_and_finishes_before_unchanged_arrivals(self):
        clock = VirtualClock()
        pool = SetupServicePool(clock, duration=6.0)
        jobs = [(tenant, 0) for tenant in range(300)]
        registry, processes, sends = {}, [], []
        menu = [(harness._op_read_receipt, 1)]
        schedule = {"sentinel": "unchanged measured schedule"}
        arrival = {"counts": {"outstanding": 0}}

        def spawn(binary, tenant, env, log_level, stderr_path):
            proc = Mock()
            proc.tenant = tenant
            proc.poll.return_value = None
            processes.append(proc)
            return proc

        def call(proc, verb, args):
            if verb == "whoami":
                return {"actor_id": f"resolved-actor-{proc.tenant}"}
            self.assertEqual(verb, "comm.send")
            self.assertEqual(args["to"], f"resolved-actor-{proc.tenant}")
            sends.append(proc.tenant)
            return {}

        def drive(workers, selected_pool, rate, operations, timeout, **kwargs):
            self.assertEqual([(row.tenant, row.idx) for _, row in workers], jobs)
            self.assertEqual((rate, operations, timeout), (500.0, 1, 10.0))
            self.assertIs(selected_pool, pool)
            self.assertIs(kwargs["menu"], menu)
            self.assertIs(kwargs["schedule"], schedule)
            self.assertIs(kwargs["pick_op"](), harness._op_read_receipt)
            self.assertEqual(kwargs["tenant_routes"], {})
            self.assertEqual(kwargs["request_id_prefix"], 0xABC)
            self.assertEqual(sends, list(range(300)))
            self.assertEqual(clock(), 450.0)  # 75 waves, beyond the old single 10s budget.
            for proc, row in workers:
                self.assertEqual(row.fixtures["readback_receipt_ids"], frozenset([f"receipt-{proc.tenant}"]))
                proc.kill.assert_not_called()
            return arrival

        with (
            patch.object(harness.time, "monotonic", side_effect=clock),
            patch.object(harness, "ThreadPoolExecutor", return_value=pool) as executor,
            patch.object(harness, "_spawn_worker_proc", side_effect=spawn),
            patch.object(harness.bpd, "_handshake") as handshake,
            patch.object(harness, "_attribution_probe", return_value={}),
            patch.object(harness.bpd, "_call_verb", side_effect=call),
            patch.object(harness, "_page_inbox_ids", side_effect=lambda proc: [f"receipt-{proc.tenant}"]),
            patch.object(harness, "_drive_open_loop", side_effect=drive) as measured,
            patch.object(harness, "_verify_open_loop_acks") as readback,
        ):
            results, report = harness._run_open_workers(
                "fake", jobs, {}, "warn", "/fake", registry, 1, 500.0, 10.0,
                daemon_pid=321, menu=menu, schedule=schedule, readback=True, request_id_prefix=0xABC,
            )
        executor.assert_called_once_with(max_workers=300)
        self.assertEqual(handshake.call_count, 300)
        measured.assert_called_once()
        self.assertIs(report, arrival)
        self.assertEqual(len(results), 300)
        self.assertEqual(pool.max_pending, 4)
        self.assertEqual(pool.deadlines, [wave * 6.0 + 10.0 for wave in range(75) for _ in range(4)])
        readback.assert_called_once()
        self.assertEqual(readback.call_args.args[2:], (arrival, 10.0, False))
        for proc in processes:
            proc.kill.assert_called_once()
            proc.wait.assert_called_once_with(timeout=5)

    def test_setup_wave_timeout_stops_before_later_workers_or_arrivals(self):
        clock = VirtualClock()
        pool = SetupServicePool(clock, duration=11.0)
        with (
            patch.object(harness.time, "monotonic", side_effect=clock),
            patch.object(harness, "ThreadPoolExecutor", return_value=pool),
            patch.object(harness, "_prepare_open_worker") as prepare,
            patch.object(harness, "_drive_open_loop") as measured,
        ):
            with self.assertRaisesRegex(harness.FutureTimeoutError, "setup exceeded its deadline"):
                harness._run_open_workers(
                    "fake", [(0, idx) for idx in range(300)], {}, "warn", "/fake", {},
                    1, 500.0, 10.0, daemon_pid=321,
                )
        self.assertEqual(clock(), 10.0)
        self.assertEqual(pool.submissions, 4)
        self.assertEqual(pool.deadlines, [10.0] * 4)
        self.assertEqual(pool.shutdowns, [{"wait": False, "cancel_futures": True}, {"wait": True, "cancel_futures": True}])
        prepare.assert_not_called()
        measured.assert_not_called()

    def test_300_worker_setup_runs_slow_tenant_leaders_together_without_reordering_arrivals(self):
        clock = VirtualClock()
        pool = SetupServicePool(clock, duration=lambda idx: 12.0 if idx == 0 else 1.0)
        jobs = [(tenant, idx) for tenant in range(60) for idx in range(5)]
        registry, setup_completed = {}, []
        arrival = {"counts": {"outstanding": 0}}

        def prepare(_binary, tenant, idx, *_args):
            proc = Mock()
            proc.poll.return_value = None
            registry[tenant, idx] = proc
            setup_completed.append((tenant, idx))
            return proc, harness.WorkerResult(tenant, idx)

        def drive(workers, selected_pool, rate, operations, timeout, **_kwargs):
            self.assertEqual([(row.tenant, row.idx) for _, row in workers], jobs)
            self.assertIs(selected_pool, pool)
            self.assertEqual((rate, operations, timeout), (500.0, 1, 30.0))
            return arrival

        with (
            patch.object(harness.time, "monotonic", side_effect=clock),
            patch.object(harness, "ThreadPoolExecutor", return_value=pool) as executor,
            patch.object(harness, "_prepare_open_worker", side_effect=prepare),
            patch.object(harness, "_drive_open_loop", side_effect=drive) as measured,
        ):
            results, report = harness._run_open_workers(
                "fake", jobs, {}, "warn", "/fake", registry, 1, 500.0, 30.0, daemon_pid=321,
            )

        executor.assert_called_once_with(max_workers=300)
        measured.assert_called_once()
        self.assertEqual([(row.tenant, row.idx) for row in results], jobs)
        self.assertIs(report, arrival)
        self.assertEqual(pool.max_pending, 4)
        # 15 waves of tenant leaders and 60 waves of followers.
        self.assertEqual(clock(), 240.0)
        self.assertEqual(setup_completed[:60], [(tenant, 0) for tenant in range(60)])

    def test_drain_timeout_requires_live_worker_and_original_daemon(self):
        def drive(*args, **kwargs):
            records = [
                {"tenant": 0, "worker": 0, "state": "outstanding"},
                {"tenant": 0, "worker": 1, "state": "outstanding"},
            ]
            return {"counts": {"outstanding": 2}, "records": records}

        daemon_pid = 321
        pid_file = "/fake/daemon.pid"
        daemon_failure = "scratch daemon (pid 321) could not be verified alive at the drain timeout"
        cases = [
            (daemon_pid, True, True, harness.DRAIN_TIMEOUT_CRASH),
            (daemon_pid, False, False, daemon_failure),
            (daemon_pid, True, False, daemon_failure),
            (432, True, True, daemon_failure),
            (None, False, False, daemon_failure),
        ]
        for current_pid, pid_alive, daemon_argv, expected in cases:
            with self.subTest(current_pid=current_pid, pid_alive=pid_alive, daemon_argv=daemon_argv):
                alive, exited = Mock(), Mock()
                alive.poll.return_value = None
                exited.poll.return_value = 1

                def read_pid_file(path, process=alive, pid=current_pid):
                    self.assertEqual(path, pid_file)
                    process.kill.assert_not_called()
                    return pid, str(pid) if pid is not None else None

                with (
                    patch.object(harness, "ThreadPoolExecutor", return_value=ImmediatePool()),
                    patch.object(harness, "_spawn_worker_proc", side_effect=[alive, exited]),
                    patch.object(harness.bpd, "_handshake"),
                    patch.object(harness, "_attribution_probe", return_value={}),
                    patch.object(harness, "_drive_open_loop", side_effect=drive),
                    patch.object(harness, "_read_pid_file", side_effect=read_pid_file) as read_pid,
                    patch.object(harness, "_pid_alive", return_value=pid_alive) as check_pid,
                    patch.object(harness, "_argv_is_khive_daemon", return_value=daemon_argv) as check_argv,
                ):
                    results, _ = harness._run_open_workers(
                        "fake",
                        [(0, 0), (0, 1)],
                        {"KHIVE_PID": pid_file},
                        "warn",
                        "/fake",
                        {},
                        4,
                        10.0,
                        1.0,
                        daemon_pid=daemon_pid,
                    )
                read_pid.assert_called_once_with(pid_file)
                if current_pid == daemon_pid:
                    check_pid.assert_called_once_with(daemon_pid)
                else:
                    check_pid.assert_not_called()
                if current_pid == daemon_pid and pid_alive:
                    check_argv.assert_called_once_with(daemon_pid)
                else:
                    check_argv.assert_not_called()
                alive.kill.assert_called_once()
                crashed = {result.idx: result.crashed for result in results}
                self.assertEqual(crashed[0], expected)
                self.assertEqual(crashed[1], "worker process exited (1) with arrivals outstanding")

    def test_setup_failure_kills_registered_process_before_pool_join(self):
        failed, blocked = Mock(), Mock()
        failed.poll.return_value = 0
        blocked.poll.return_value = None
        entered, release = threading.Event(), threading.Event()
        order, registry = [], {}
        pool = ThreadPoolExecutor(max_workers=2)
        shutdown = pool.shutdown

        def handshake(proc):
            if proc is blocked:
                entered.set()
                if not release.wait(5):
                    raise AssertionError("blocked handshake cleanup watchdog expired")
            else:
                if not entered.wait(5):
                    raise AssertionError("sibling handshake never started")
                raise RuntimeError("fake handshake failed")

        def kill_blocked():
            order.append("kill")
            blocked.poll.return_value = -9
            release.set()

        def join_pool(**kwargs):
            if kwargs["wait"]:
                order.append("join")
                # Release the fixture even when the kill loop is removed.
                release.set()
            shutdown(**kwargs)

        blocked.kill.side_effect = kill_blocked
        try:
            with patch.object(harness, "ThreadPoolExecutor", return_value=pool), \
                    patch.object(pool, "shutdown", side_effect=join_pool), \
                    patch.object(harness, "_spawn_worker_proc", side_effect=lambda *args: failed if args[-1].endswith("w0.stderr.log") else blocked), \
                    patch.object(harness.bpd, "_handshake", side_effect=handshake), \
                    patch.object(harness, "_drive_open_loop") as drive:
                with self.assertRaisesRegex(RuntimeError, "fake handshake failed"):
                    harness._run_open_workers(
                        "fake", [(0, 0), (0, 1)], {}, "warn", "/fake", registry, 4, 10.0, 1.0,
                        daemon_pid=321,
                    )
        finally:
            release.set()
            shutdown(wait=True, cancel_futures=True)
        drive.assert_not_called()
        self.assertTrue(entered.is_set())
        blocked.kill.assert_called_once()
        self.assertEqual(order, ["kill", "join"])
        self.assertEqual(registry, {(0, 0): failed, (0, 1): blocked})


class NamedMixTests(unittest.TestCase):
    def test_mix_names_its_classes_write_set_and_wall_clock_window(self):
        clock = VirtualClock()
        pool = SlowServicePool(clock, [0.01] * 4)
        connections = [(None, harness.WorkerResult(0, 0))]
        menu = harness.MIXES["f7"]
        plan = [harness._op_audit_append, harness._op_bulk_ingest, harness._op_audit_append, harness._op_comm_send]
        calls = []

        def served(fn):
            def service(proc, tenant, sequence, request_id=None):
                calls.append(harness._OP_NAMES[fn])
                return harness.OpOutcome(harness._OP_NAMES[fn], True, 40)
            return service

        fakes = {fn: served(fn) for fn, _ in menu}
        with patch.dict(harness._OP_NAMES, {fakes[fn]: harness._OP_NAMES[fn] for fn in fakes}):
            report = harness._drive_open_loop(
                connections, pool, 10.0, 4, 1.0, pick_op=iter([fakes[fn] for fn in plan]).__next__,
                clock=clock, sleep=clock.sleep, menu=menu, wall_clock=lambda: 1_763_424_000.25 + clock(),
            )
        self.assertEqual(calls, ["stream.append", "stream.batch", "stream.append", "comm.send"])
        self.assertEqual(sorted(report["classes"]),
                         ["comm.mark_read", "comm.send", "stream.append", "stream.batch", "update"])
        self.assertEqual(report["classes"]["stream.append"]["submitted"], 2)
        self.assertAlmostEqual(report["classes"]["update"]["configured_offered_rate_per_s"], 2.0)
        self.assertEqual(report["write_workload"]["classes"],
                         ["stream.append", "comm.mark_read", "update", "comm.send", "stream.batch"])
        self.assertEqual(report["write_workload"]["bulk_ingest_members"], harness.BULK_INGEST_MEMBERS)
        self.assertEqual(report["window_utc"]["start"], "2025-11-18T00:00:00.250Z")
        self.assertEqual(report["window_utc"]["end"], "2025-11-18T00:00:00.650Z")

    def test_plan_draws_one_op_per_arrival_from_the_menu(self):
        plan = harness.plan_arrivals(harness.MIXES["read-receipt"], 5)
        self.assertEqual(plan, [harness._op_read_receipt] * 5)
        self.assertEqual(harness.plan_arrivals(harness.MIXES["f7"], 0), [])

    def test_mix_without_arrival_rate_is_refused(self):
        argv = ["bench_load_harness.py", "--mix", "comm-send"]
        with patch.object(harness.sys, "argv", argv), contextlib.redirect_stderr(io.StringIO()) as err:
            with self.assertRaises(SystemExit):
                harness.main()
        self.assertIn("needs --arrival-rate", err.getvalue())


class FixtureTests(unittest.TestCase):
    def fake_server(self, inbox_ids, page=2):
        calls = []

        def call(proc, verb, args, request_id=None):
            calls.append((proc, verb, args))
            if verb == "create":
                return {"id": f"entity-{proc}"}
            if verb == "whoami":
                return {"actor_id": "resolved-fixture-actor"}
            if verb == "comm.send":
                return {"id": "outbound"}
            if verb == "comm.inbox":
                offset = args["offset"]
                chunk = inbox_ids[offset:offset + page]
                more = offset + page < len(inbox_ids)
                return {"messages": [{"full_id": i} for i in chunk], "has_more": more,
                        "next_offset": offset + page if more else None}
            if verb == "comm.mark_read":
                return {"marked_count": 1 if args["ids"][0] != "bad" else 0}
            raise AssertionError(verb)
        return calls, call

    def test_first_worker_fills_the_tenant_pool_and_siblings_share_it(self):
        calls, call = self.fake_server(["m1", "m2", "m3"])
        pool = harness.deque()
        planned = {"update": 2, "comm.mark_read": 3}
        with patch.object(harness.bpd, "_call_verb", side_effect=call):
            first = harness._prepare_fixtures("w0", 4, 0, planned, pool)
            second = harness._prepare_fixtures("w1", 4, 1, planned, pool)
        sends = [args for _, verb, args in calls if verb == "comm.send"]
        self.assertEqual(len(sends), 3)
        self.assertTrue(all(a["to"] == "resolved-fixture-actor" and a["self_send"] for a in sends))
        self.assertEqual([proc for proc, verb, _ in calls if verb == "comm.inbox"], ["w0", "w0"])
        self.assertEqual(list(pool), ["m1", "m2", "m3"])
        self.assertIs(first["receipts"], second["receipts"])
        self.assertEqual((first["entity_id"], second["entity_id"]), ("entity-w0", "entity-w1"))

    def test_inbox_count_unlike_the_plan_stops_setup(self):
        _, call = self.fake_server(["m1"])
        with patch.object(harness.bpd, "_call_verb", side_effect=call):
            with self.assertRaisesRegex(RuntimeError, "sent 2 messages to tenant 0, its inbox lists 1 distinct unread"):
                harness._prepare_fixtures("w0", 0, 0, {"comm.mark_read": 2}, harness.deque())

    def test_fixture_send_retries_typed_saturation_then_seeds_once(self):
        calls, serve = self.fake_server(["m1"])
        attempts = []
        refusal = harness.mbc.VerbFailure("comm.send", {
            "code": "writer_queue_saturated", "retryable": True, "retry_after_ms": 250,
        })

        def call(proc, verb, args, request_id=None):
            if verb == "comm.send":
                attempts.append(dict(args))
                if len(attempts) == 1:
                    raise refusal
                sleep.assert_called_once_with(0.25)
            return serve(proc, verb, args, request_id)

        pool = harness.deque()
        with patch.object(harness.bpd, "_call_verb", side_effect=call), \
                patch.object(harness.time, "sleep") as sleep:
            fixtures = harness._prepare_fixtures(
                "w0", 4, 0, {"comm.mark_read": 1}, pool, capture_acks=True,
            )
        self.assertEqual(attempts, [
            {"to": "resolved-fixture-actor", "content": "receipt fixture 0", "self_send": True},
        ] * 2)
        self.assertEqual([verb for _, verb, _ in calls], ["whoami", "comm.send", "comm.inbox"])
        self.assertEqual(list(pool), ["m1"])
        self.assertIs(fixtures["receipts"], pool)
        self.assertEqual(fixtures["readback_receipt_ids"], frozenset({"m1"}))
        sleep.assert_called_once_with(0.25)

    def test_fixture_send_persistent_saturation_stops_after_five_attempts(self):
        calls, serve = self.fake_server([])
        attempts = []
        refusal = harness.mbc.VerbFailure("comm.send", {
            "code": "writer_queue_saturated", "retryable": True, "retry_after_ms": 250,
        })

        def call(proc, verb, args, request_id=None):
            if verb == "comm.send":
                attempts.append(dict(args))
                raise refusal
            return serve(proc, verb, args, request_id)

        pool = harness.deque()
        with patch.object(harness.bpd, "_call_verb", side_effect=call), \
                patch.object(harness.time, "sleep") as sleep, \
                self.assertRaisesRegex(RuntimeError, "fixture comm.send exhausted 5 attempts") as raised:
            harness._prepare_fixtures("w0", 4, 0, {"comm.mark_read": 1}, pool)
        self.assertIs(raised.exception.__cause__, refusal)
        self.assertEqual(len(attempts), 5)
        self.assertTrue(all(args == attempts[0] for args in attempts))
        self.assertEqual([item.args for item in sleep.call_args_list], [(0.25,)] * 4)
        self.assertEqual([verb for _, verb, _ in calls], ["whoami"])
        self.assertEqual(list(pool), [])

    def test_line_222_unknown_disposition_is_one_attempt_without_retry(self):
        error = ast.literal_eval(LINE_222_ERROR)
        self.assertEqual(repr(error), LINE_222_ERROR)
        refusal = harness.mbc.VerbFailure("comm.send", error)
        self.assertEqual(str(refusal), f"Verb comm.send failed: {LINE_222_ERROR}")
        pool = harness.deque()
        with patch.object(harness.bpd, "_call_verb", side_effect=[
            {"actor_id": "resolved-fixture-actor"}, refusal,
        ]) as call, patch.object(harness.time, "sleep") as sleep, \
                self.assertRaises(harness.mbc.VerbFailure) as raised:
            harness._prepare_fixtures("w0", 4, 0, {"comm.mark_read": 1}, pool)
        self.assertIs(raised.exception, refusal)
        self.assertIs(raised.exception.error, error)
        self.assertEqual([item.args[1] for item in call.call_args_list], ["whoami", "comm.send"])
        sleep.assert_not_called()
        self.assertEqual(list(pool), [])

    def test_line_222_only_not_committed_change_retries_after_the_advertised_delay(self):
        original = ast.literal_eval(LINE_222_ERROR)
        error = {**original, "domain_disposition": "not_committed"}
        self.assertEqual(
            {key for key in original if original[key] != error[key]}, {"domain_disposition"},
        )
        self.assertEqual(set(error), set(original))
        refusal = harness.mbc.VerbFailure("comm.send", error)
        clock = VirtualClock()
        calls, serve = self.fake_server(["m1"])
        attempts = []

        def call(proc, verb, args, request_id=None):
            if verb == "comm.send":
                attempts.append((clock(), dict(args)))
                if len(attempts) == 1:
                    raise refusal
            return serve(proc, verb, args, request_id)

        pool = harness.deque()
        with patch.object(harness.bpd, "_call_verb", side_effect=call), \
                patch.object(harness.time, "monotonic", side_effect=clock), \
                patch.object(harness.time, "sleep", side_effect=clock.sleep) as sleep:
            fixtures = harness._prepare_fixtures(
                "w0", 4, 0, {"comm.mark_read": 1}, pool,
                capture_acks=True, setup_deadline=10.0,
            )
        self.assertEqual(len(attempts), 2)
        self.assertGreaterEqual(attempts[1][0] - attempts[0][0], error["retry_after_ms"] / 1000)
        self.assertEqual(attempts[1][1], attempts[0][1])
        sleep.assert_called_once_with(0.25)
        self.assertEqual([verb for _, verb, _ in calls], ["whoami", "comm.send", "comm.inbox"])
        self.assertEqual(list(pool), ["m1"])
        self.assertIs(fixtures["receipts"], pool)
        self.assertEqual(fixtures["readback_receipt_ids"], frozenset({"m1"}))

    def test_line_222_not_committed_exhaustion_preserves_the_last_refusal(self):
        original = ast.literal_eval(LINE_222_ERROR)
        error = {**original, "domain_disposition": "not_committed"}
        self.assertEqual(
            {key for key in original if original[key] != error[key]}, {"domain_disposition"},
        )
        self.assertEqual(set(error), set(original))
        refusals = [
            harness.mbc.VerbFailure("comm.send", dict(error))
            for _ in range(harness.FIXTURE_WRITE_ATTEMPTS)
        ]
        clock = VirtualClock()
        calls, serve = self.fake_server([])
        attempts = []

        def call(proc, verb, args, request_id=None):
            if verb == "comm.send":
                attempts.append((clock(), dict(args)))
                raise refusals[len(attempts) - 1]
            return serve(proc, verb, args, request_id)

        pool = harness.deque()
        with patch.object(harness.bpd, "_call_verb", side_effect=call), \
                patch.object(harness.time, "monotonic", side_effect=clock), \
                patch.object(harness.time, "sleep", side_effect=clock.sleep) as sleep, \
                self.assertRaisesRegex(
                    RuntimeError,
                    f"fixture comm.send exhausted {harness.FIXTURE_WRITE_ATTEMPTS} attempts",
                ) as raised:
            harness._prepare_fixtures(
                "w0", 4, 0, {"comm.mark_read": 1}, pool, setup_deadline=10.0,
            )
        self.assertIs(raised.exception.__cause__, refusals[-1])
        self.assertIsNot(raised.exception.__cause__, refusals[0])
        self.assertEqual(raised.exception.__cause__.error, error)
        self.assertEqual(len(attempts), harness.FIXTURE_WRITE_ATTEMPTS)
        self.assertTrue(all(args == attempts[0][1] for _, args in attempts))
        for previous, current in zip(attempts, attempts[1:]):
            self.assertGreaterEqual(current[0] - previous[0], error["retry_after_ms"] / 1000)
        self.assertEqual(
            [item.args for item in sleep.call_args_list],
            [(0.25,)] * (harness.FIXTURE_WRITE_ATTEMPTS - 1),
        )
        self.assertEqual([verb for _, verb, _ in calls], ["whoami"])
        self.assertEqual(list(pool), [])

    def test_fixture_send_retry_cannot_outlive_the_shared_setup_budget(self):
        refusal = harness.mbc.VerbFailure("comm.send", {
            "code": "writer_queue_saturated", "retryable": True, "retry_after_ms": 250,
        })
        pool = harness.deque()
        with patch.object(harness.bpd, "_call_verb", side_effect=[
            {"actor_id": "resolved-fixture-actor"}, refusal,
        ]) as call, patch.object(harness.time, "sleep") as sleep, \
                patch.object(harness.time, "monotonic", return_value=9.9), \
                self.assertRaisesRegex(RuntimeError, "retry delay exceeds the remaining setup budget") as raised:
            harness._prepare_fixtures(
                "w0", 4, 0, {"comm.mark_read": 1}, pool, setup_deadline=10.0,
            )
        self.assertIs(raised.exception.__cause__, refusal)
        self.assertEqual([item.args[1] for item in call.call_args_list], ["whoami", "comm.send"])
        sleep.assert_not_called()
        self.assertEqual(list(pool), [])

    def test_fixture_send_does_not_retry_malformed_nonretryable_or_ambiguous_errors(self):
        valid = {"code": "writer_queue_saturated", "retryable": True, "retry_after_ms": 250}
        errors = [
            harness.mbc.VerbFailure("comm.send", value)
            for value in [None, [], "writer_queue_saturated", {},
                          {key: value for key, value in valid.items() if key != "retry_after_ms"}]
        ]
        errors.extend(harness.mbc.VerbFailure("comm.send", {**valid, "retry_after_ms": delay})
                      for delay in (None, "250", True, 0, -1, float("nan"), float("inf")))
        errors.extend(harness.mbc.VerbFailure("comm.send", {**valid, "retryable": retryable})
                      for retryable in (None, False, 1, "true"))
        errors.extend([
            harness.mbc.VerbFailure("comm.send", {**valid, "request_state": "side_effects_unknown"}),
            harness.mbc.VerbFailure("comm.send", {**valid, "domain_disposition": "unknown"}),
            harness.mbc.VerbFailure("comm.send", {**valid, "code": "writer_task_terminated",
                                                  "request_state": "side_effects_unknown"}),
            harness.mbc.VerbFailure("comm.send", {**valid, "code": "write_outcome_unknown",
                                                  "domain_disposition": "unknown"}),
            RuntimeError(str(valid)),
        ])
        for refusal in errors:
            with self.subTest(error=str(refusal)):
                pool = harness.deque()
                with patch.object(harness.bpd, "_call_verb", side_effect=[
                    {"actor_id": "resolved-fixture-actor"}, refusal,
                ]) as call, patch.object(harness.time, "sleep") as sleep, \
                        self.assertRaises(type(refusal)) as raised:
                    harness._prepare_fixtures("w0", 4, 0, {"comm.mark_read": 1}, pool)
                self.assertIs(raised.exception, refusal)
                self.assertEqual([item.args[1] for item in call.call_args_list], ["whoami", "comm.send"])
                sleep.assert_not_called()
                self.assertEqual(list(pool), [])

    def test_no_fixture_shape_means_no_fixture_call(self):
        calls, call = self.fake_server([])
        with patch.object(harness.bpd, "_call_verb", side_effect=call):
            self.assertEqual(harness._prepare_fixtures("w0", 0, 0, {"stream.append": 9}, harness.deque()), {})
        self.assertEqual(calls, [])

    def test_receipt_marks_each_message_once_and_reports_exhaustion_and_misses(self):
        calls, call = self.fake_server([])
        fixtures = {"receipts": harness.deque(["m1", "bad"])}
        with patch.object(harness.bpd, "_call_verb", side_effect=call):
            first = harness._op_read_receipt("w0", 0, 0, fixtures=fixtures)
            missed = harness._op_read_receipt("w0", 0, 1, fixtures=fixtures)
            empty = harness._op_read_receipt("w0", 0, 2, fixtures=fixtures)
        self.assertEqual([args["ids"] for _, _, args in calls], [["m1"], ["bad"]])
        self.assertTrue(first.ok)
        self.assertFalse(missed.ok)
        self.assertIn("unexpected result", missed.error)
        self.assertEqual((empty.ok, empty.error), (False, "read-receipt fixture pool exhausted"))

    def test_one_target_mark_read_preserves_member_only_storage_outcomes(self):
        cases = [
            ({"code": "writer_queue_saturated", "retryable": True, "timeout_ms": 100}, "store_refused"),
            ({"code": "write_outcome_unknown", "domain_disposition": "unknown"}, "outcome_unknown"),
        ]
        for error, expected in cases:
            result = {"marked_count": 0, "results": [{"mark_error_details": error}]}
            with self.subTest(expected=expected), patch.object(harness.bpd, "_call_verb", return_value=result):
                outcome = harness._op_read_receipt("w0", 0, 0, fixtures={"receipts": harness.deque(["m1"])})
            self.assertFalse(outcome.ok)
            self.assertEqual(outcome.failure_class, expected)

    def test_arrival_hands_fixtures_only_to_a_worker_that_has_them(self):
        seen = []

        def op(proc, tenant, sequence, request_id=None, **kwargs):
            seen.append(kwargs)
            return harness.OpOutcome("update", True, 1)

        plain, fitted = harness.WorkerResult(0, 0), harness.WorkerResult(0, 1)
        fitted.fixtures = {"entity_id": "e"}
        clock = VirtualClock()
        harness._execute_arrival((None, plain), op, 0, clock, request_id=5)
        harness._execute_arrival((None, fitted), op, 1, clock, request_id=6)
        self.assertEqual(seen, [{}, {"fixtures": {"entity_id": "e"}}])

    def test_every_registered_op_runs_on_a_worker_that_holds_fixtures(self):
        mixed = {fn for menu in harness.MIXES.values() for fn, _ in menu}
        self.assertLessEqual(mixed, set(harness._OP_NAMES), "an op in a mix has no registered name")
        verbs = []

        def call(proc, verb, args, request_id=None):
            verbs.append(verb)
            return {"id": "x", "marked_count": 1}

        fitted = harness.WorkerResult(0, 0)
        fitted.fixtures = {"entity_id": "e", "receipts": harness.deque(["m%d" % i for i in range(9)])}
        clock = VirtualClock()
        with patch.object(harness.bpd, "_call_verb", side_effect=call):
            for fn in harness._OP_NAMES:
                before = len(verbs)
                outcome, _, _ = harness._execute_arrival((None, fitted), fn, 0, clock, request_id=1)
                self.assertNotIn("unexpected keyword", outcome.error or "", fn.__name__)
                self.assertGreater(len(verbs), before, f"{fn.__name__} sent no verb")


# Fixed synthetic values, with the complete legacy report shape and field order.
# This is a serializer compatibility fixture, not a measured benchmark result.
CLOSED_LOOP_GOLDEN = {
    "meta": {
        "mode": "bench", "workers": 1, "tenants": 1, "workers_per_tenant": 1,
        "ops_per_worker": 1, "git_sha": "fixture-sha", "started_at": "fixture-time",
        "db_path": "/fixture/loadharness.db",
        "run_posture": "KHIVE_DAEMON_STRICT=1 KHIVE_WRITE_QUEUE=1", "finished_at": "fixture-time",
    },
    "smoke_result": "PASS", "smoke_errors": [],
    "oracle_probe_t0": {"oracle": "PENDING", "detail": "fixture"},
    "oracle_probe_post_load": {"oracle": "PENDING", "detail": "fixture"},
    "op_counts": {"memory.recall": 1}, "op_error_counts": {"memory.recall": 0},
    "dimensions": {
        "1_fallback": {
            "channel": "worker-stderr-scrape", "daemon_fallback_lines": 0,
            "reason_breakdown": {"config_mismatch": 0, "namespace_mismatch": 0, "other": 0},
            "note": "grep for literal 'daemon_fallback' event across every worker front-end's stderr; STRICT=1 elevates config/namespace-mismatch fallbacks to error-level but the substring is the same either way",
        },
        "2_recall_latency": {
            "channel": "client-measured", "n": 1, "p50_us": 40, "p95_us": 40, "p99_us": 40,
            "note": "meaningful cold-spike read requires --mode real; bench-embedder has no cold init to spike",
        },
        "3_embed_cold_start": {
            "channel": "daemon-log-scrape", "status": "not-implemented-this-round",
            "note": "no confirmed embedder-init log-event text found in this worktree during recon; only indirect corroboration available via dim-2's latency shape (no direct probe here)",
        },
        "4_wal_floor": {
            "channel": "daemon-frame (oracle)", "status": "PENDING",
            "t0": {"oracle": "PENDING", "detail": "fixture"},
            "post_load": {"oracle": "PENDING", "detail": "fixture"},
        },
        "5_wal_pin": {"channel": "daemon-frame (oracle)", "status": "PENDING"},
        "6_write_backpressure": {
            "channel": "client-op-results", "sqlite_busy_or_locked_count": 0,
            "note": "should be 0 under KHIVE_WRITE_QUEUE=1; a nonzero count means the write-queue is not absorbing write-write contention",
        },
        "7_backpressure_surfaced": {
            "channel": "client-op-results + daemon-frame (oracle)",
            "write_queue_full_typed_errors": 0, "oracle_status": "PENDING",
        },
        "8_attribution": {
            "channel": "client-readback", "checked": 0, "consistent_write_then_read": 0,
            "inconsistent_write_then_read": 0, "errored": 0, "distinct_attributed_actors": 0,
            "expected_distinct_actors": 1,
            "note": "does NOT assert a specific actor-string convention (see docstring on _attribution_probe for a real finding: the KHIVE_ACTOR-per-session pinning this harness's spec recommends is superseded by ADR-096's explicit-namespace fill rule in this worktree, so the attributed actor equals the namespace string, not '<namespace>_actor'). This checks write-then-read consistency and that distinct tenants get distinct attributed identities (no cross-tenant collapse).",
            "detail": [],
        },
        "9_knowledge_latency": {
            "channel": "client-measured",
            "compose": {"n": 0, "p50_us": 0.0, "p95_us": 0.0, "p99_us": 0.0},
            "search": {"n": 0, "p50_us": 0.0, "p95_us": 0.0, "p99_us": 0.0},
            "note": "renamed from 9_brain_slot_throughput, which mislabeled this block: it aggregated knowledge.compose and knowledge.search client latencies into one percentile set and measured nothing brain-slot-related",
        },
    },
}


class ClosedLoopCompatibilityTests(unittest.TestCase):
    def test_mode_off_report_matches_frozen_closed_loop_json_bytes(self):
        output = io.StringIO()
        process = Mock()
        result = harness.WorkerResult(0, 0)
        result.outcomes = [harness.OpOutcome("memory.recall", True, 40)]
        argv = ["bench_load_harness.py", "--mode", "bench", "--workers", "1",
                "--tenants", "1", "--ops-per-worker", "1"]
        with contextlib.ExitStack() as stack:
            stack.enter_context(contextlib.redirect_stdout(output))
            patches = [
                patch.object(harness.sys, "argv", argv),
                patch.object(harness, "_resolve_binary", return_value="fixture-binary"),
                patch.object(harness.tempfile, "mkdtemp", return_value="/fixture"),
                patch.object(harness.pathlib.Path, "write_text", return_value=0),
                patch.object(harness.pathlib.Path, "exists", return_value=True),
                patch.object(harness, "_assert_not_live_db"),
                patch.object(harness.subprocess, "Popen", return_value=process),
                patch.object(harness.bpd, "_handshake"),
                patch.object(harness.bpd, "_call_verb"),
                patch.object(harness.bpd, "assert_daemon_engaged"),
                patch.object(harness.mbc, "require_all_audit_success_rows"),
                patch.object(harness.bpd, "_teardown_daemon"),
                patch.object(harness.bpd, "_git_sha", return_value="fixture-sha"),
                patch.object(harness.bpd, "_iso_now", return_value="fixture-time"),
                patch.object(harness, "probe_oracle_channel", return_value={"oracle": "PENDING", "detail": "fixture"}),
                patch.object(harness, "_run_worker", return_value=result),
                patch.object(harness, "ThreadPoolExecutor", ImmediatePool),
            ]
            for selected in patches:
                stack.enter_context(selected)
            self.assertEqual(harness.main(), 0)
        text = output.getvalue()
        actual_json = text[text.index("{\n"):text.rindex("}") + 1]
        self.assertEqual(actual_json, json.dumps(CLOSED_LOOP_GOLDEN, indent=2, default=str))


class AuditSuccessRowsLoadPreflightTests(unittest.TestCase):
    def run_to_worker_boundary(self, arrival_rate=None, refuse=False, extra_argv=()):
        events, worker_envs, process = [], [], Mock()
        def preflight(proc):
            self.assertIs(proc, process)
            events.append("preflight")
            if refuse:
                raise RuntimeError("reduced mode refused")
        def oracle(*args):
            events.append("oracle")
            return {"oracle": "PENDING", "detail": "fixture"}
        def worker(*args, **kwargs):
            events.append("worker")
            if arrival_rate is not None:
                self.assertEqual(kwargs["daemon_pid"], 321)
            worker_envs.append(dict(args[2] if arrival_rate else args[3]))
            self.worker_options = kwargs
            raise RuntimeError("worker boundary")
        argv = ["bench_load_harness.py", "--mode", "bench", "--workers", "1",
                "--tenants", "1", "--ops-per-worker", "1"]
        if arrival_rate:
            argv.extend(["--arrival-rate", str(arrival_rate)])
        argv.extend(extra_argv)
        output = io.StringIO()
        with contextlib.ExitStack() as stack:
            stack.enter_context(contextlib.redirect_stdout(output))
            stack.enter_context(patch.dict(harness.os.environ, {"KHIVE_AUDIT_SUCCESS_ROWS": "reduced",
                                                                "KHIVE_WRITER_ATTEMPT_LOG": "1",
                                                                harness.CAPTURE_MIN_ENV: "123",
                                                                harness.CAPTURE_MAX_ENV: "456"}))
            patches = [patch.object(harness.sys, "argv", argv),
                       patch.object(harness, "_resolve_binary", return_value="fixture-binary"),
                       patch.object(harness.tempfile, "mkdtemp", return_value="/fixture"),
                       patch.object(harness.pathlib.Path, "write_text", return_value=0),
                       patch.object(harness.pathlib.Path, "exists", return_value=True),
                       patch.object(harness, "_assert_not_live_db"),
                       patch.object(harness.subprocess, "Popen", return_value=process),
                       patch.object(harness.bpd, "_handshake"),
                       patch.object(harness.bpd, "_call_verb"),
                       patch.object(harness.bpd, "assert_daemon_engaged", side_effect=lambda *a, **k: events.append("engaged")),
                       patch.object(harness.mbc, "require_all_audit_success_rows", side_effect=preflight),
                       patch.object(harness.bpd, "_teardown_daemon"),
                       patch.object(harness.bpd, "_git_sha", return_value="fixture-sha"),
                       patch.object(harness.bpd, "_iso_now", return_value="fixture-time"),
                       patch.object(harness, "probe_oracle_channel", side_effect=oracle),
                       patch.object(harness, "_run_worker", side_effect=worker),
                       patch.object(harness, "_run_open_workers", side_effect=worker),
                       patch.object(harness, "ThreadPoolExecutor", ImmediatePool),
                       patch.object(harness, "_read_pid_file", return_value=(321, "321"))]
            mocks = [stack.enter_context(selected) for selected in patches]
            self.assertEqual(harness.main(), 1)
        process.stdin.close.assert_called_once()
        process.wait.assert_called_once()
        mocks[11].assert_called_once()
        self.assertIn("reduced mode refused" if refuse else "worker boundary", output.getvalue())
        self.bootstrap_calls = mocks[8].call_args_list
        return events, mocks[6].call_args.kwargs["env"], worker_envs

    def test_preflight_precedes_oracle_and_worker_fanout(self):
        for rate in (None, 10):
            with self.subTest(rate=rate):
                events, _, _ = self.run_to_worker_boundary(rate)
                self.assertEqual(events, ["engaged", "preflight", "oracle", "worker"])

    def test_refusal_prevents_oracle_and_worker_fanout(self):
        for rate in (None, 10):
            with self.subTest(rate=rate):
                events, _, _ = self.run_to_worker_boundary(rate, refuse=True)
                self.assertEqual(events, ["engaged", "preflight"])

    def test_bootstrap_and_workers_inherit_all(self):
        for rate in (None, 10):
            with self.subTest(rate=rate):
                _, bootstrap_env, worker_envs = self.run_to_worker_boundary(rate)
                self.assertEqual(bootstrap_env["KHIVE_AUDIT_SUCCESS_ROWS"], "all")
                self.assertEqual(len(worker_envs), 1)
                self.assertEqual(worker_envs[0]["KHIVE_AUDIT_SUCCESS_ROWS"], "all")

    def test_attempt_log_reaches_the_daemon_only_when_asked_and_lands_in_the_sink_dir(self):
        with tempfile.TemporaryDirectory() as tmp:
            sink = os.path.join(tmp, "sink")
            _, off_env, _ = self.run_to_worker_boundary(10, extra_argv=["--sink-dir", sink])
            self.assertNotIn("KHIVE_WRITER_ATTEMPT_LOG", off_env)
            self.assertEqual(off_env["KHIVE_WRITER_TIMEOUT_SINK_DIR"], os.path.realpath(sink))
            self.assertEqual(off_env["KHIVE_WRITER_TIMEOUT_SINK_HEARTBEAT_MS"], str(harness.SINK_HEARTBEAT_MS))
            self.assertTrue(os.path.isdir(sink))
            _, on_env, worker_envs = self.run_to_worker_boundary(10, extra_argv=["--sink-dir", sink, "--writer-attempt-log"])
            self.assertEqual(on_env["KHIVE_WRITER_ATTEMPT_LOG"], "1")
            self.assertEqual(worker_envs[0]["KHIVE_WRITER_ATTEMPT_LOG"], "1")

    def test_capture_is_absent_by_default_and_inherited_bounds_never_leak(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(harness.random, "SystemRandom", side_effect=AssertionError("scope is disabled")):
            for rate, logging in ((None, False), (10, False), (10, True)):
                options = ["--sink-dir", tmp] + (["--writer-attempt-log"] if logging else [])
                with self.subTest(rate=rate, logging=logging):
                    _, bootstrap, workers = self.run_to_worker_boundary(rate, extra_argv=options)
                    for env in (bootstrap, *workers):
                        self.assertNotIn(harness.CAPTURE_MIN_ENV, env)
                        self.assertNotIn(harness.CAPTURE_MAX_ENV, env)
                    self.assertNotIn("request_id_prefix", self.worker_options)

    def test_capture_range_reaches_bootstrap_and_measured_workers_without_marking_setup(self):
        generator = Mock()
        generator.randrange.return_value = 0xABC
        rng_state = harness.random.getstate()
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(harness.random, "SystemRandom", return_value=generator) as factory:
            _, bootstrap, workers = self.run_to_worker_boundary(10, extra_argv=[
                "--sink-dir", tmp, "--writer-attempt-log", "--writer-capture-arrivals", "--ops-per-worker", "7",
            ])
        factory.assert_called_once_with()
        generator.randrange.assert_called_once_with(1, 1 << 32)
        self.assertEqual(harness.random.getstate(), rng_state)
        for env in (bootstrap, *workers):
            self.assertEqual(env[harness.CAPTURE_MIN_ENV], str(0xABC << 20))
            self.assertEqual(env[harness.CAPTURE_MAX_ENV], str((0xABC << 20) + 7))
        self.assertEqual(self.worker_options["request_id_prefix"], 0xABC)
        self.assertTrue(self.bootstrap_calls)
        self.assertTrue(all("request_id" not in call.kwargs for call in self.bootstrap_calls))

    def test_capture_requires_logging_open_loop_and_a_nonempty_bounded_plan_before_startup(self):
        base = ["bench_load_harness.py", "--workers", "1", "--tenants", "1", "--writer-capture-arrivals",
                "--sink-dir", "/unused"]
        invalid = [[], ["--writer-attempt-log"], ["--arrival-rate", "10"],
                   ["--writer-attempt-log", "--arrival-rate", "10", "--ops-per-worker", "0"],
                   ["--writer-attempt-log", "--arrival-rate", "10", "--ops-per-worker", str((1 << 20) + 1)]]
        for extra in invalid:
            with self.subTest(extra=extra), patch.object(harness.sys, "argv", base + extra), \
                    patch.object(harness, "_resolve_binary") as resolve, \
                    contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                try:
                    harness.main()
                finally:
                    resolve.assert_not_called()

    def test_the_sweep_reads_the_drain_timeout_error_the_harness_writes(self):
        from scripts.perf import f7_sweep

        error = harness.format_worker_error(12, 34, harness.DRAIN_TIMEOUT_CRASH)
        self.assertEqual(error, "tenant=12 worker=34: open-loop drain exceeded --worker-timeout")
        report = {"smoke_errors": [error], "arrival": {"counts": {"outstanding": 1}}}
        self.assertTrue(f7_sweep.drain_timeout_only(report, 1))

    def test_daemon_env_names_match_the_constants_the_sink_reads(self):
        source = pathlib.Path(__file__).resolve().parents[2] / "crates/khive-db/src/timeout_sink.rs"
        consts = dict(re.findall(r'^const (\w+): &str = "([^"]+)";', source.read_text(), re.MULTILINE))
        self.assertEqual((harness.ATTEMPT_LOG_ENV, harness.SINK_DIR_ENV, harness.SINK_HEARTBEAT_ENV),
                         (consts.get("WRITER_ATTEMPT_LOG_ENV"), consts.get("SINK_DIR_OVERRIDE_ENV"),
                          consts.get("HEARTBEAT_MS_OVERRIDE_ENV")))

    def test_attempt_log_without_sink_dir_is_refused(self):
        argv = ["bench_load_harness.py", "--arrival-rate", "10", "--writer-attempt-log"]
        with patch.object(harness.sys, "argv", argv), contextlib.redirect_stderr(io.StringIO()) as err:
            with self.assertRaises(SystemExit):
                harness.main()
        self.assertIn("needs --sink-dir", err.getvalue())


if __name__ == "__main__":
    unittest.main()
