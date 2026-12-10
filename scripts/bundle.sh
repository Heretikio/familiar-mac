#!/bin/zsh
# Assemble and sign Familiar for Mac.app and Familiar Fixture.app (DESIGN 19.4).
#
#   scripts/bundle.sh --variant dev|prod [--identity "<name>"] [--out <dir>] [--no-build]
#
# Output: <out>/<variant>/ (default <repo>/target/bundle/<variant>/) holding the
# two bundles, app.dr.txt and helper.dr.txt. Writes nowhere outside the
# checkout's target/ (or build/, if asked with --out). Identities are handled
# by name only; no hash is printed.
set -euo pipefail
source "${0:A:h}/lib.zsh"

variant="" identity="" out="" build=1
while (( $# )); do
  case $1 in
    --variant) variant=${2:-}; shift 2 ;;
    --identity) identity=${2:-}; shift 2 ;;
    --out) out=${2:-}; shift 2 ;;
    --no-build) build=0; shift ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) fm_die "unknown argument: $1" ;;
  esac
done

case $variant in
  dev)  bundle_id=io.heretik.familiar-mac.dev; helper_id=io.heretik.familiar-mac.dev.helper; app_name="Familiar for Mac (dev)" ;;
  prod) bundle_id=io.heretik.familiar-mac;     helper_id=io.heretik.familiar-mac.helper;     app_name="Familiar for Mac" ;;
  *) fm_die "--variant must be dev or prod" ;;
esac

# Output folder: inside <repo>/target or <repo>/build only.
out=${out:-$REPO/target/bundle}
[[ $out == /* ]] || out=$REPO/$out
out=${out:a}
case $out in
  $REPO/target|$REPO/target/*|$REPO/build|$REPO/build/*) ;;
  *) fm_die "--out must be inside $REPO/target or $REPO/build (got $out)" ;;
esac
dest=$out/$variant

# Signing identity, by name only (DESIGN 19.4 step 1).
fm_identities() {
  security find-identity -v -p codesigning 2>/dev/null \
    | sed -n 's/^ *[0-9][0-9]*) [0-9A-Fa-f]\{40\} "\(.*\)"$/\1/p' \
    | grep '^Apple Development: ' | sort -u || true
}
if [[ -z $identity ]]; then
  build_json=$HOME/.config/familiar/mac/build.json
  if [[ -f $build_json ]]; then
    identity=$(plutil -extract identity raw -o - "$build_json" 2>/dev/null || true)
  fi
fi
if [[ -z $identity ]]; then
  ids=("${(@f)$(fm_identities)}")
  ids=(${ids:#})
  case ${#ids} in
    0) fm_die "no valid \"Apple Development\" signing identity in the keychain. Create one in Xcode > Settings > Accounts, or pass --identity." ;;
    1) identity=${ids[1]} ;;
    *) fm_die "${#ids} Apple Development identities found; choose one with --identity \"<name>\": ${(j:, :)ids}" ;;
  esac
fi
fm_note "signing identity: $identity"

version=$(fm_version)
build_no=$(fm_build_number)
commit=$FM_GIT_COMMIT
[[ -n $version ]] || fm_die "cannot read the workspace version from Cargo.toml"

if (( build )); then
  fm_note "cargo build --release --workspace --bins"
  (cd "$REPO" && cargo build --release --workspace --bins)
fi
rel=$REPO/target/release
for b in familiar-mac familiar-mac-app familiar-fixture; do
  [[ -x $rel/$b ]] || fm_die "missing $rel/$b; run cargo build --release --workspace --bins"
done

fill() { # template output
  sed -e "s|@BUNDLE_ID@|$bundle_id|g" \
      -e "s|@BUNDLE_NAME@|$app_name|g" \
      -e "s|@DISPLAY_NAME@|$app_name|g" \
      -e "s|@VERSION@|$version|g" \
      -e "s|@BUILD@|$build_no|g" \
      -e "s|@COMMIT@|$commit|g" "$1" > "$2"
  plutil -lint -s "$2" || fm_die "$2 is not a valid property list"
  grep -q '@[A-Z_]*@' "$2" && fm_die "$2 has an unfilled placeholder" || true
}

mkdir -p "$dest"
app=$dest/$app_name.app
fixture=$dest/Familiar\ Fixture.app
# Only bundles this script made, under target/ or build/.
rm -rf -- "$app" "$fixture"

# The app.
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"
fill "$REPO/bundle/Info.app.plist.in" "$app/Contents/Info.plist"
cp "$rel/familiar-mac-app" "$app/Contents/MacOS/familiar-mac-app"
cp "$rel/familiar-mac" "$app/Contents/Helpers/familiar-mac"
# The app icon (CFBundleIconFile in Info.app.plist.in). The menu bar images
# are compiled into the binary (crates/fm-core/assets/menubar, beside the menu model).
cp "$REPO/bundle/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
"$rel/familiar-mac" tools --json > "$app/Contents/Resources/tools.json" \
  || fm_die "familiar-mac tools --json failed"
plutil -convert json -o /dev/null "$app/Contents/Resources/tools.json" \
  || fm_die "tools.json is not valid JSON"
if [[ -d $REPO/crates/fm-app/web ]]; then
  ditto "$REPO/crates/fm-app/web" "$app/Contents/Resources/web"
fi

# The fixture.
mkdir -p "$fixture/Contents/MacOS" "$fixture/Contents/Resources"
fill "$REPO/bundle/Info.fixture.plist.in" "$fixture/Contents/Info.plist"
cp "$rel/familiar-fixture" "$fixture/Contents/MacOS/familiar-fixture"
if [[ -d $REPO/crates/fm-fixture/web ]]; then
  ditto "$REPO/crates/fm-fixture/web" "$fixture/Contents/Resources/web"
fi

# Sign nested code first, the app last; no --deep when signing (DESIGN 19.4 step 5).
sign() { codesign --force --options runtime --timestamp=none "$@" >/dev/null 2>&1 || fm_die "codesign failed: ${@[-1]}" }
sign -i "$helper_id" -s "$identity" "$app/Contents/Helpers/familiar-mac"
sign -s "$identity" "$app"
sign -s "$identity" "$fixture"

for b in "$app" "$fixture"; do
  codesign --verify --strict --deep "$b" 2>/dev/null || fm_die "codesign --verify --strict --deep failed: $b"
done
codesign -d -r- "$app" 2>/dev/null > "$dest/app.dr.txt"
codesign -d -r- "$app/Contents/Helpers/familiar-mac" 2>/dev/null > "$dest/helper.dr.txt"
grep -q "identifier \"$bundle_id\"" "$dest/app.dr.txt" || fm_die "app DR does not name $bundle_id"
grep -q "identifier \"$helper_id\"" "$dest/helper.dr.txt" || fm_die "helper DR does not name $helper_id"

print -- "$app"
print -- "$fixture"
