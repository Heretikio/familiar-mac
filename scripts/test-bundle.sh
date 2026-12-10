#!/bin/zsh
# Bundle tests that need no permission (DESIGN 15.1 "Signing"): assemble the
# dev bundles, then check signatures, Info.plist keys, ids and resources.
# Skips (exit 77) when this Mac has no Apple Development identity.
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

if ! security find-identity -v -p codesigning 2>/dev/null | grep -q '"Apple Development: '; then
  print -u2 -- "test-bundle: skipped: no Apple Development signing identity on this Mac"
  exit 77
fi

"$REPO/scripts/bundle.sh" --variant dev "$@" >/dev/null
dest=$REPO/target/bundle/dev
app="$dest/Familiar for Mac (dev).app"
fixture="$dest/Familiar Fixture.app"

fail=0
check() { # description command...
  local what=$1; shift
  if "$@" >/dev/null 2>&1; then print -- "ok   $what"; else print -- "FAIL $what"; fail=1; fi
}
plist() { plutil -extract "$2" raw -o - "$1/Contents/Info.plist" 2>/dev/null }
is() { [[ "$1" == "$2" ]] }

for b in "$app" "$fixture"; do
  n=${b:t}
  check "$n: codesign --verify --strict --deep" codesign --verify --strict --deep "$b"
  check "$n: Info.plist passes plutil -lint" plutil -lint "$b/Contents/Info.plist"
  check "$n: LSUIElement is true" is "$(plist "$b" LSUIElement)" true
  check "$n: LSMinimumSystemVersion 15.0" is "$(plist "$b" LSMinimumSystemVersion)" 15.0
  check "$n: version matches Cargo.toml" is "$(plist "$b" CFBundleShortVersionString)" "$(fm_version)"
  check "$n: hardened runtime" sh -c "codesign -dv '$b' 2>&1 | grep -q 'flags=.*runtime'"
done
check "app: bundle id" is "$(plist "$app" CFBundleIdentifier)" io.heretik.familiar-mac.dev
check "app: executable" is "$(plist "$app" CFBundleExecutable)" familiar-mac-app
check "app: icon file named" is "$(plist "$app" CFBundleIconFile)" AppIcon
check "app: icon in Resources" test -s "$app/Contents/Resources/AppIcon.icns"
check "app: commit recorded" is "$(plist "$app" FMGitCommit)" "$FM_GIT_COMMIT"
check "fixture: bundle id" is "$(plist "$fixture" CFBundleIdentifier)" io.heretik.familiar-mac.fixture
check "helper: signed with its own identifier" sh -c "codesign -dv '$app/Contents/Helpers/familiar-mac' 2>&1 | grep -qx 'Identifier=io.heretik.familiar-mac.dev.helper'"
check "helper: hardened runtime" sh -c "codesign -dv '$app/Contents/Helpers/familiar-mac' 2>&1 | grep -q 'flags=.*runtime'"
check "app DR: identifier, anchor and leaf CN" grep -q '^designated => identifier "io.heretik.familiar-mac.dev" and anchor apple generic and certificate leaf\[subject.CN\] = ' "$dest/app.dr.txt"
check "helper DR: helper identifier" grep -q '^designated => identifier "io.heretik.familiar-mac.dev.helper" and anchor apple generic' "$dest/helper.dr.txt"
check "DRs carry no code hash" sh -c "! grep -q 'cdhash' '$dest/app.dr.txt' '$dest/helper.dr.txt'"
# The count follows SHIPPED in fm-proto, so a new tool needs no edit here.
shipped=$(awk '/^pub const SHIPPED/{f=1; next} f && /^\];/{exit} f && /"mac_/{n++} END{print n+0}' crates/fm-proto/src/tools.rs)
check "tools.json lists $shipped tools (SHIPPED)" sh -c "[ $shipped -gt 0 ] && plutil -extract tools raw -o - '$app/Contents/Resources/tools.json' | grep -qx $shipped"
check "bundled helper runs: version" sh -c "'$app/Contents/Helpers/familiar-mac' version | grep -q '^familiar-mac $(fm_version) '"

(( fail )) && { print -u2 -- "test-bundle: FAILED"; exit 1 }
print -- "test-bundle: ok"
