"""Executable discovery follows the configured search order."""

from pathlib import Path
import stat
import sys
import sysconfig

import pytest

from khive import binary
from khive.binary import BinaryNotFoundError, find_kkernel


EXE = "kkernel.exe" if sys.platform == "win32" else "kkernel"


def _make_binary(directory: Path) -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / EXE
    path.write_bytes(b"#!/bin/sh\nexit 0\n")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


@pytest.fixture
def isolated(tmp_path, monkeypatch):
    normal = tmp_path / "normal"
    user = tmp_path / "user"
    path_dir = tmp_path / "path"
    for directory in (normal, user, path_dir):
        directory.mkdir()
    monkeypatch.delenv("KKERNEL", raising=False)
    monkeypatch.setattr(binary, "_scripts_dirs", lambda: [normal, user])
    monkeypatch.setenv("PATH", str(path_dir))
    return normal, user, path_dir


def test_override_wins_over_installed_and_path(isolated, tmp_path, monkeypatch):
    normal, user, path_dir = isolated
    for directory in (normal, user, path_dir):
        _make_binary(directory)
    chosen = _make_binary(tmp_path / "override")
    monkeypatch.setenv("KKERNEL", str(chosen))
    assert find_kkernel() == chosen


@pytest.mark.parametrize("override", ["", "missing"])
def test_invalid_override_does_not_fall_through(isolated, tmp_path, monkeypatch, override):
    _make_binary(isolated[0])
    monkeypatch.setenv("KKERNEL", str(tmp_path / override) if override else override)
    with pytest.raises(BinaryNotFoundError, match="KKERNEL="):
        find_kkernel()


def test_normal_scripts_directory_precedes_user_and_path(isolated):
    normal, user, path_dir = isolated
    chosen = _make_binary(normal)
    _make_binary(user)
    _make_binary(path_dir)
    assert find_kkernel() == chosen


def test_user_scripts_directory_precedes_path(isolated):
    _, user, path_dir = isolated
    chosen = _make_binary(user)
    _make_binary(path_dir)
    assert find_kkernel() == chosen


def test_path_is_fallback(isolated, monkeypatch):
    chosen = _make_binary(isolated[2])
    monkeypatch.setattr(binary.shutil, "which", lambda executable: str(chosen))
    assert find_kkernel() == chosen


def test_missing_binary_reports_locations_and_install_hint(isolated):
    with pytest.raises(BinaryNotFoundError) as excinfo:
        find_kkernel()
    message = str(excinfo.value)
    assert str(isolated[0] / EXE) in message
    assert str(isolated[1] / EXE) in message
    assert f"{EXE} on PATH" in message
    assert "Install" in message


def test_scripts_directories_use_normal_and_user_schemes():
    expected = {
        Path(sysconfig.get_path("scripts")),
        Path(sysconfig.get_path("scripts", sysconfig.get_preferred_scheme("user"))),
    }
    assert set(binary._scripts_dirs()) == expected


def test_windows_uses_exe_name(isolated, monkeypatch):
    monkeypatch.setattr(binary.sys, "platform", "win32")
    chosen = isolated[0] / "kkernel.exe"
    chosen.write_bytes(b"binary")
    assert find_kkernel() == chosen
