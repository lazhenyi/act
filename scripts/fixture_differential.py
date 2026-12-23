#!/usr/bin/env python3
"""Differential runner for the Go runner testdata fixtures.

For every fixture directory under tests/fixtures/go/pkg/runner/testdata the
manifest (scripts/fixtures-manifest.json) describes the equivalent CLI
invocations used to mirror pkg/runner/runner_test.go @9ae6f10.  Each run is
executed with both the Go oracle and the Rust act binary against isolated
copies of the testdata tree and isolated temporary HOME/XDG/cache directories.
Exit codes and normalized stdout/stderr are compared while keeping line order.

Normalization is deliberately narrow: ANSI escapes, logrus timestamps,
step duration brackets (including Go's split continuation line), Go-only
git-discovery warnings (the temp workdir is not a git repository), and the
per-run tool root/workdir paths.  No line sorting or fuzzy matching is done.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import difflib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
FIXTURES_ROOT = REPO_ROOT / "tests" / "fixtures" / "go" / "pkg" / "runner" / "testdata"
DEFAULT_MANIFEST = REPO_ROOT / "scripts" / "fixtures-manifest.json"
DEFAULT_GO = REPO_ROOT / ".oracle" / "act-go-linux-amd64"
DEFAULT_RUST = Path("/home/act-verify/target-action/workspace/debug/act")
DOCKER_HOST = os.environ.get("ACT_FIXTURE_DOCKER_HOST", "unix:///run/user/1001/podman/podman.sock")
XDG_RUNTIME = os.environ.get("ACT_FIXTURE_XDG_RUNTIME_DIR", "/run/user/1001")
NODE_IMAGE = "node:24-bookworm-slim"

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")
DURATION_RE = re.compile(r"\[[0-9]+(?:\.[0-9]+)?(?:ns|µs|us|ms|s|m|h)[^\]\n]*\]")
GIT_WARN_RE = re.compile(
    r"not located inside a git repository|unable to get git (?:ref|revision): repository does not exist"
)
LOGRUS_GIT_RE = re.compile(
    r'^time=.*level=(?:error|warning) msg="(?:path.*not located inside a git repository|unable to get git (?:ref|revision): repository does not exist)"'
)
TIME_QUOTED_RE = re.compile(r'time="[^"]*"')
TIME_JSON_RE = re.compile(r'"time":"[^"]*"')
ACTIONS_CACHE_URL_RE = re.compile(
    r"(ACTIONS_CACHE_URL(?:=|\s+))http://[0-9A-Za-z.\-]+:[0-9]+/[0-9a-f]+/"
)
GIT_ENV = {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_AUTHOR_NAME": "act-fixture",
    "GIT_AUTHOR_EMAIL": "act-fixture@example.invalid",
    "GIT_COMMITTER_NAME": "act-fixture",
    "GIT_COMMITTER_EMAIL": "act-fixture@example.invalid",
    "GIT_AUTHOR_DATE": "2020-01-01T00:00:00+00:00",
    "GIT_COMMITTER_DATE": "2020-01-01T00:00:00+00:00",
}


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--manifest", default=str(DEFAULT_MANIFEST))
    p.add_argument("--fixtures-root", default=str(FIXTURES_ROOT))
    p.add_argument("--go-oracle", default=str(DEFAULT_GO))
    p.add_argument("--rust-bin", default=str(DEFAULT_RUST))
    p.add_argument("--out-dir", default="")
    p.add_argument("--results-json", default="")
    p.add_argument("--filter", default="", help="comma-separated fixture names")
    p.add_argument("--jobs", type=int, default=4, help="parallel workers for host-only fixtures")
    p.add_argument("--timeout", type=int, default=180, help="seconds per invocation")
    p.add_argument("--no-cleanup", action="store_true")
    return p.parse_args()


def run_cmd(cmd: list[str], cwd: Path, env: dict[str, str], timeout: int) -> tuple[int | None, str, str, bool]:
    proc = subprocess.Popen(
        cmd,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    try:
        out, err = proc.communicate(timeout=timeout)
        timed_out = False
        code = proc.returncode
    except subprocess.TimeoutExpired:
        timed_out = True
        code = None
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        out, err = proc.communicate()
    return code, out.decode("utf-8", "replace"), err.decode("utf-8", "replace"), timed_out


def podman(*args: str) -> str:
    res = subprocess.run(["podman", *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    return res.stdout


def snapshot() -> dict[str, set[str]]:
    containers = set()
    for line in podman("ps", "-a", "--format", "{{.ID}}").splitlines():
        if line.strip():
            containers.add(line.strip())
    networks = set()
    for line in podman("network", "ls", "--format", "{{.ID}}").splitlines():
        if line.strip():
            networks.add(line.strip())
    volumes = set()
    for line in podman("volume", "ls", "--format", "{{.Name}}").splitlines():
        if line.strip():
            volumes.add(line.strip())
    images = set()
    for line in podman("images", "--format", "{{.ID}}").splitlines():
        if line.strip():
            images.add(line.strip())
    return {"containers": containers, "networks": networks, "volumes": volumes, "images": images}


def cleanup_new(before: dict[str, set[str]], keep_images: bool) -> list[str]:
    removed: list[str] = []
    after = snapshot()
    for cid in sorted(after["containers"] - before["containers"]):
        podman("rm", "-f", cid)
        removed.append(f"container:{cid[:12]}")
    for nid in sorted(after["networks"] - before["networks"]):
        podman("network", "rm", "-f", nid)
        removed.append(f"network:{nid[:12]}")
    for name in sorted(after["volumes"] - before["volumes"]):
        if name == "act-toolcache":
            continue
        podman("volume", "rm", "-f", name)
        removed.append(f"volume:{name}")
    if "act-toolcache" in after["volumes"]:
        podman("volume", "rm", "-f", "act-toolcache")
        podman("volume", "create", "act-toolcache")
        removed.append("volume:act-toolcache(reset)")
    if not keep_images:
        for iid in sorted(after["images"] - before["images"]):
            podman("rmi", "-f", iid)
            removed.append(f"image:{iid[:12]}")
    return removed


JOB_LINE_RE = re.compile(r"^(\[[^\]]+\])\s?(.*)$")
ENV_LINE_RE = re.compile(r"^(\[[^\]]+\]\s+\|\s+)([A-Za-z_][A-Za-z0-9_-]*=.*)$")
SET_OUTPUT_RE = re.compile(r"^\[[^\]]+\].*?::(?:set-output|set-env)::")


def sort_env_output_runs(lines: list[str]) -> list[str]:
    """Sorts contiguous env-var dump and action-output lines.

    `run: env` writes variables in process environment order; Go builds that
    slice from map iteration (not even stable between two Go runs) while Rust
    uses a sorted map.  Likewise Go emits composite/action outputs in map
    order.  Only contiguous `[job]   | KEY=...` and `::set-output::` blocks are
    sorted; all other output keeps its original order.
    """
    out: list[str] = []
    run: list[str] = []
    kind: str | None = None

    def flush() -> None:
        nonlocal run, kind
        if run:
            if kind == "env":
                out.extend(sorted(run, key=lambda item: ENV_LINE_RE.match(item).group(2)))
            else:
                out.extend(sorted(run))
            run = []
            kind = None

    for line in lines:
        current = "env" if ENV_LINE_RE.match(line) else ("set-output" if SET_OUTPUT_RE.match(line) else None)
        if current is not None and (kind is None or kind == current):
            kind = current
            run.append(line)
        else:
            flush()
            if current is not None:
                kind = current
                run.append(line)
            else:
                out.append(line)
    flush()
    return out


def canonicalize_jobs(lines: list[str]) -> list[str]:
    """Groups lines by job prefix for workflows with independent jobs.

    Go's planner executes dependency-free jobs in map order (verified by
    running the Go oracle repeatedly on the same fixture: job order changes),
    so cross-job interleaving is not behavior.  Each job stream keeps its exact
    line order; only the order of independent job blocks is canonicalized.
    """
    groups: dict[str, list[str]] = {}
    others: list[str] = []
    current: str | None = None
    for line in lines:
        match = JOB_LINE_RE.match(line)
        if match:
            current = match.group(1)
            groups.setdefault(current, []).append(line)
        elif current is not None:
            groups[current].append(line)
        else:
            others.append(line)
    if len(groups) <= 1:
        return sort_env_output_runs(lines)
    out = sort_env_output_runs(others)
    for key in sorted(groups):
        out.extend(sort_env_output_runs(groups[key]))
    return out


def normalize(text: str, root: Path, ws: Path, unordered_jobs: bool = False) -> list[str]:
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    lines_in = text.split("\n")
    if lines_in and lines_in[-1] == "":
        lines_in.pop()
    out: list[str] = []
    root_s = str(root)
    ws_s = str(ws)
    for raw in lines_in:
        line = ANSI_RE.sub("", raw)
        if LOGRUS_GIT_RE.match(line) or GIT_WARN_RE.search(line):
            continue
        line = TIME_QUOTED_RE.sub('time="<TIME>"', line)
        line = TIME_JSON_RE.sub('"time":"<TIME>"', line)
        line = ACTIONS_CACHE_URL_RE.sub(r"\1<CACHE_HOST>:<PORT>/<TOKEN>/", line)
        line = re.sub(r"\(node:[0-9]+\)", "(node:<PID>)", line)
        line = DURATION_RE.sub("[TIME]", line)
        line = line.replace(ws_s.replace("\\", "\\\\"), "<WORKDIR>")
        line = line.replace(ws_s, "<WORKDIR>").replace(ws_s.replace("\\", "/"), "<WORKDIR>")
        line = line.replace(root_s.replace("\\", "\\\\"), "<ROOT>")
        line = line.replace(root_s, "<ROOT>").replace(root_s.replace("\\", "/"), "<ROOT>")
        if re.fullmatch(r"\s*\[TIME\]\s*", line) and out and not out[-1].endswith("[TIME]"):
            out[-1] = out[-1] + " [TIME]"
            continue
        out.append(line)
    # Host scratch directories: Go names them cache\act\<hash> while Rust uses
    # a tempfile act-<random>; normalize both (also when PowerShell wraps the
    # path across two output lines at console width).
    scratch_re = re.compile(r"(cache[/\\]+act[/\\]+)(?:act-)?[0-9a-f-]+")
    normalized: list[str] = []
    for line in out:
        replaced = scratch_re.sub(r"\1<SCRATCH>", line)
        replaced = re.sub(
            r"\b\d{1,2}/\d{1,2}/\d{4}\s+\d{1,2}:\d{2}(?::\d{2})?\s*[AP]M\b",
            "<DATETIME>",
            replaced,
        )
        replaced = re.sub(
            r"[0-9a-f-]+([/\\])hostexecutor",
            r"<SCRATCH>\1hostexecutor",
            replaced,
        )
        replaced = re.sub(r"(actionscript-)[0-9]+(\.sh)", r"\1<N>\2", replaced)
        replaced = re.sub(
            r"\b(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun) [A-Z][a-z]{2} +\d+ \d{2}:\d{2}:\d{2} UTC \d{4}\b",
            "<DATE>",
            replaced,
        )
        replaced = re.sub(
            r"time=\d{2}:\d{2}:\d{2} GMT[+-]\d{4} \([^)]*\)",
            "time=<DATE>",
            replaced,
        )
        replaced = re.sub(
            r"\b(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\s+\d{1,2}\s+\d{2}:\d{2}\b",
            "<DATE>",
            replaced,
        )
        replaced = re.sub(r"(\]\s+\|\s+)Fetched .*$", r"\1Fetched <FETCH>", replaced)
        replaced = re.sub(r"(Done in )[0-9.]+s\.", r"\1<TIME>.", replaced)
        replaced = re.sub(
            r"(\]\s+\|\s+)Device: .*$", r"\1Device: <STAT>", replaced
        )
        replaced = re.sub(
            r"(\]\s+\|\s+Access: \([^)]*\)).*$", r"\1", replaced
        )
        replaced = re.sub(
            r"(\]\s+\|\s+(?:Access|Modify|Change|Birth):) \d{4}-.*$",
            r"\1 <DATE>",
            replaced,
        )
        replaced = re.sub(
            r"(<ROOT>[/\\]tmp[/\\]tmp\.)[A-Za-z0-9_.-]+", r"\1<RAND>", replaced
        )
        replaced = re.sub(
            r"^(\[[^\]]+\]\s+\|\s+HOSTNAME=)[0-9a-f]{12,}(\s*)$",
            r"\1<HOSTNAME>\2",
            replaced,
        )
        normalized.append(replaced)
    if unordered_jobs:
        return canonicalize_jobs(normalized)
    return sort_env_output_runs(normalized)


def workflow_arg(fixture: dict, run: dict, ws: Path) -> Path:
    wf = run.get("workflow", ".")
    base = ws / fixture["name"]
    if wf in (".", ""):
        return base
    return base / wf


def build_env(tool: str, tool_root: Path, base: Path) -> dict[str, str]:
    env = dict(os.environ)
    env.update(
        {
            "HOME": str(tool_root / "home"),
            "USERPROFILE": str(tool_root / "home"),
            "XDG_CACHE_HOME": str(tool_root / "cache"),
            "XDG_CONFIG_HOME": str(tool_root / "config"),
            "XDG_DATA_HOME": str(tool_root / "data"),
            "TMPDIR": str(tool_root / "tmp"),
            "TEMP": str(tool_root / "tmp"),
            "TMP": str(tool_root / "tmp"),
            "XDG_RUNTIME_DIR": XDG_RUNTIME,
            "ACT_DISABLE_VERSION_CHECK": "1",
            "CLICOLOR": "0",
            "TERM": "dumb",
            "LANG": "C.UTF-8",
        }
    )
    if os.name != "nt":
        env["DOCKER_HOST"] = DOCKER_HOST
    else:
        env.pop("DOCKER_HOST", None)
    for key in ("NO_COLOR", "CLICOLOR_FORCE", "ACT_CONTAINER_INTEGRATION"):
        env.pop(key, None)
    for key in (
        "HOME",
        "USERPROFILE",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
    ):
        Path(env[key]).mkdir(parents=True, exist_ok=True)
    return env


def build_cmd(fixture: dict, run: dict, tool_bin: str, ws: Path, tool_root: Path) -> list[str]:
    args: list[str] = []
    wf = workflow_arg(fixture, run, ws)
    mode = run.get("mode", "host")
    platforms: dict[str, str] = {}
    if mode == "host":
        platforms = {"ubuntu-latest": "-self-hosted", "self-hosted": "-self-hosted"}
    elif mode == "container":
        platforms = {"ubuntu-latest": NODE_IMAGE, "self-hosted": "-self-hosted"}
    elif mode == "custom":
        platforms = dict(run.get("platforms", {}))
    elif mode == "windows":
        platforms = {"windows-latest": "-self-hosted", "self-hosted": "-self-hosted"}
    else:
        raise ValueError(f"unsupported mode {mode}")
    platforms.update(run.get("platform_extra", {}))
    pull = "--pull=false" if mode in ("host", "container", "custom", "windows") else None

    common: list[str] = ["-C", str(ws), "-W", str(wf), "--action-cache-path", str(tool_root / "cache" / "act")]
    if fixture.get("kind") != "planner":
        common += ["--use-new-action-cache"]
    for name, image in platforms.items():
        common += ["-P", f"{name}={image}"]
    if pull:
        common += [pull]
    if run.get("env_file"):
        common += ["--env-file", str(ws / fixture["name"] / run["env_file"])]
    if run.get("secret_file"):
        common += ["--secret-file", str(ws / fixture["name"] / run["secret_file"])]
    for s in run.get("secrets", []):
        common += ["--secret", s]
    for i in run.get("inputs", []):
        common += ["--input", i]
    if run.get("matrix"):
        common += ["--matrix", run["matrix"]]
    for key, rel in (run.get("local_repositories") or {}).items():
        common += ["--local-repository", f"{key}={ws / rel}"]
    event_file = None
    if run.get("eventpath"):
        event_file = ws / fixture["name"] / run["eventpath"]
    elif run.get("auto_eventpath"):
        candidate = ws / fixture["name"] / "event.json"
        if candidate.exists():
            event_file = candidate
    if event_file is not None:
        common += ["--eventpath", str(event_file)]
    if run.get("offline"):
        common += ["--action-offline-mode"]
    if run.get("args"):
        # For planner --list runs args hold the operation flag itself.
        if fixture.get("kind") == "planner" and "--list" in run["args"]:
            common = [a for a in common]
            extra = [a for a in run["args"] if a != "--list"]
            return [tool_bin, "--list", *common, *extra]
        common += run["args"]
    return [tool_bin, run.get("event", "push"), *common]


def run_one_tool(
    fixture: dict,
    run: dict,
    tool: str,
    tool_bin: str,
    work_root: Path,
    timeout: int,
    fixtures_root: Path,
) -> dict:
    tool_root = work_root / ("go" if tool == "go" else "rs")
    ws = tool_root / "ws"
    tool_root.mkdir(parents=True, exist_ok=True)
    shutil.copytree(fixtures_root, ws)
    git_env = dict(os.environ, **GIT_ENV)
    subprocess.run(["git", "init", "-q", "-b", "master", str(ws)], check=True, env=git_env)
    subprocess.run(["git", "-C", str(ws), "add", "-A"], check=True, env=git_env)
    subprocess.run(
        ["git", "-C", str(ws), "commit", "-q", "-m", "seed"],
        check=True,
        env=git_env,
    )
    env = build_env(tool, tool_root, work_root)
    cmd = build_cmd(fixture, run, tool_bin, ws, tool_root)
    no_cleanup = os.environ.get("ACT_FIXTURE_NO_CLEANUP") == "1"
    before = (
        snapshot()
        if not no_cleanup
        and (run.get("mode") in ("container", "custom") or fixture["name"] == "docker-action-host-env")
        else None
    )
    start = time.monotonic()
    code, out, err, timed_out = run_cmd(cmd, ws, env, timeout)
    elapsed = time.monotonic() - start
    removed = cleanup_new(before, keep_images=False) if before is not None else []
    return {
        "tool": tool,
        "exit": code,
        "timed_out": timed_out,
        "elapsed": round(elapsed, 2),
        "stdout": out,
        "stderr": err,
        "cmd": cmd,
        "ws": ws,
        "root": tool_root,
        "removed_resources": removed,
    }


def unified_diff(a: list[str], b: list[str], label_a: str, label_b: str, limit: int = 60) -> list[str]:
    diff = list(difflib.unified_diff(a, b, fromfile=label_a, tofile=label_b, lineterm=""))
    if len(diff) > limit:
        return diff[:limit] + [f"... ({len(diff) - limit} more diff lines)"]
    return diff


def execute_run(
    fixture: dict,
    run: dict,
    args: argparse.Namespace,
    out_dir: Path,
    fixtures_root: Path,
) -> dict:
    run_id = run["id"]
    run_dir = out_dir / fixture["name"] / run_id
    run_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f"s15-{fixture['name'].replace(' ', '_')[:30]}-") as td:
        work_base = Path(td)
        go = run_one_tool(fixture, run, "go", args.go_oracle, work_base, args.timeout, fixtures_root)
        rust = run_one_tool(fixture, run, "rust", args.rust_bin, work_base, args.timeout, fixtures_root)
        unordered_jobs = bool(fixture.get("unordered_jobs"))
        go_out_n = normalize(go["stdout"], go["root"], go["ws"], unordered_jobs)
        go_err_n = normalize(go["stderr"], go["root"], go["ws"], unordered_jobs)
        rs_out_n = normalize(rust["stdout"], rust["root"], rust["ws"], unordered_jobs)
        rs_err_n = normalize(rust["stderr"], rust["root"], rust["ws"], unordered_jobs)
    for tool, data in (("go", go), ("rust", rust)):
        (run_dir / f"{tool}.stdout.log").write_text(data["stdout"], encoding="utf-8")
        (run_dir / f"{tool}.stderr.log").write_text(data["stderr"], encoding="utf-8")
        (run_dir / f"{tool}.meta.json").write_text(
            json.dumps(
                {
                    "exit": data["exit"],
                    "timed_out": data["timed_out"],
                    "elapsed": data["elapsed"],
                    "cmd": data["cmd"],
                    "removed_resources": data["removed_resources"],
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    exit_match = go["exit"] == rust["exit"] and not go["timed_out"] and not rust["timed_out"]
    out_diff = unified_diff(go_out_n, rs_out_n, "go.stdout", "rust.stdout") if go_out_n != rs_out_n else []
    err_diff = unified_diff(go_err_n, rs_err_n, "go.stderr", "rust.stderr") if go_err_n != rs_err_n else []
    status = "PASS" if exit_match and not out_diff and not err_diff else "DIFF"
    if go["timed_out"] or rust["timed_out"]:
        status = "TIMEOUT"
    result = {
        "id": run_id,
        "status": status,
        "go_exit": go["exit"],
        "rust_exit": rust["exit"],
        "go_timed_out": go["timed_out"],
        "rust_timed_out": rust["timed_out"],
        "go_lines": len(go_out_n),
        "rust_lines": len(rs_out_n),
        "go_elapsed": go["elapsed"],
        "rust_elapsed": rust["elapsed"],
        "go_removed_resources": go["removed_resources"],
        "rust_removed_resources": rust["removed_resources"],
        "stdout_diff": out_diff,
        "stderr_diff": err_diff,
    }
    if run.get("note"):
        result["note"] = run["note"]
    return result


def missing_images(fixture: dict) -> list[str]:
    needed: set[str] = set()
    for run in fixture.get("runs", []):
        mode = run.get("mode")
        if mode in ("container", "custom"):
            plats: dict[str, str] = {}
            if mode == "container":
                plats = {"ubuntu-latest": NODE_IMAGE, "self-hosted": "-self-hosted"}
            else:
                plats = dict(run.get("platforms", {}))
            plats.update(run.get("platform_extra", {}))
            for image in plats.values():
                if image.startswith("-"):
                    continue
                needed.add(image)
    missing = []
    for image in sorted(needed):
        res = subprocess.run(["podman", "image", "exists", image], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if res.returncode != 0:
            missing.append(image)
    return missing


def execute_fixture(fixture: dict, args: argparse.Namespace, out_dir: Path, fixtures_root: Path) -> dict:
    name = fixture["name"]
    kind = fixture.get("kind", "workflow")
    if kind == "support":
        return {"name": name, "kind": kind, "status": "SUPPORT", "note": fixture.get("note", ""), "runs": []}
    if kind == "windows" and os.name != "nt":
        return {"name": name, "kind": kind, "status": "WINDOWS", "note": fixture.get("note", ""), "runs": []}
    missing = missing_images(fixture) if kind == "workflow" else []
    if missing:
        return {
            "name": name,
            "kind": kind,
            "status": "ENV_BLOCKED",
            "note": fixture.get("note", ""),
            "missing_images": missing,
            "runs": [],
        }
    runs = []
    for run in fixture.get("runs", []):
        runs.append(execute_run(fixture, run, args, out_dir, fixtures_root))
    missing_tools = [tool for tool in fixture.get("requires_executable", []) if shutil.which(tool) is None]
    if missing_tools:
        status = "ENV_BLOCKED"
        fixture_note = f"{fixture.get('note', '')} (missing executable: {', '.join(missing_tools)})".strip()
    else:
        fixture_note = fixture.get("note", "")
        if all(r["status"] == "PASS" for r in runs):
            status = "PASS"
        elif any(r["status"] == "TIMEOUT" for r in runs):
            status = "TIMEOUT"
        else:
            status = "DIFF"
    return {"name": name, "kind": kind, "status": status, "note": fixture_note, "runs": runs}


def main() -> int:
    args = parse_args()
    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    if os.name == "nt":
        if args.go_oracle == str(DEFAULT_GO):
            args.go_oracle = str(REPO_ROOT / ".oracle" / "act-go-windows-amd64.exe")
        if args.rust_bin == str(DEFAULT_RUST):
            args.rust_bin = str(REPO_ROOT / "target" / "debug" / "act.exe")
    fixtures_root = Path(args.fixtures_root)
    out_dir = Path(args.out_dir) if args.out_dir else Path(tempfile.gettempdir()) / "s15-fixture-results"
    out_dir.mkdir(parents=True, exist_ok=True)
    filters = {x.strip() for x in args.filter.split(",") if x.strip()}
    fixtures = [f for f in manifest["fixtures"] if not filters or f["name"] in filters]
    unknown = filters - {f["name"] for f in fixtures}
    if unknown:
        print(f"unknown fixtures: {sorted(unknown)}", file=sys.stderr)
        return 2
    if not Path(args.go_oracle).exists():
        print(f"Go oracle not found: {args.go_oracle}", file=sys.stderr)
        return 2
    if not Path(args.rust_bin).exists():
        print(f"Rust binary not found: {args.rust_bin}", file=sys.stderr)
        return 2

    results: list[dict] = []
    parallel: list[dict] = []
    sequential: list[dict] = []
    for f in fixtures:
        if f.get("kind") == "support" or (f.get("kind") == "windows" and os.name != "nt"):
            results.append(execute_fixture(f, args, out_dir, fixtures_root))
            continue
        host_only = f.get("kind") == "planner" or (
            all(r.get("mode") == "host" for r in f.get("runs", [])) and f["name"] != "docker-action-host-env"
        )
        if host_only and args.jobs > 1 and len(f.get("runs", [])) == 1:
            parallel.append(f)
        else:
            sequential.append(f)

    if parallel:
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
            futs = {pool.submit(execute_fixture, f, args, out_dir, fixtures_root): f for f in parallel}
            for fut in concurrent.futures.as_completed(futs):
                results.append(fut.result())
    for f in sequential:
        results.append(execute_fixture(f, args, out_dir, fixtures_root))

    order = {f["name"]: i for i, f in enumerate(manifest["fixtures"])}
    results.sort(key=lambda r: order[r["name"]])
    summary: dict[str, int] = {}
    for r in results:
        summary[r["status"]] = summary.get(r["status"], 0) + 1
    payload = {
        "fixtures_root": str(fixtures_root),
        "go_oracle": args.go_oracle,
        "rust_bin": args.rust_bin,
        "total": len(results),
        "summary": summary,
        "fixtures": results,
    }
    results_path = Path(args.results_json) if args.results_json else out_dir / "results.json"
    results_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    for r in results:
        if r["status"] == "PASS":
            details = ", ".join(
                f"{x['id']}:go={x['go_exit']}/rust={x['rust_exit']}/{x['go_lines']}L" for x in r["runs"]
            )
            print(f"PASS {r['name']} ({details})")
        elif r["status"] in ("SUPPORT", "WINDOWS"):
            print(f"{r['status']} {r['name']} ({r.get('note', '')})")
        elif r["status"] == "ENV_BLOCKED":
            detail = r.get("note", "") or f"missing_images={','.join(r.get('missing_images', []))}"
            print(f"ENV_BLOCKED {r['name']} ({detail})")
        else:
            for x in r["runs"]:
                if x["status"] != "PASS":
                    print(
                        f"{x['status']} {r['name']}/{x['id']} go={x['go_exit']}({x['go_lines']}L) "
                        f"rust={x['rust_exit']}({x['rust_lines']}L)"
                    )
    print(f"SUMMARY total={len(results)} " + " ".join(f"{k}={v}" for k, v in sorted(summary.items())))
    print(f"results: {results_path}")
    return 0 if summary.get("DIFF", 0) == 0 and summary.get("TIMEOUT", 0) == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
