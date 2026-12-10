#!/bin/zsh
# Tests of the scripts themselves: syntax, and the argument checks that keep
# bundle.sh from writing outside the checkout.
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

fail=0
expect() { # description expected-status command...
  local what=$1 want=$2; shift 2
  local got=0
  "$@" >/dev/null 2>&1 || got=$?
  if [[ $want == nonzero ]] && (( got != 0 )) || [[ $want == $got ]]; then
    print -- "ok   $what"
  else
    print -- "FAIL $what (exit $got, wanted $want)"; fail=1
  fi
}

for f in familiar-mac scripts/*.sh scripts/lib.zsh; do
  expect "zsh -n $f" 0 zsh -n "$f"
done
expect "bundle.sh refuses an unknown variant" nonzero scripts/bundle.sh --variant beta --no-build
expect "bundle.sh refuses a missing variant" nonzero scripts/bundle.sh --no-build
expect "bundle.sh refuses --out outside the checkout" nonzero scripts/bundle.sh --variant dev --no-build --out /private/tmp/fm-bundle
expect "bundle.sh refuses --out that climbs out" nonzero scripts/bundle.sh --variant dev --no-build --out target/../../escape
expect "bundle.sh refuses unknown arguments" nonzero scripts/bundle.sh --variant dev --bogus
expect "build-linux.sh refuses an unknown arch" nonzero scripts/build-linux.sh --arch sparc
expect "build-linux.sh refuses --out outside the checkout" nonzero scripts/build-linux.sh --out /private/tmp/fm-linux
expect "build-linux.sh refuses unknown arguments" nonzero scripts/build-linux.sh --bogus
expect "check-linux.sh refuses an unknown arch" nonzero scripts/check-linux.sh --arch sparc
expect "entry: unknown command" 2 ./familiar-mac bogus
expect "entry: help" 0 ./familiar-mac help
expect "lib: version is read from Cargo.toml" 0 test -n "$(fm_version)"
# The lint must catch what it forbids. Probe files are untracked, never
# compiled (no module declares them), and removed on exit.
probes=(crates/fm-proto/src/zz_lint_probe_dash.txt crates/fm-proto/src/zz_lint_probe_prompt.rs crates/fm-proto/src/zz_lint_probe_sck.rs crates/fm-mcp/src/zz_lint_probe_names.rs crates/fm-core/src/zz_lint_probe_first.rs)
trap 'rm -f -- $probes' EXIT
expect "lint passes on the clean tree" 0 scripts/lint.sh --source-only
printf 'a \342\200\224 b\n' > ${probes[1]}
expect "lint catches an em dash" nonzero scripts/lint.sh --source-only
rm -f -- ${probes[1]}
print -- '// AXIsProcessTrustedWithOptions' > ${probes[2]}
expect "lint catches a prompting call outside its file" nonzero scripts/lint.sh --source-only
rm -f -- ${probes[2]}
for way in 'fn f(p: &dyn P) { p.prompt_accessibility(); }' 'let p = LivePrompter;' \
           'let t = crate::first_grant::take(&dir, &facts, now);' 'use crate::first_grant::{Outcome, take};' \
           'o.first_launch(token);' 'c.first_launch_prompt(t);' \
           $'use crate::first_grant::{\n    Outcome,\n    take,\n};' \
           $'use crate::first_grant::*;\nfn f() { let _ = take(&d, &facts, now); }' \
           $'use crate::first_grant as fg;\nfn f() { let _ = fg::take(&d, &facts, now); }'; do
  print -r -- "$way" > ${probes[5]}
  expect "lint catches a way to the prompting call outside its files: ${way//$'\n'/ }" nonzero scripts/lint.sh --source-only
done
# Methods named take stay allowed next to first_grant.
print -r -- $'use crate::first_grant::Outcome;\nfn f(o: &mut Option<u8>, v: &mut Vec<u8>) { o.take(); std::mem::take(v); }' > ${probes[5]}
expect "lint allows .take() and mem::take beside first_grant" 0 scripts/lint.sh --source-only
rm -f -- ${probes[5]}
print -- 'use objc2_screen_capture_kit::SCShareableContent;' > ${probes[3]}
expect "lint catches ScreenCaptureKit outside its file" nonzero scripts/lint.sh --source-only
rm -f -- ${probes[3]}
print -- 'fn f() -> String { "call mac_read first".into() }' > ${probes[4]}
expect "lint catches a Mac tool name in Familiar's text" nonzero scripts/lint.sh --source-only
rm -f -- ${probes[4]}
expect "lint passes again after the probes" 0 scripts/lint.sh --source-only

[[ ! -e /private/tmp/fm-bundle ]] || { print -- "FAIL bundle.sh wrote outside the checkout"; fail=1 }
[[ ! -e /private/tmp/fm-linux ]] || { print -- "FAIL build-linux.sh wrote outside the checkout"; fail=1 }

(( fail )) && exit 1
print -- "test-scripts: ok"
