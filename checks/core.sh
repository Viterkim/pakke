#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

cargo fmt --all --check
cargo fmt --manifest-path extras/Cargo.toml --check

cargo test --workspace --all-features
cargo test -p pakke

# usize is 32 bit in a browser
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node $PWD/checks/wasm.mjs" \
    cargo test -p pakke --all-features --target wasm32-unknown-unknown --test data --test format

cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo clippy -p pakke --lib --no-default-features --features macros -- -D warnings
cargo clippy -p pakke --lib --all-features --target wasm32-unknown-unknown -- -D warnings
for target in thumbv6m-none-eabi thumbv7em-none-eabihf; do
    cargo check -p pakke --no-default-features --features macros --target "$target"
done

RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
