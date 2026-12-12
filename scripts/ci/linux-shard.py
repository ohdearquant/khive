"""Prove the executed portion of one full Linux nextest run. See ADR-205 A5."""

import hashlib
import json
import os
from pathlib import Path
import sys
import xml.etree.ElementTree as ET


def unique(items):
    obj = dict(items)
    if len(obj) != len(items):
        raise ValueError("duplicate nextest JSON key")
    return obj


def reference(path):
    data = json.loads(path.read_bytes(), object_pairs_hook=unique)
    wanted, ignored = set(), set()
    for binary, suite in data["rust-suites"].items():
        if not binary or suite["status"] != "listed" or suite["binary-id"] != binary:
            raise ValueError(f"unlisted or inconsistent test binary {binary!r}")
        for name, case in suite["testcases"].items():
            match = case["filter-match"]
            if not name or type(case["ignored"]) is not bool:
                raise ValueError("invalid nextest test case")
            if case["ignored"]:
                if match != {"status": "mismatch", "reason": "ignored"}:
                    raise ValueError(f"unexpected ignore reason for {binary} {name}")
                ignored.add((binary, name))
            elif match == {"status": "matches"}:
                wanted.add((binary, name))
            else:
                raise ValueError(f"unexpected exclusion of {binary} {name}")
    if not wanted or type(data["test-count"]) is not int or len(wanted) + len(ignored) != data["test-count"]:
        raise ValueError("empty or incomplete nextest list")
    return wanted, ignored


def executed(path):
    root = ET.parse(path).getroot()
    if root.tag != "testsuites" or not root.findall("testsuite"):
        raise ValueError("empty or malformed nextest report")
    for node in [root, *root.findall("testsuite")]:
        if (node.attrib["errors"] != "0" or node.attrib["failures"] != "0"
                or int(node.attrib["tests"]) != len(node.findall(".//testcase"))):
            raise ValueError("failed or incomplete nextest report")
    seen = set()
    for case in root.findall("./testsuite/testcase"):
        key = (case.attrib["classname"], case.attrib["name"])
        if key in seen or any(case.find(tag) is not None for tag in ("failure", "error", "skipped")):
            raise ValueError(f"duplicate or unsuccessful test {key}")
        seen.add(key)
    if not seen or len(seen) != int(root.attrib["tests"]):
        raise ValueError("empty or incomplete nextest report")
    return seen


def identify(keys):
    payload = json.dumps(sorted(keys), separators=(",", ":")).encode()
    return [len(keys), hashlib.sha256(payload).hexdigest()]


def main(shard):
    if shard not in ("1", "2"):
        raise ValueError("expected shard 1 or 2")
    tmp = Path(os.environ["RUNNER_TEMP"])
    report = Path("target/nextest/linux-full/junit.xml")
    tests = tmp / "linux-tests.json"
    if min(report.stat().st_mtime_ns, tests.stat().st_mtime_ns) < (tmp / "linux-start").stat().st_mtime_ns:
        raise ValueError("stale nextest report or list")
    wanted, ignored = reference(tests)
    ran = executed(report)
    if not ran < wanted:
        raise ValueError("expected a proper subset of the unpartitioned test identities")
    result = [identify(keys) for keys in (wanted, ignored, ran, wanted - ran)]
    print(f"Linux shard {shard}: {len(ran)} of {len(wanted)} tests, {len(ignored)} ignored")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"linux_{shard}={json.dumps(result)}", file=output)


if __name__ == "__main__":
    main(sys.argv[1])
