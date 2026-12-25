#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Cua AI, Inc.
"""Compare list_windows' `ax_resolvable` with what get_window_state answers (macOS).

Read-only: it lists every window, reads each accessibility tree without a
screenshot, and sends no input.

  python3 check-window-readability.py [--driver cua-driver-local] [--json]

Exit 0: no window marked readable was refused as `ax_window_unresolved`, and
every sibling a refusal named could be read. Exit 1: at least one was not.
Exit 2: the check could not run, for example because the driver is too old to
report `ax_resolvable`.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys

UNRESOLVED = "ax_window_unresolved"
CALL_TIMEOUT_S = 30


def call(driver: str, tool: str, arguments: dict) -> tuple[dict | None, str]:
    """The structured result of one tool call, or None and the error text."""
    try:
        done = subprocess.run(
            [driver, "call", tool, json.dumps(arguments)],
            capture_output=True,
            text=True,
            timeout=CALL_TIMEOUT_S,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        return None, str(error)
    try:
        result = json.loads(done.stdout)
    except ValueError:
        result = None
    if done.returncode == 0 and isinstance(result, dict):
        return result, ""
    return None, (done.stderr or done.stdout).strip()


def list_windows(driver: str) -> list[dict]:
    result, error = call(driver, "list_windows", {})
    if result is None:
        sys.exit(f"list_windows failed: {error}")
    return result["windows"]


def read(driver: str, pid: int, window_id: int) -> tuple[str, int | None]:
    """How get_window_state answers, and the sibling window its refusal names."""
    result, error = call(
        driver,
        "get_window_state",
        {"pid": pid, "window_id": window_id, "include_screenshot": False},
    )
    if result is None:
        return "error: " + (error.splitlines() or ["no output"])[0][:120], None
    if not result.get("degraded"):
        return "read", None
    code = str(result.get("degraded_reason", "degraded")).split(":", 1)[0]
    return code, result.get("ax_sibling_window_id")


def still_marked_readable(driver: str, window_id: int) -> bool:
    return any(
        row["window_id"] == window_id and row.get("ax_resolvable") is True
        for row in list_windows(driver)
    )


def check(driver: str) -> list[dict]:
    windows = list_windows(driver)
    if windows and not any("ax_resolvable" in row for row in windows):
        print("no window carries ax_resolvable: driver too old, or screen locked", file=sys.stderr)
        sys.exit(2)
    rows = []
    for window in windows:
        pid, window_id = window["pid"], window["window_id"]
        marked = window.get("ax_resolvable")
        answer, sibling = read(driver, pid, window_id)
        problem = None
        if marked is True and answer == UNRESOLVED and still_marked_readable(driver, window_id):
            # Windows close and tabs switch during the scan, so ask once more.
            answer, sibling = read(driver, pid, window_id)
            if answer == UNRESOLVED:
                problem = "marked readable but refused"
        if sibling is not None and read(driver, pid, sibling)[0] == UNRESOLVED:
            problem = problem or f"named sibling {sibling} is refused too"
        rows.append(
            {
                "window_id": window_id,
                "pid": pid,
                "app_name": window["app_name"],
                "ax_resolvable": marked,
                "answer": answer,
                "sibling": sibling,
                "problem": problem,
            }
        )
    return rows


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--driver", default="cua-driver-local", help="driver command to run")
    parser.add_argument("--json", action="store_true", help="print the rows as JSON")
    options = parser.parse_args()
    rows = check(options.driver)
    problems = [row for row in rows if row["problem"]]
    if options.json:
        print(json.dumps(rows, indent=2))
    else:
        for row in rows:
            marked = {True: "yes", False: "no", None: "unknown"}[row["ax_resolvable"]]
            sibling = f" sibling={row['sibling']}" if row["sibling"] is not None else ""
            problem = f"  <-- {row['problem']}" if row["problem"] else ""
            print(
                f"{row['window_id']:>7} pid={row['pid']:<6} readable={marked:<7} "
                f"{row['answer']}{sibling} ({row['app_name']}){problem}"
            )
        refused = [row for row in rows if row["answer"] == UNRESOLVED]
        warned = sum(row["ax_resolvable"] is False for row in refused)
        unknown = sum(row["ax_resolvable"] is None for row in refused)
        print(
            f"{len(rows)} windows, {len(refused)} refused ({warned} marked no, "
            f"{unknown} unknown), {len(problems)} problem(s)"
        )
    return 1 if problems else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SystemExit as stop:
        if isinstance(stop.code, str):
            print(stop.code, file=sys.stderr)
            sys.exit(2)
        raise
