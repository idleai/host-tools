#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if (( $# > 1 )) || [[ $# == 1 && $1 != --native && $1 != --wasm ]]; then
    echo "Usage: scripts/check.sh [--native|--wasm]" >&2
    exit 2
fi
source scripts/released-dependencies.sh
bash scripts/lint.sh "$@"

if [[ ${1:-} != --wasm ]]; then
    cargo build --workspace --locked
fi
if [[ ${1:-} != --native ]]; then
    cargo build --locked --target wasm32-unknown-unknown -p idle-protocol -p idle-history -p idle-history-graph
fi
if [[ ${1:-} != --wasm ]]; then
    npm --prefix packages/history-runtime test
    python3 scripts/check-tunnels.py
    python3 scripts/install-artifacts.py codex-exporter
    node scripts/smoke-collector.mjs
fi
