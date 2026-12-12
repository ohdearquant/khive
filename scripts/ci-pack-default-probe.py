#!/usr/bin/env python3
"""Check the default pack surface of a freshly built kkernel binary."""

import argparse
import os
from pathlib import Path
import tempfile

from verify_local_artifact import parse_packs, run_mcp_probe, validate_probe


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("artifact", type=Path)
    parser.add_argument("packs")
    args = parser.parse_args()
    artifact = args.artifact.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="khive-default-pack-probe-") as directory:
        root = Path(directory)
        config = root / "khive.toml"
        config.write_text("", encoding="utf-8")
        environment = {
            key: value for key, value in os.environ.items() if not key.startswith("KHIVE_")
        }
        environment.update(
            {
                "HOME": str(root),
                "KHIVE_CONFIG": str(config),
                "KHIVE_DB": ":memory:",
                "KHIVE_LOG": "error",
                "KHIVE_NO_DAEMON": "1",
                "KHIVE_NO_EMBED": "1",
            }
        )
        command = [
            str(artifact), "mcp", "--db", ":memory:", "--config", str(config),
            "--no-embed", "--log", "error",
        ]
        payload = run_mcp_probe(command, cwd=root, environment=environment, timeout_seconds=120.0)
        count = validate_probe(payload, parse_packs(args.packs), 1)
        print(f"default packs {args.packs}: {count} verbs")


if __name__ == "__main__":
    main()
