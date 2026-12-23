#!/usr/bin/env bash
set -euo pipefail
REPO=/mnt/c/Users/ZhenYi/Documents/Code/prepare/Action
RS_BIN=/home/act-verify/target-action/workspace/debug/act
BASELINE_BIN=$REPO/.oracle/act-go-linux-amd64
E2E="$(cd "$(dirname "$0")" && pwd)"
WORK=/tmp/s13-e2e-$$
mkdir -p "$WORK"
cleanup() {
  rm -rf "$WORK"
}
trap cleanup EXIT

pick_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}
PORT=$(pick_port)
echo "artifact_port=$PORT"

run_case() {
  local name=$1 bin=$2
  local root="$WORK/$name"
  mkdir -p "$root/.github/workflows" "$root/artifacts" "$root/cache"
  cp "$E2E/workflow.yml" "$root/.github/workflows/s13.yml"
  set +e
  (cd "$root" && "$bin" push -P ubuntu-latest=-self-hosted \
    --artifact-server-path "$root/artifacts" \
    --artifact-server-addr 127.0.0.1 \
    --artifact-server-port "$PORT" \
    --cache-server-path "$root/cache" \
    --cache-server-addr 127.0.0.1 \
    --cache-server-port 0) >"$root/raw.log" 2>&1
  local code=$?
  set -e
  echo "case=$name exit=$code"
  echo "$code" >"$root/exit"
  if [ "$code" -ne 0 ]; then
    tail -30 "$root/raw.log"
    return 1
  fi
  test -f "$root/artifacts/1/art/data.txt.gz__"
  test "$(cat "$root/artifacts/1/art/data.txt.gz__")" = "gzip-artifact"
  test -f "$root/artifacts/1/v4keep/v4keep.zip"
  test "$(cat "$root/artifacts/1/v4keep/v4keep.zip")" = "keep-data"
  test ! -e "$root/artifacts/1/v4art"
  test -f "$root/cache/cache/01/1"
  test "$(cat "$root/cache/cache/01/1")" = "hello cache"
  test -f "$root/cache/metadata.json" || test -f "$root/cache/bolt.db"
  local cache_port
  cache_port=$(grep -o 'KEY env_cache_port=[0-9]*' "$root/raw.log" | tail -1 | cut -d= -f2)
  test -n "$cache_port"
  python3 - "$PORT" "$cache_port" <<'PY'
import socket, sys
for raw in sys.argv[1:]:
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", int(raw)))
    s.close()
print("ports_released=1")
PY
}

run_case rust "$RS_BIN"
run_case baseline "$BASELINE_BIN"

python3 - "$WORK" <<'PY'
import re, sys, pathlib
work = pathlib.Path(sys.argv[1])
ansi = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
def norm_case(path):
    keys = {}
    lines = []
    for raw in path.read_text(errors="replace").splitlines():
        line = ansi.sub("", raw)
        m = re.search(r"KEY ([a-z0-9_]+)=(.*)$", line)
        if m:
            keys[m.group(1)] = m.group(2)
            continue
        if "Start server on http://" in line:
            continue
        if re.match(r'^time=".*" level=', line):
            continue
        if "not located inside a git repository" in line:
            continue
        if "unable to get git ref" in line or "unable to get git revision" in line:
            continue
        line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        line = re.sub(r"\d+(\.\d+)?(ms|s|m)\b", "[TIME]", line)
        lines.append(line)
    # normalize host:port, cache token, signed URL query material
    def norm(s):
        s = re.sub(r"http://127\.0\.0\.1:\d+/[0-9a-f]{32}/", "http://127.0.0.1:PORT/TOKEN/", s)
        s = re.sub(r"sig=[^&\"]+", "sig=SIG", s)
        s = re.sub(r"expires=[^&\"]+", "expires=EXPIRES", s)
        s = re.sub(r"http://127\.0\.0\.1:\d+", "http://127.0.0.1:PORT", s)
        return s
    normalized_lines = [norm(line) for line in lines]
    import json
    def norm_value(v):
        try:
            parsed = json.loads(v)
            v = json.dumps(parsed, separators=(",", ":"), sort_keys=True)
        except Exception:
            pass
        return norm(v)
    normalized_keys = {k: norm_value(v) for k, v in keys.items()}
    normalized_keys.pop("env_cache_port", None)
    return normalized_keys, normalized_lines

rust_keys, rust_lines = norm_case(work / "rust" / "raw.log")
baseline_keys, baseline_lines = norm_case(work / "baseline" / "raw.log")
if rust_keys != baseline_keys:
    print("KEY DIFF")
    for key in sorted(set(rust_keys) | set(baseline_keys)):
        if rust_keys.get(key) != baseline_keys.get(key):
            print(f"  {key}: rust={rust_keys.get(key)!r} baseline={baseline_keys.get(key)!r}")
    sys.exit(1)
print(f"key_lines_compared={len(rust_keys)}")
if rust_lines != baseline_lines:
    print("LOG DIFF")
    import difflib
    for line in list(difflib.unified_diff(baseline_lines, rust_lines, "baseline", "rust", lineterm=""))[:40]:
        print(line)
    sys.exit(1)
print(f"ordered_log_lines_compared={len(rust_lines)}")
for key, value in sorted(rust_keys.items()):
    print(f"{key}={value}")
PY
