"""Prove the recursion-time delivery backstop ships the right files.

WHY THIS EXISTS
---------------
The single most expensive failure on this stack is a *finished* document that
never reaches the user, and it is not an inference problem - it is a last-mile
copy the agent ran out of budget to perform. Measured 2026-12-10 (thread
46be0b39): the PDF was complete in `workspace/` at 22:55 and the DOCX at 22:56;
the run then spent every remaining super-step on `inspect_sect.py`,
`qa_layout.py`, `qa_images.py`, `inspect_docx2/3.py`, `inspect_order.py` and died
at the recursion ceiling without ever copying to `outputs/`. The user was told
the run failed while the deliverable sat one `cp` away.

The worker therefore copies a provably-stable file itself when a run is about to
report a step-limit failure (`_backstop_deliver_files` in
`patches/deer-flow-worker.py`). A prompt rule cannot cover this case: the agent
is out of budget by definition when it fires.

WHAT THIS CAUGHT
----------------
The first version preferred "named" files over generically named ones, and
dropped `report.pdf` - which was the actual 561,434-byte deliverable, byte
identical (md5 8ECB241E...) to the PDF the user eventually received - while
shipping `docx_proof.html`, which is scratch. Both outcomes were backwards. The
rule is now an exclusion of proof/preview tokens, because over-delivering costs
the user one ignored file while under-delivering costs them the document.

It also replays the real failed thread's workspace file mix when that thread is
still present on disk, so the check is not only synthetic.

USAGE
-----
    python scripts/test-delivery-backstop.py

Runs on the host if the deer-flow package is importable, otherwise inside the
running container via `docker exec`. Exit codes: 0 pass, 1 fail, 2 cannot check.
"""

from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

# The deer-flow package lives in the backend venv at /app/backend/.venv, not on
# the default `python3` PATH inside the container. Documenting "run inside the
# image" was not enough: the first execution attempt (`docker exec ... python`)
# failed with ModuleNotFoundError and exited 2, so the gate silently never ran.
_DEER_FLOW_PYTHON = "/app/backend/.venv/bin/python"

PASSED = 0
FAILED = 0


def check(condition: bool, name: str) -> None:
    global PASSED, FAILED
    if condition:
        print(f"  [PASS] {name}")
        PASSED += 1
    else:
        print(f"  [FAIL] {name}")
        FAILED += 1


def _worker():
    try:
        from deerflow.runtime.runs import worker
    except ModuleNotFoundError:
        print("cannot import deerflow.runtime.runs.worker - run inside the deer-flow image")
        sys.exit(2)
    if not hasattr(worker, "_backstop_deliver_files"):
        print("worker is missing _backstop_deliver_files - the delivery backstop is not applied")
        sys.exit(1)
    return worker


class _Paths:
    """Point the worker's get_paths() at a temp tree."""

    def __init__(self, root: Path) -> None:
        self.root = root

    def __enter__(self):
        import deerflow.config.paths as paths_mod

        self._original = paths_mod.get_paths
        root = self.root

        class _Stub:
            def sandbox_work_dir(self, thread_id, *, user_id=None):
                return root / "workspace"

            def sandbox_outputs_dir(self, thread_id, *, user_id=None):
                return root / "outputs"

        paths_mod.get_paths = lambda: _Stub()
        return self

    def __exit__(self, *exc):
        import deerflow.config.paths as paths_mod

        paths_mod.get_paths = self._original
        return False


def _write(path: Path, size: int, age_seconds: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"x" * size)
    old = time.time() - age_seconds
    os.utime(path, (old, old))


def _deliver(root: Path, thread_id: str = "t") -> list[str]:
    worker = _worker()
    with _Paths(root):
        return worker._backstop_deliver_files(thread_id, user_id=None)


def case_stable_file_is_shipped() -> None:
    print("CASE 1: a stable finished file is copied to outputs")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        _write(root / "workspace" / "report.docx", 4096, 600)
        got = _deliver(root, "c1")
        check(got == ["report.docx"], f"reported the deliverable (got {got})")
        check((root / "outputs" / "report.docx").exists(), "copied into outputs/")


def case_growing_file_is_not_shipped() -> None:
    print("CASE 2: a file still being written is NOT shipped")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        _write(root / "workspace" / "report.docx", 4096, 1)
        check(_deliver(root, "c2") == [], "nothing delivered")
        check(not (root / "outputs" / "report.docx").exists(), "outputs untouched")


def case_probe_sized_file_is_not_shipped() -> None:
    print("CASE 3: a probe-sized file is NOT shipped")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        _write(root / "workspace" / "report.docx", 100, 600)
        check(_deliver(root, "c3") == [], "nothing delivered")


def case_scratch_files_are_not_shipped() -> None:
    print("CASE 4: scratch artefacts (.py/.json/.png) are NOT shipped")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        for name in ("build-8.json", "fig_categories.png", "inspect_order.py", "qa_layout.py"):
            _write(root / "workspace" / name, 4096, 600)
        check(_deliver(root, "c4") == [], "nothing delivered")


def case_generic_name_is_still_a_deliverable() -> None:
    print("CASE 5: a GENERIC name is still a deliverable; proof renders are not")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        _write(root / "workspace" / "report.pdf", 9000, 900)
        _write(root / "workspace" / "proof.pdf", 9000, 900)
        _write(root / "workspace" / "docx_proof.html", 9000, 900)
        _write(root / "workspace" / "render-capability-test-report.docx", 9000, 600)
        got = _deliver(root, "c5")
        check("report.pdf" in got, f"generic-named report.pdf IS shipped (got {got})")
        check("render-capability-test-report.docx" in got, "named DOCX shipped")
        check("proof.pdf" not in got, "proof.pdf excluded")
        check("docx_proof.html" not in got, "docx_proof.html excluded")


def case_scratch_tokens_are_excluded() -> None:
    print("CASE 6: proof/preview/scratch tokens are excluded")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        for name in ("preview.pdf", "scratch.docx", "temp_report.xlsx", "report-final.docx"):
            _write(root / "workspace" / name, 9000, 600)
        got = _deliver(root, "c6")
        for name in ("preview.pdf", "scratch.docx", "temp_report.xlsx"):
            check(name not in got, f"{name} excluded")
        check("report-final.docx" in got, "report-final.docx kept (carries no scratch token)")


def case_is_idempotent() -> None:
    print("CASE 7: re-running does not duplicate or corrupt")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        _write(root / "workspace" / "report.docx", 4096, 600)
        first = _deliver(root, "c7")
        second = _deliver(root, "c7")
        check(first == ["report.docx"], "first pass delivers")
        check(second == ["report.docx"], "second pass is a no-op")
        check(len(list((root / "outputs").iterdir())) == 1, "no stray temp files")


def case_missing_workspace_is_survivable() -> None:
    print("CASE 8: a missing workspace does not raise")
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        (root / "outputs").mkdir()
        check(_deliver(root, "c8") == [], "returns empty, no exception")


REPLAY_THREAD = "46be0b39-0fc5-4311-84ae-c39520a8d718"
REPLAY_USER = "af4ef5c9-294c-4b5e-b94d-78c7636d7133"


def _replay_workspace() -> Path | None:
    candidates = [
        Path(f"/app/backend/.deer-flow/users/{REPLAY_USER}/threads/{REPLAY_THREAD}/user-data/workspace"),
        Path(__file__).resolve().parent.parent
        / "deploy/client-bundle/data/deer-flow/users" / REPLAY_USER / "threads" / REPLAY_THREAD / "user-data/workspace",
    ]
    for path in candidates:
        if path.is_dir():
            return path
    return None


def case_replay_real_failed_run() -> None:
    print("CASE 9: replay the REAL failed run's workspace file mix")
    real = _replay_workspace()
    if real is None:
        print("  [skip] the replayed thread is no longer on disk")
        return
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        workspace = root / "workspace"
        workspace.mkdir()
        for entry in os.scandir(real):
            if entry.is_file(follow_symlinks=False):
                shutil.copy2(entry.path, workspace / entry.name)

        got = _deliver(root, REPLAY_THREAD)

        # Ground truth: workspace/report.pdf was byte-identical (md5 8ECB241E...)
        # to the PDF the user finally received, so it MUST be shipped despite its
        # generic name. The proof renders are earlier drafts and must not be.
        for name in ("report.pdf", "render-capability-test-report.docx", "render-capability-test-report.md"):
            if (workspace / name).exists():
                check(name in got, f"ships {name}")
        for name in ("proof.pdf", "proof.html", "docx_proof.html"):
            if (workspace / name).exists():
                check(name not in got, f"excludes proof render {name}")
        scripts = [n for n in os.listdir(workspace) if n.endswith(".py")]
        check(not [n for n in scripts if n in got], f"shipped 0 of {len(scripts)} scratch .py files")
        for name in got:
            src = workspace / name
            dst = root / "outputs" / name
            same = hashlib.md5(src.read_bytes()).hexdigest() == hashlib.md5(dst.read_bytes()).hexdigest()
            check(same, f"{name} is byte-identical (md5)")


def _self_dispatch_into_container() -> int:
    """Re-run this file inside the deer-flow container and return its exit code.

    The worker under test (`_backstop_deliver_files`) lives in the shipped image,
    so testing the HOST copy of the patch would prove nothing about what clients
    run. The header always claimed this file dispatches itself; it did not, so the
    documented invocation failed with ModuleNotFoundError and exited 2 - a gate
    that can never run.
    """
    script = Path(__file__).resolve()
    target = "/tmp/pacgate-test-delivery-backstop.py"
    copied = subprocess.run(
        ["docker", "cp", str(script), f"deer-flow:{target}"],
        capture_output=True,
        text=True,
    )
    if copied.returncode != 0:
        print(f"cannot copy the test into the deer-flow container: {copied.stderr.strip()}")
        return 2
    try:
        result = subprocess.run(
            [
                "docker", "exec", "-w", "/app/backend",
                "-e", "PACGATE_IN_CONTAINER=1",
                "deer-flow", _DEER_FLOW_PYTHON, target,
            ],
            capture_output=True,
            text=True,
        )
        sys.stdout.write(result.stdout)
        sys.stderr.write(result.stderr)
        return result.returncode
    finally:
        subprocess.run(
            ["docker", "exec", "deer-flow", "rm", "-f", target],
            capture_output=True,
            text=True,
        )


def main() -> int:
    if os.environ.get("PACGATE_IN_CONTAINER") != "1":
        # Decide by capability, not by hostname: the deer-flow venv is the only
        # place the worker module exists.
        probe = subprocess.run(
            ["docker", "exec", "deer-flow", _DEER_FLOW_PYTHON, "-c", "import deerflow"],
            capture_output=True,
            text=True,
        )
        if probe.returncode == 0:
            return _self_dispatch_into_container()
        print("cannot import deerflow.runtime.runs.worker - run inside the deer-flow image")
        return 2
    _worker()
    cases = (
        case_stable_file_is_shipped,
        case_growing_file_is_not_shipped,
        case_probe_sized_file_is_not_shipped,
        case_scratch_files_are_not_shipped,
        case_generic_name_is_still_a_deliverable,
        case_scratch_tokens_are_excluded,
        case_is_idempotent,
        case_missing_workspace_is_survivable,
        case_replay_real_failed_run,
    )
    for case in cases:
        case()
    print(f"\nRESULT: {PASSED} passed, {FAILED} failed")
    return 1 if FAILED else 0


if __name__ == "__main__":
    sys.exit(main())
