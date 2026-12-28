#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Finish the build first so the two test processes do not contend for Cargo's
# build lock. Use only the binaries and metadata from this checkout.
metadata=$(mktemp -d)
trap 'rm -rf "$metadata"' EXIT
cargo nextest list --workspace --all-features --locked --list-type binaries-only \
    --message-format json > "$metadata/binaries.json"
cargo metadata --locked --all-features --format-version 1 > "$metadata/cargo.json"

cargo nextest run --binaries-metadata "$metadata/binaries.json" \
    --cargo-metadata "$metadata/cargo.json" --no-fail-fast --test-threads 8 &
tests=$!
status=0
cargo test --workspace --all-features --locked --doc || status=$?
wait "$tests" || status=$?
exit "$status"
