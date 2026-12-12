"""Locate the kkernel executable installed with khive."""

from __future__ import annotations

import os
import shutil
import sys
import sysconfig
from pathlib import Path


class BinaryNotFoundError(FileNotFoundError):
    """The configured or installed kkernel executable could not be found."""


def _scripts_dirs() -> list[Path]:
    """Return the current environment's normal and user scripts directories."""
    user_scheme = sysconfig.get_preferred_scheme("user")
    return list(dict.fromkeys([
        Path(sysconfig.get_path("scripts")),
        Path(sysconfig.get_path("scripts", user_scheme)),
    ]))


def find_kkernel() -> Path:
    """Find kkernel using KKERNEL, the scripts directories, then PATH."""
    hint = "Install a platform wheel of khive, put kkernel on PATH, or set KKERNEL."
    override = os.environ.get("KKERNEL")
    if override is not None:
        path = Path(override)
        if not path.is_file():
            raise BinaryNotFoundError(f"KKERNEL={override!r} is not a file. {hint}")
        return path

    executable = "kkernel.exe" if sys.platform == "win32" else "kkernel"
    checked = []
    for directory in _scripts_dirs():
        candidate = directory / executable
        if candidate.is_file():
            return candidate
        checked.append(str(candidate))
    found = shutil.which(executable)
    if found:
        return Path(found)
    checked.append(f"{executable} on PATH")
    raise BinaryNotFoundError(f"No kkernel binary found; checked {', '.join(checked)}. {hint}")
