#!/usr/bin/env -S nix develop --command bash
# Builds one static binary for each Linux architecture.
set -euo pipefail
cd "$(dirname "$0")/.."

targets=("$@")
[ $# -gt 0 ] || targets=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl)
cargo zigbuild --release --locked "${targets[@]/#/--target=}"
cd target && ls -lh "${targets[@]/%//release/cfbsidian}"
