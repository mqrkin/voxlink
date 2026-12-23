#!/usr/bin/env bash
set -euo pipefail

ALLOW_DIRTY=0
SKIP_RELEASE_BUILD=0

usage() {
  cat <<'EOF'
Usage: scripts/release-check.sh [--allow-dirty] [--skip-release-build]

Pre-public release gate for VoxLink:
  1. Verify clean git working tree (unless --allow-dirty)
  2. Scan public repo files for secret tokens and non-generic /home/<user>/ paths
  3. Run cargo fmt --check and dual-feature cargo clippy --all-targets -- -D warnings
  4. Run full headless cargo test suite plus --no-default-features parakeet_model_tests
  5. Validate systemd/voxlink.service with systemd-analyze (if available)
  6. Build release binary (--locked), print byte size, and ensure no libGLX.so or external libonnxruntime.so linkage (unless --skip-release-build)
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --allow-dirty)
      ALLOW_DIRTY=1
      shift
      ;;
    --skip-release-build)
      SKIP_RELEASE_BUILD=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

SCAN_PATHS=(src tests scripts systemd .github README.md Cargo.toml CHANGELOG.md)

echo "==> [1/6] Git working tree check"
if [ "$ALLOW_DIRTY" -eq 0 ]; then
  dirty="$(git status --porcelain)"
  if [ -n "$dirty" ]; then
    echo "ERROR: working tree is dirty (commit/clean changes or pass --allow-dirty):" >&2
    printf '%s\n' "$dirty" >&2
    exit 1
  fi
  echo "OK: clean working tree"
else
  echo "SKIP: --allow-dirty set"
fi

echo "==> [2/6] Public-safe secret & developer-path scan"
bad_secrets="$(rg -n --glob '!scripts/release-check.sh' \
  'gsk_[A-Za-z0-9]{20,}|sk-proj-[A-Za-z0-9_-]{20,}|sk-live-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{20,}|BEGIN (RSA|OPENSSH|EC) PRIVATE KEY' \
  "${SCAN_PATHS[@]}" || true)"
if [ -n "$bad_secrets" ]; then
  echo "ERROR: potential secret detected in repository files:" >&2
  printf '%s\n' "$bad_secrets" >&2
  exit 1
fi

bad_home="$((rg -n --glob '!scripts/release-check.sh' \
  '/home/[a-zA-Z0-9._-]+/' \
  "${SCAN_PATHS[@]}" || true) | grep -Ev '/home/(dev|user)/' || true)"
if [ -n "$bad_home" ]; then
  echo "ERROR: non-generic /home/<user>/ path detected in repository files:" >&2
  printf '%s\n' "$bad_home" >&2
  exit 1
fi
echo "OK: zero secrets or non-generic /home/<user>/ paths"

echo "==> [3/6] Format & Clippy checks"
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --no-default-features --all-targets -- -D warnings

echo "==> [4/6] Headless test suite"
WAYLAND_DISPLAY= DISPLAY= VOXLINK_NO_NOTIFY=1 VOXLINK_NO_HOTKEY=1 \
  timeout -k 5 180 cargo test
WAYLAND_DISPLAY= DISPLAY= VOXLINK_NO_NOTIFY=1 VOXLINK_NO_HOTKEY=1 \
  timeout -k 5 90 cargo test --no-default-features --test parakeet_model_tests

echo "==> [5/6] Systemd user unit verification"
if command -v systemd-analyze >/dev/null 2>&1; then
  systemd-analyze --user verify systemd/voxlink.service
  echo "OK: systemd/voxlink.service verified"
else
  echo "SKIP: systemd-analyze not installed"
fi

echo "==> [6/6] Release binary & dynamic-lib audit"
if [ "$SKIP_RELEASE_BUILD" -eq 0 ]; then
  cargo build --release --locked
  target_dir="${CARGO_TARGET_DIR:-target}"
  bin_path="${target_dir}/release/voxlink"
  if [ ! -x "$bin_path" ]; then
    echo "ERROR: expected release binary at $bin_path" >&2
    exit 1
  fi
  bin_bytes="$(stat -c '%s' "$bin_path")"
  echo "Release binary: $bin_path ($bin_bytes bytes)"
  ldd_out="$(ldd "$bin_path")"
  if printf '%s\n' "$ldd_out" | grep -q 'libGLX\.so'; then
    echo "ERROR: release binary must not link against libGLX.so:" >&2
    printf '%s\n' "$ldd_out" | grep 'libGLX\.so' >&2
    exit 1
  fi
  echo "OK: zero libGLX.so linkage"
  if printf '%s\n' "$ldd_out" | grep -q 'libonnxruntime\.so'; then
    echo "ERROR: release binary must not dynamically link against libonnxruntime.so:" >&2
    printf '%s\n' "$ldd_out" | grep 'libonnxruntime\.so' >&2
    exit 1
  fi
  echo "OK: zero external libonnxruntime.so linkage"
else
  echo "SKIP: --skip-release-build set"
fi

echo "PASS: all release checks succeeded"
