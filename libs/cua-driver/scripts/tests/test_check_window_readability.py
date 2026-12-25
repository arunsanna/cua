from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "check-window-readability.py"

# Answers from a JSON file instead of a desktop.
FAKE_DRIVER = """#!{python}
import json, sys
state = json.load(open({state!r}))
tool, arguments = sys.argv[2], json.loads(sys.argv[3])
if tool == "list_windows":
    print(json.dumps({{"windows": state["windows"]}}))
elif tool == "get_window_state" and arguments["include_screenshot"] is False:
    print(json.dumps(state["reads"][str(arguments["window_id"])]))
else:
    sys.exit("unexpected call: " + tool)
"""


def _run(tmp_path: Path, windows: list[dict], reads: dict) -> subprocess.CompletedProcess[str]:
    state = tmp_path / "state.json"
    state.write_text(json.dumps({"windows": windows, "reads": reads}), encoding="utf-8")
    driver = tmp_path / "driver"
    driver.write_text(
        FAKE_DRIVER.format(python=sys.executable, state=str(state)), encoding="utf-8"
    )
    driver.chmod(0o755)
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--driver", str(driver)],
        capture_output=True,
        text=True,
    )


def _window(window_id: int, **extra: object) -> dict:
    return {"window_id": window_id, "pid": 7, "app_name": "Terminal", **extra}


def _refusal(**extra: object) -> dict:
    return {"degraded": True, "degraded_reason": "ax_window_unresolved: no AXWindow", **extra}


pytestmark = pytest.mark.skipif(os.name != "posix", reason="requires an executable script")


def test_passes_when_every_refused_window_was_marked(tmp_path: Path) -> None:
    result = _run(
        tmp_path,
        [_window(1, ax_resolvable=True), _window(2, ax_resolvable=False), _window(3)],
        {"1": {}, "2": _refusal(ax_sibling_window_id=1), "3": _refusal()},
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert "3 windows, 2 refused (1 marked no, 1 unknown), 0 problem(s)" in result.stdout


def test_reports_a_window_marked_readable_but_refused(tmp_path: Path) -> None:
    result = _run(tmp_path, [_window(1, ax_resolvable=True)], {"1": _refusal()})
    assert result.returncode == 1
    assert "marked readable but refused" in result.stdout


def test_reports_a_named_sibling_that_is_refused_too(tmp_path: Path) -> None:
    result = _run(
        tmp_path,
        [_window(1, ax_resolvable=False)],
        {"1": _refusal(ax_sibling_window_id=2), "2": _refusal()},
    )
    assert result.returncode == 1
    assert "named sibling 2 is refused too" in result.stdout


def test_a_driver_without_the_field_is_not_a_pass(tmp_path: Path) -> None:
    result = _run(tmp_path, [_window(1)], {"1": {}})
    assert result.returncode == 2
    assert "ax_resolvable" in result.stderr
