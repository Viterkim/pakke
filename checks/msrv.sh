#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

export RUSTUP_TOOLCHAIN=1.95.0

cargo check --workspace --all-features --all-targets
cargo check -p pakke --no-default-features
