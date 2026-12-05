"""Offline #7219 verifier controls; no daemon, sockets, subprocesses or load."""

import copy
import unittest
import uuid

from scripts.perf import bench_readback as rb


def ident(number):
    return str(uuid.UUID(int=number))


class Store:
    """Independent synthetic read transport with the current public reply shapes."""

    def __init__(self):
        self.records = {
            (0, ident(10)): {"id": ident(10), "namespace": "tenant_0", "kind": "message", "content": "sent body",
                             "properties": {"direction": "outbound", "from_actor": "tenant_0", "to_actor": "peer"}},
            (0, ident(11)): {"id": ident(11), "namespace": "tenant_0", "kind": "message", "content": "inbound fixture",
                             "properties": {"direction": "inbound", "read": True}},
            (0, ident(12)): {"id": ident(12), "namespace": "tenant_0", "kind": "concept", "description": "updated once"},
            (0, ident(13)): {"id": ident(13), "namespace": "tenant_0", "kind": "concept", "description": "updated twice"},
        }
        self.streams = {
            (0, "audit"): [{"seq": 3, "id": ident(20), "record": {"event": "audit", "nested": [True, 1, "1"]}}],
            (0, "batch"): [{"seq": 8, "id": ident(21), "record": {"member": 0}},
                           {"seq": 9, "id": ident(22), "record": {"member": 1}}],
        }
        self.calls = []

    def read(self, tenant, verb, args):
        self.calls.append((tenant, verb, copy.deepcopy(args)))
        if verb == "get":
            assert args["parse_content"] is False
            if (tenant, args["id"]) not in self.records:
                raise rb.ReadbackNotFound()
            return copy.deepcopy(self.records[tenant, args["id"]])
        assert verb == "stream.read", "verifier attempted a non-read verb"
        rows = [row for row in self.streams.get((tenant, args["stream"]), []) if row["seq"] > args["after"]]
        return {"entries": copy.deepcopy(rows[:args["limit"]]), "head_seq": rows[-1]["seq"] if rows else 0,
                "floor_seq": 1, "next_after": None}


def acknowledgements():
    return [
        rb.capture_ack(101, 0, "comm.send", {"to": "peer", "content": "sent body"},
                       {"id": "00000000", "full_id": ident(10), "from": "tenant_0", "to": "peer"}),
        rb.capture_ack(102, 0, "comm.mark_read", {"ids": [ident(11)]},
                       {"status": "success", "marked_count": 1, "results": [
                           {"id": "00000000", "full_id": ident(11), "status": "success", "read": True}]}),
        rb.capture_ack(103, 0, "stream.append", {"stream": "audit", "record": {"event": "audit", "nested": [True, 1, "1"]}},
                       {"seq": 3, "id": ident(20), "created_at": "2026-01-01T00:00:00Z"}),
        rb.capture_ack(104, 0, "stream.batch", {"atomic": True, "ops": [
            {"op": "append", "stream": "batch", "record": {"member": 0}},
            {"op": "append", "stream": "batch", "record": {"member": 1}}]},
                       {"committed": True, "results": [{"seq": 8, "id": ident(21)}, {"seq": 9, "id": ident(22)}]}),
        rb.capture_ack(105, 0, "update", {"id": ident(12), "description": "updated once"},
                       {"id": ident(12), "description": "updated once"}),
        rb.capture_ack(106, 0, "update", {"id": ident(13), "description": "updated twice"},
                       {"id": ident(13), "description": "updated twice"}),
    ]


class ReadbackTests(unittest.TestCase):
    def test_every_supported_class_verifies_exact_durable_effect(self):
        store = Store()
        result = rb.verify_acknowledgements(acknowledgements(), store.read)
        self.assertEqual((result["status"], result["acknowledged"], result["found"], result["missing"], result["unverified"]),
                         ("verified", 6, 6, 0, 0))
        self.assertEqual(set(result["classes"]), set(rb.CLASSES))
        self.assertEqual(result["classes"]["update"], {"acknowledged": 2, "found": 2, "missing": 0, "unverified": 0})
        self.assertEqual(result["missing_request_ids"], [])
        self.assertEqual(result["unverified_request_ids"], [])
        self.assertEqual(store.calls[4], (0, "get", {"id": ident(12), "parse_content": False}))
        self.assertEqual([args for _, verb, args in store.calls if verb == "stream.read"],
                         [{"stream": "audit", "after": 2, "limit": 1}, {"stream": "batch", "after": 7, "limit": 2}])

    def test_removing_each_acknowledged_effect_names_exactly_its_request(self):
        for missing_id in range(101, 107):
            with self.subTest(request_id=missing_id):
                store = Store()
                if missing_id == 101:
                    del store.records[0, ident(10)]
                elif missing_id == 102:
                    store.records[0, ident(11)]["properties"]["read"] = False
                elif missing_id == 103:
                    store.streams[0, "audit"].clear()
                elif missing_id == 104:
                    store.streams[0, "batch"].pop()
                else:
                    store.records[0, ident(missing_id - 93)]["description"] = "pre-load description"
                result = rb.verify_acknowledgements(acknowledgements(), store.read)
                self.assertEqual((result["acknowledged"], result["found"], result["missing"], result["unverified"]), (6, 5, 1, 0))
                self.assertEqual(result["missing_request_ids"], [missing_id])
                self.assertEqual(result["unverified_request_ids"], [])
                if missing_id == 104:
                    self.assertEqual(result["missing_requests"][0]["effects"], [
                        {"id": ident(22), "stream": "batch", "seq": 9, "member": 1, "reason": "stream entry not found"}])

    def test_matching_body_under_a_different_record_or_stream_id_is_missing(self):
        for target, expected in [("record", 101), ("stream", 103)]:
            with self.subTest(target=target):
                store = Store()
                if target == "record":
                    store.records[0, ident(10)]["id"] = ident(999)
                else:
                    store.streams[0, "audit"][0]["id"] = ident(999)
                result = rb.verify_acknowledgements(acknowledgements(), store.read)
                self.assertEqual(result["missing_request_ids"], [expected])
                self.assertEqual(result["found"], 5)

    def test_body_read_mark_namespace_and_array_types_are_checked(self):
        changes = [
            (101, lambda s: s.records[0, ident(10)].update(content="other body")),
            (102, lambda s: s.records[0, ident(11)]["properties"].update(read=1)),
            (105, lambda s: s.records[0, ident(12)].update(namespace="tenant_1")),
            (103, lambda s: s.streams[0, "audit"][0].update(record={"event": "audit", "nested": [1, 1, "1"]})),
        ]
        for expected, mutate in changes:
            with self.subTest(request_id=expected):
                store = Store(); mutate(store)
                result = rb.verify_acknowledgements(acknowledgements(), store.read)
                self.assertEqual(result["missing_request_ids"], [expected])

    def test_capture_is_a_snapshot_and_json_object_order_is_immaterial(self):
        args = {"stream": "audit", "record": {"nested": [True, 1, "1"], "event": "audit"}}
        response = {"id": ident(20), "seq": 3}
        ack = rb.capture_ack(103, 0, "stream.append", args, response)
        args["record"]["nested"].clear(); response["seq"] = 4
        self.assertEqual(rb.verify_acknowledgements([ack], Store().read)["found"], 1)

    def test_malformed_success_receipts_stay_acknowledged_but_unverified(self):
        cases = [
            ("comm.send", {"to": "peer", "content": "body"}, {"id": "abcd1234", "to": "peer", "from": "tenant_0"}),
            ("comm.mark_read", {"ids": [ident(11)]}, {"status": "success", "marked_count": 1, "results": [
                {"full_id": ident(99), "read": True, "status": "success"}]}),
            ("stream.append", {"stream": "audit", "record": {}}, {"seq": True, "id": ident(20)}),
            ("stream.batch", {"atomic": True, "ops": [{"op": "append", "stream": "batch", "record": {}}]},
             {"committed": True, "results": []}),
            ("update", {"id": ident(12), "description": "updated"}, {"id": ident(99)}),
        ]
        for verb, args, response in cases:
            with self.subTest(verb=verb):
                store = Store(); ack = rb.capture_ack(1, 0, verb, args, response)
                result = rb.verify_acknowledgements([ack], store.read)
                self.assertEqual((result["acknowledged"], result["found"], result["missing"], result["unverified"]), (1, 0, 0, 1))
                self.assertEqual(result["unverified_request_ids"], [1])
                self.assertEqual(result["status"], "incomplete")
                self.assertEqual(store.calls, [])

    def test_read_errors_do_not_masquerade_as_missing_records(self):
        def denied(*_):
            raise PermissionError("arbitrary not found text must not classify an error")
        result = rb.verify_acknowledgements(acknowledgements(), denied)
        self.assertEqual(result["unverified_request_ids"], list(range(101, 107)))
        self.assertEqual(result["missing_request_ids"], [])
        self.assertEqual(result["status"], "incomplete")
        self.assertNotIn("arbitrary", str(result))

    def test_duplicate_request_ids_refuse_to_claim_verified_coverage(self):
        ack = acknowledgements()[0]; store = Store()
        result = rb.verify_acknowledgements([ack, copy.deepcopy(ack)], store.read)
        self.assertEqual((result["acknowledged"], result["found"], result["unverified"]), (2, 0, 2))
        self.assertEqual(result["unverified_request_ids"], [101, 101])
        self.assertEqual(store.calls, [])

    def test_expired_readback_deadline_leaves_each_request_unverified(self):
        store = Store()
        result = rb.verify_acknowledgements(acknowledgements(), store.read, deadline=10.0, clock=lambda: 10.0)
        self.assertEqual(result["unverified_request_ids"], list(range(101, 107)))
        self.assertEqual(store.calls, [])

    def test_malformed_nonadvancing_stream_page_is_unverified(self):
        def stuck(*_):
            return {"entries": [{"seq": 2, "id": ident(20), "record": {}}]}
        result = rb.verify_acknowledgements([acknowledgements()[2]], stuck)
        self.assertEqual(result["unverified_request_ids"], [103])
        self.assertEqual(result["missing_request_ids"], [])

    def test_one_thousand_batch_members_are_all_checked_with_one_bounded_read(self):
        store = Store(); count = 1000
        store.streams[0, "large"] = [{"seq": n + 1, "id": ident(1000 + n), "record": {"member": n}} for n in range(count)]
        ack = rb.capture_ack(777, 0, "stream.batch", {"atomic": True, "ops": [
            {"op": "append", "stream": "large", "record": {"member": n}} for n in range(count)]},
            {"committed": True, "results": [{"seq": n + 1, "id": ident(1000 + n)} for n in range(count)]})
        result = rb.verify_acknowledgements([ack], store.read)
        self.assertEqual(result["found"], 1)
        self.assertEqual(store.calls, [(0, "stream.read", {"stream": "large", "after": 0, "limit": 1000})])
        store.streams[0, "large"][-1]["record"] = {"member": -1}
        result = rb.verify_acknowledgements([ack], store.read)
        self.assertEqual(result["missing_request_ids"], [777])
        self.assertEqual(result["missing_requests"][0]["effects"][0]["member"], 999)

    def test_readback_is_tenant_specific_even_for_the_same_stream_and_sequence(self):
        store = Store()
        store.streams[1, "audit"] = [{"seq": 3, "id": ident(90), "record": "tenant one"}]
        other = rb.capture_ack(999, 1, "stream.append", {"stream": "audit", "record": "tenant one"},
                               {"id": ident(90), "seq": 3})
        result = rb.verify_acknowledgements([acknowledgements()[2], other], store.read)
        self.assertEqual((result["found"], result["missing"]), (2, 0))
        del store.streams[1, "audit"]
        self.assertEqual(rb.verify_acknowledgements([acknowledgements()[2], other], store.read)["missing_request_ids"], [999])


if __name__ == "__main__":
    unittest.main()
