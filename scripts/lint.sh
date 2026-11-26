#!/usr/bin/env bash
# The repository's single lint gate: rustfmt + clippy for miraset-chain and the
# vendored lib/hotstuff_rs. Any warning fails. Run before every commit.
# Lint levels for the vendored crate live in lib/hotstuff_rs/Cargo.toml
# ([lints], MIRASET_PATCHES.md #6); do not add -A flags here.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOTSTUFF="$ROOT/lib/hotstuff_rs/Cargo.toml"

step() { printf '\n==> %s\n' "$*"; }

step "rustfmt (miraset-chain)"
cargo fmt --manifest-path "$ROOT/Cargo.toml" --check

step "rustfmt (lib/hotstuff_rs)"
cargo fmt --manifest-path "$HOTSTUFF" --check

step "clippy (miraset-chain)"
cargo clippy --manifest-path "$ROOT/Cargo.toml" --all-targets -- -D warnings

step "clippy (lib/hotstuff_rs)"
cargo clippy --manifest-path "$HOTSTUFF" --all-targets -- -D warnings

printf '\nlint: OK\n'
