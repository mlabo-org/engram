#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd -P)"
TMP_BASE="$(cd "${TMPDIR:-/tmp}" && pwd -P)"
TARGET_DIR="${TMP_BASE}/engram-cargo-target"

cleanup() {
  if [ -d "${TARGET_DIR}" ]; then
    cargo clean --manifest-path "${ROOT_DIR}/Cargo.toml" --target-dir "${TARGET_DIR}" >/dev/null 2>&1 || true
    rm -rf "${TARGET_DIR}" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" --target-dir "${TARGET_DIR}"

mkdir -p "${ROOT_DIR}/bin"
BUILT="${TARGET_DIR}/release/engram"
STAGED="${ROOT_DIR}/bin/.engram.tmp.$$"
cp "${BUILT}" "${STAGED}"
chmod 755 "${STAGED}"

# Optional macOS code signing via environment variable (never hardcode a personal certificate name)
if [ "$(uname -s)" = "Darwin" ] && [ -n "${ENGRAM_SIGN_IDENTITY:-}" ]; then
  codesign --force --sign "${ENGRAM_SIGN_IDENTITY}" --identifier "dev.engram.cli" "${STAGED}"
  codesign --verify --strict "${STAGED}"
fi

mv -f "${STAGED}" "${ROOT_DIR}/bin/engram"
echo "Built ${ROOT_DIR}/bin/engram"
