"""Reuse the Python integration build only from a matching, successful main push."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def run(*args):
    return subprocess.check_output(args, timeout=60)


def identity():
    # The workflow pins the toolchain, target, feature set and exact build command.
    # Git tree entries cover nested manifests, source, Cargo.lock and Cargo configuration.
    inputs = run("git", "ls-tree", "-z", "HEAD", "--", "crates", ".cargo", "rust-toolchain",
                 "rust-toolchain.toml", ".github/workflows/ci.yml", "scripts/ci/python-kkernel.py")
    lock = run("git", "rev-parse", "--verify", "HEAD:crates/Cargo.lock")
    target = [os.environ[name] for name in ("RUNNER_OS", "RUNNER_ARCH", "CARGO_PROFILE_DEV_DEBUG")]
    return hashlib.sha256(inputs + lock + json.dumps(target).encode()).hexdigest()


def receipt(path, fingerprint, commit):
    with path.open("rb") as binary:
        return {"inputs": fingerprint, "source": commit, "sha256": hashlib.file_digest(binary, "sha256").hexdigest()}


def publish(directory, fingerprint):
    directory.mkdir()
    binary = directory / "kkernel"
    shutil.copyfile(os.environ["KKERNEL"], binary)
    info = receipt(binary, fingerprint, os.environ["GITHUB_SHA"])
    (directory / "receipt.json").write_text(json.dumps(info))
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"fingerprint={fingerprint}", file=output)


def candidate(repo, fingerprint):
    def api(path):
        return json.loads(run("gh", "api", f"repos/{repo}/actions/{path}"))

    name = f"python-kkernel-{fingerprint}"
    artifacts = api(f"artifacts?name={name}&per_page=20")["artifacts"]
    runs = {row["workflow_run"]["id"] for row in artifacts if row["name"] == name and not row["expired"]}
    if not runs:
        return None
    # A merged side branch is reachable from main but is not on its first-parent chain.
    run("git", "fetch", "--no-tags", "--depth=32", "--filter=blob:none", "origin", "+refs/heads/main:refs/ci/python-main")
    parents = run("git", "rev-list", "--first-parent", "--max-count=32", "refs/ci/python-main").decode().splitlines()
    history = api("workflows/ci.yml/runs?event=push&branch=main&status=success&per_page=32")
    for row in history["workflow_runs"]:
        if (row["id"] in runs and row["event"] == "push" and row["head_branch"] == "main"
                and row["head_sha"] in parents and row["conclusion"] == "success"
                and row["head_repository"]["full_name"] == repo):
            return row["id"], row["head_sha"], name
    return None


def restore(root, fingerprint):
    repo = os.environ["GITHUB_REPOSITORY"]
    found = candidate(repo, fingerprint)
    if found is None:
        return
    run_id, commit, name = found
    directory = Path(tempfile.mkdtemp(prefix="python-kkernel-", dir=root))
    run("gh", "run", "download", str(run_id), "-R", repo, "-n", name, "-D", str(directory))
    binary = directory / "kkernel"
    manifest = directory / "receipt.json"
    if any(path.is_symlink() or not path.is_file() for path in (binary, manifest)):
        return
    if not binary.stat().st_size or json.loads(manifest.read_text()) != receipt(binary, fingerprint, commit):
        return
    binary.chmod(0o500)
    print(f"Verified Python integration build from main push {run_id} at {commit} with inputs {fingerprint}")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"binary={binary}", file=output)


if __name__ == "__main__":
    root = Path(os.environ["RUNNER_TEMP"])
    if sys.argv[1:] == ["publish"]:
        publish(root / "python-kkernel", identity())
    elif sys.argv[1:] == ["restore"]:
        try:
            restore(root, identity())
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
            print(f"Python integration build unavailable ({type(error).__name__}), building from source")
    else:
        raise SystemExit("expected publish or restore")
