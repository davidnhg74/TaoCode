#!/bin/sh
# Single-number CI gate: prints the count of passing unit tests, nothing else.
#
# Fails (nonzero) if the suite fails or if no test-result line was produced at
# all, so a build that silently ran nothing cannot read as success.
#
# Deliberately `--lib` only: the integration tests in tests/live.rs need a
# Chutes API key and network, so they are not a stable scalar.
set -e
cargo test --lib --quiet 2>&1 \
  | awk '/^test result:/ {n += $4; found = 1} END {if (!found) exit 1; print n}'
