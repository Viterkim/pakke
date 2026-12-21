#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

if [[ $# != 1 || ! $1 =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
    printf 'Usage: %s 0.0.1\n' "$0" >&2
    exit 1
fi

version=$1
sed -i -E "s/^version = \"[^\"]+\"$/version = \"$version\"/" Cargo.toml
sed -i -E "s/^(pakke-macros = \{ version = \"=)[^\"]+/\1$version/" Cargo.toml
sed -i -E \
    -e "s/^(pakke = \")[^\"]+/\1$version/" \
    -e "s/^(pakke = \{ version = \")[^\"]+/\1$version/" \
    README.md

cargo update --offline -p pakke -p pakke-macros
cargo update --offline --manifest-path extras/Cargo.toml -p pakke -p pakke-macros

printf 'pakke + pakke-macros are now %s\n' "$version"
