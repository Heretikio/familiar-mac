#!/bin/zsh
# Everything an agent runs before committing: formatting, clippy, the tests,
# the script tests, the lints, and the bundle and DR checks.
#
#   scripts/check.sh [--quick]    --quick skips the bundle, DR and Linux checks
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

quick=0
[[ ${1:-} == --quick ]] && quick=1

step() { print -u2 -- "\n== $*" }

step "cargo fmt --check"
cargo fmt --all --check

step "cargo clippy --workspace --all-targets -- -D warnings"
cargo clippy -q --workspace --all-targets -- -D warnings

step "cargo test --workspace"
cargo test -q --workspace

step "script tests"
scripts/test-scripts.sh

if (( ! quick )); then
  step "bundle tests"
  rc=0; scripts/test-bundle.sh || rc=$?
  (( rc == 0 || rc == 77 )) || exit $rc

  if (( rc == 0 )); then
    step "DR check"
    scripts/check-dr.sh
  fi

  step "Linux checks"
  rc=0; scripts/check-linux.sh || rc=$?
  (( rc == 0 || rc == 77 )) || exit $rc
fi

step "lint"
scripts/lint.sh

print -u2 -- "\ncheck: ok"
