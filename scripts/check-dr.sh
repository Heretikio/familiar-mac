#!/bin/zsh
# Signing check (DESIGN 3.1, 15.1, 19.4): build and sign the dev bundle twice
# with different code (a build salt compiled into the binaries) and show that
# the designated requirements are identical while the code differs. A grant
# is checked against the DR, so an identical DR means a rebuild keeps it.
#
#   scripts/check-dr.sh [--identity "<name>"]
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

ident_args=()
[[ ${1:-} == --identity ]] && ident_args=(--identity "${2:?--identity needs a name}")

root=$REPO/target/check-dr
for n in 1 2; do
  fm_note "check-dr: build $n"
  FM_BUILD_SALT="check-dr-$n" "$REPO/scripts/bundle.sh" --variant dev --out "$root/$n" $ident_args >/dev/null
done

a=$root/1/dev b=$root/2/dev
app="Familiar for Mac (dev).app"
cdhash() { codesign -dvvv "$1" 2>&1 | grep '^CDHash=' }

rc=0
for f in app.dr.txt helper.dr.txt; do
  if cmp -s "$a/$f" "$b/$f"; then
    print -- "check-dr: $f identical across both builds"
  else
    print -u2 -- "check-dr: $f differs:"
    diff "$a/$f" "$b/$f" >&2 || true
    rc=1
  fi
done
# Compared, never printed.
if [[ "$(cdhash "$a/$app/Contents/Helpers/familiar-mac")" == "$(cdhash "$b/$app/Contents/Helpers/familiar-mac")" ]]; then
  print -u2 -- "check-dr: the two helper builds have the same code; the salt did not reach the binary"
  rc=1
else
  print -- "check-dr: code differs between the builds (as intended)"
fi
if [[ "$(cdhash "$a/$app")" == "$(cdhash "$b/$app")" ]]; then
  print -u2 -- "check-dr: the two app builds have the same code"
  rc=1
fi
(( rc == 0 )) && print -- "check-dr: ok, DRs identical across two builds"
exit $rc
