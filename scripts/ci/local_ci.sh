#!/usr/bin/env bash
# Reproduce the .github/workflows/ci.yml job commands on Linux/macOS.
#
# GitHub Actions is disabled on this fork by design; this script is the local evidence
# that the commands in ci.yml are the commands that actually run. It executes the same
# commands, one job at a time, prints every exit code and returns non-zero if any step
# failed. It never modifies tracked files.
#
# Prerequisites: Rust 1.95.0 (rust-toolchain.toml) with clippy+rustfmt, Python 3.11+ with
# `pip install --require-hashes -r requirements-ci.txt`, the exact Node.js pin from
# tools.lock.toml [ci] (or NODE_DIR pointing at it), Go 1.27.4 on PATH.
#
# Usage:
#   bash scripts/ci/local_ci.sh               # everything
#   bash scripts/ci/local_ci.sh --skip-rust   # and --skip-web, --skip-engine, --skip-sbom
#   NODE_DIR=/opt/node-v24.23.0 PYTHON=python3.14 GO=/opt/go/bin/go bash scripts/ci/local_ci.sh
#   bash scripts/ci/local_ci.sh --skip-tool-pins   # only when the pinned tools are absent

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

PYTHON="${PYTHON:-python3}"
GO="${GO:-go}"
NODE_DIR="${NODE_DIR:-}"
SCRATCH="${SCRATCH:-$REPO_ROOT/.agent-local/build/local-ci}"
SKIP_RUST=0
SKIP_WEB=0
SKIP_ENGINE=0
SKIP_SBOM=0
SKIP_TOOL_PINS=0

for arg in "$@"; do
  case "$arg" in
    --skip-rust) SKIP_RUST=1 ;;
    --skip-web) SKIP_WEB=1 ;;
    --skip-engine) SKIP_ENGINE=1 ;;
    --skip-sbom) SKIP_SBOM=1 ;;
    --skip-tool-pins) SKIP_TOOL_PINS=1 ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

if [ -n "$NODE_DIR" ]; then
  PATH="$NODE_DIR:$PATH"
  export PATH
fi

mkdir -p "$SCRATCH"
FAILED=0
TOTAL=0

step() {
  local job="$1" name="$2"
  shift 2
  TOTAL=$((TOTAL + 1))
  echo
  echo "=== [$job] $name ==="
  "$@"
  local code=$?
  if [ "$code" -ne 0 ]; then
    echo "FAILED ($code)"
    FAILED=$((FAILED + 1))
  else
    echo "ok"
  fi
}

pin_check() {
  local job="$1" tool="$2"
  if [ "$SKIP_TOOL_PINS" -eq 1 ]; then
    echo
    echo "=== [$job] check_tool_pins.py --tool $tool ==="
    echo "skipped (--skip-tool-pins)"
    return
  fi
  step "$job" "check_tool_pins.py --tool $tool" \
    "$PYTHON" scripts/ci/check_tool_pins.py --tool "$tool"
}

pin_check policy python
step policy "validate_workflows.py" "$PYTHON" scripts/ci/validate_workflows.py
step policy "verify_action_pins.py --workflows-only" \
  "$PYTHON" scripts/ci/verify_action_pins.py --workflows-only
step policy "unittest discover -s scripts/ci/tests" \
  "$PYTHON" -m unittest discover -s scripts/ci/tests

if [ "$SKIP_RUST" -eq 0 ]; then
  pin_check rust rust
  step rust "cargo fmt --all --check" cargo fmt --all --check
  step rust "cargo clippy --workspace --all-targets -- -D warnings" \
    cargo clippy --workspace --all-targets -- -D warnings
  step rust "cargo test --workspace" cargo test --workspace
fi

step docs "check_upstream_docs.py" "$PYTHON" scripts/analysis/check_upstream_docs.py
step contract "verify_vendored.py" "$PYTHON" contracts/issue-task/verify_vendored.py
step contract "verify_contract.py" "$PYTHON" contracts/issue-task/v1/verify_contract.py
step upstream-sync "unittest discover" \
  "$PYTHON" -m unittest discover -s tools/upstream-sync/tests

if [ "$SKIP_WEB" -eq 0 ]; then
  pin_check web node
  pushd apps/web >/dev/null || exit 1
  step web "npm ci" npm ci --no-audit --no-fund
  step web "npm run typecheck" npm run typecheck
  step web "npm test" npm test
  step web "npm run build" npm run build
  popd >/dev/null || exit 1
fi

if [ "$SKIP_ENGINE" -eq 0 ]; then
  if ! command -v "$GO" >/dev/null 2>&1; then
    echo "go not found on PATH; skipping the engine job (use --skip-engine to silence)" >&2
  else
    WORK="$SCRATCH/engine-work"
    BINARY="$SCRATCH/engine/go2rtc"
    PROVENANCE="$SCRATCH/engine/provenance.json"
    TARGET="${ENGINE_TARGET:-linux/amd64}"
    # The pin check resolves `go` through PATH, so expose an explicit GO=... first.
    case "$GO" in
      */*)
        GO_DIR="$(dirname "$GO")"
        case ":$PATH:" in
          *":$GO_DIR:"*) ;;
          *) PATH="$GO_DIR:$PATH"; export PATH ;;
        esac
        ;;
    esac
    pin_check go-engine go
    BUILD_ARGS=(scripts/engine/build_engine.py --target "$TARGET" \
      --work "$WORK" --output "$BINARY" --provenance "$PROVENANCE" --go "$GO")
    # Local networks that cannot reach github.com may point ENGINE_CLONE at an existing
    # clone containing the pinned commit; CI always clones fresh.
    if [ -n "${ENGINE_CLONE:-}" ]; then
      BUILD_ARGS+=(--clone "$ENGINE_CLONE")
    fi
    step go-engine "build_engine.py ($TARGET)" "$PYTHON" "${BUILD_ARGS[@]}"
    if [ ! -f "$BINARY" ]; then
      echo "engine binary was not produced (see build step); skipping dependent steps" >&2
    else
      step go-engine "engine_smoke.py" "$PYTHON" scripts/ci/engine_smoke.py --binary "$BINARY"
      ARTIFACT="$SCRATCH/engine-artifact"
      mkdir -p "$ARTIFACT"
      cp "$BINARY" "$ARTIFACT/go2rtc"
      cp "$PROVENANCE" "$ARTIFACT/provenance.json"
      step go-engine "build_manifest.py" "$PYTHON" scripts/ci/build_manifest.py --root "$ARTIFACT"
      step go-engine "verify_artifact.py" "$PYTHON" scripts/ci/verify_artifact.py --root "$ARTIFACT"
      if [ "$SKIP_SBOM" -eq 0 ] && [ -f "$WORK/source/go.sum" ]; then
        OUT="$SCRATCH/sbom/camdeck-fork.cdx.json"
        step sbom "generate_sbom.py" \
          "$PYTHON" scripts/ci/generate_sbom.py --output "$OUT" \
          --commit "$(git rev-parse HEAD)" --go-sum "$WORK/source/go.sum" \
          --source-date-epoch "$(git log -1 --format=%ct)"
        step sbom "generate_sbom.py --verify" "$PYTHON" scripts/ci/generate_sbom.py --verify "$OUT"
      fi
    fi
  fi
fi

echo
echo "================ summary ================"
echo "$TOTAL step(s) run, $FAILED failed"
[ "$FAILED" -eq 0 ]
