#!/bin/zsh
# Lints (DESIGN 15.1, 20.1). Exits non-zero on the first failing group, after
# printing every problem in that group.
#
#   1. No em dash in any tracked or new file.
#   2. The helper links no AX, CGEvent posting or ScreenCaptureKit symbol
#      (nm -u) and no AppKit, ApplicationServices, CoreGraphics or
#      ScreenCaptureKit framework (otool -L).
#   3. cargo tree: fm-helper depends on none of the AX, CoreGraphics,
#      ScreenCaptureKit or AppKit binding crates.
#   4. Prompting calls and ScreenCaptureKit symbols appear only in their one
#      allowlisted source file each, and the ways to the prompting call
#      (the Prompter's prompt, the live Prompter, the first-launch marker
#      and its token) only where DESIGN 3.2 rule 5 allows them.
#   5. cargo clippy --workspace --all-targets -- -D warnings.
#   6. Familiar's own text names tools through fm_proto::os (TOOL_PREFIX in
#      a format string, or localize()), so the Linux build says desktop_*
#      (scripts/lint/tool-names.awk; the error catalogue is localized when
#      it is rendered, so errors.rs is not scanned).
#
#   scripts/lint.sh [--source-only]    --source-only runs 1 and 4 (no build)
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

# Allowlisted files (DESIGN 3.2, 15.1). The app-shell package puts the
# onboarding Grant path's prompting calls in PROMPT_FILE; ScreenCaptureKit
# (M3) lives only in CAPTURE_FILE.
PROMPT_FILE=crates/fm-app/src/prompter.rs
CAPTURE_FILE=crates/fm-ax-live/src/capture.rs
# The ways to the prompting call (DESIGN 3.2 rule 5, 14.2 step 6): a pattern,
# a tab, then the only files it may appear in. The Prompter's prompt is
# called from the onboarding logic only (the Grant button and the first
# start from setup); the live Prompter is made by the main-thread controller
# only; the first-launch marker is taken, and its token used, by startup only.
# The marker's take has its own check below (TAKE_FILES), since its import
# can span lines.
PROMPT_PATHS=(
  $'\\.prompt_accessibility\\(	crates/fm-app/src/onboarding.rs'
  $'\\bLivePrompter\\b	crates/fm-app/src/prompter.rs crates/fm-app/src/ui/mod.rs'
  $'\\.first_launch\\(	crates/fm-app/src/onboarding.rs crates/fm-app/src/ui/first_grant.rs'
  $'\\bfirst_launch_prompt\\(	crates/fm-app/src/app.rs crates/fm-app/src/ui/first_grant.rs'
)
# first_grant::take may be called only from app.rs (and is defined in
# first_grant.rs). Checked across lines, so a use block rustfmt splits
# (`use crate::first_grant::{` then `take,`) is caught, and any file that
# names first_grant may not call a bare or path `take(` (a glob import, a
# renamed module); `.take()` methods and `mem::take` stay allowed.
TAKE_FILES=(crates/fm-app/src/app.rs crates/fm-app/src/first_grant.rs)
TAKE_PATH='first_grant[[:space:]]*::[[:space:]]*(take\b|\{[^}]*\btake\b)'
TAKE_CALL='(^|[^.[:alnum:]_])take[[:space:]]*\('

source_only=0
[[ ${1:-} == --source-only ]] && source_only=1

fail=0
problem() { print -u2 -- "lint: $*"; fail=1 }
section() { (( fail )) && exit 1; print -u2 -- "lint: $*" }

# 1. Em dashes.
section "em dashes"
em=$(printf '\342\200\224')  # U+2014, built from bytes so this file stays clean
files=("${(@f)$(git ls-files -co --exclude-standard)}")
for f in $files; do
  [[ -f $f ]] || continue
  if grep -nI -- "$em" "$f" >/dev/null 2>&1; then
    grep -nI -- "$em" "$f" | sed "s|^|  $f:|" >&2
    problem "em dash in $f"
  fi
done

if (( ! source_only )); then
# 2. Helper symbols and frameworks.
section "helper symbols"
helper=""
for candidate in "$REPO/target/bundle/dev/Familiar for Mac (dev).app/Contents/Helpers/familiar-mac" \
                 "$REPO/target/release/familiar-mac"; do
  [[ -x $candidate ]] && { helper=$candidate; break }
done
if [[ -z $helper ]]; then
  fm_note "lint: building the release helper for the symbol check"
  cargo build --release -q -p fm-helper
  helper=$REPO/target/release/familiar-mac
elif [[ $helper == $REPO/target/release/* ]]; then
  cargo build --release -q -p fm-helper
fi
bad_syms=$(nm -u "$helper" | grep -E '^_(AX|CGEventPost|CGEventPostToPid|CGRequest|CGPreflight)|_OBJC_CLASS_\$_SC[A-Z]|^_SC(Shareable|Screenshot|Stream|ContentFilter)' || true)
[[ -z $bad_syms ]] || { print -u2 -- "$bad_syms"; problem "forbidden symbols in $helper" }
bad_fw=$(otool -L "$helper" | grep -E '/(AppKit|ApplicationServices|CoreGraphics|ScreenCaptureKit)\.framework/' || true)
[[ -z $bad_fw ]] || { print -u2 -- "$bad_fw"; problem "forbidden frameworks linked by $helper" }

# 3. Helper crate graph.
section "helper crate graph"
bad_crates=$(cargo tree -p fm-helper -e normal,build --prefix none 2>/dev/null \
  | grep -E '^(objc2-application-services|objc2-core-graphics|objc2-screen-capture-kit|objc2-app-kit) ' | sort -u || true)
[[ -z $bad_crates ]] || { print -u2 -- "$bad_crates"; problem "fm-helper depends on forbidden binding crates" }
fi

# 4. Prompting calls and ScreenCaptureKit only in their allowlisted files.
section "allowlisted calls"
rs_files=("${(@f)$(git ls-files -co --exclude-standard -- 'crates/*.rs')}")
rs_files=(${rs_files:#})
for f in $rs_files; do
  [[ -f $f ]] || continue
  if [[ $f != $PROMPT_FILE ]] && grep -nE 'AXIsProcessTrustedWithOptions|CGRequestScreenCaptureAccess|CGRequestPostEventAccess' "$f" >/dev/null; then
    problem "prompting call outside $PROMPT_FILE: $f"
  fi
  for rule in $PROMPT_PATHS; do
    pat=${rule%%$'\t'*} allowed=(${=rule#*$'\t'})
    if (( ! ${allowed[(Ie)$f]} )) && grep -nE -- "$pat" "$f" >/dev/null; then
      problem "a way to the prompting call outside ${allowed[*]}: $f (${pat})"
    fi
  done
  if (( ! ${TAKE_FILES[(Ie)$f]} )) && grep -q first_grant "$f" && {
       tr '\n' ' ' < "$f" | grep -E -- "$TAKE_PATH" >/dev/null ||
       grep -E -- "$TAKE_CALL" "$f" | grep -vE 'mem::take' >/dev/null }; then
    problem "a way to the prompting call outside crates/fm-app/src/app.rs: $f (first_grant::take)"
  fi
  if [[ $f != $CAPTURE_FILE ]] && grep -nE 'objc2_screen_capture_kit|\bSC(ShareableContent|ScreenshotManager|ContentFilter|Stream[A-Za-z]*|Window|Display|RunningApplication|ContentSharingPicker)\b' "$f" >/dev/null; then
    problem "ScreenCaptureKit outside $CAPTURE_FILE: $f"
  fi
done

# 6. Tool names in Familiar's own text.
section "tool names"
tools=$(sed -n '/^pub const SHIPPED/,/^];/p' crates/fm-proto/src/tools.rs | grep -o '"mac_[a-z_]*"' | tr -d '"' | tr '\n' ' ')
[[ -n $tools ]] || problem "cannot read SHIPPED from crates/fm-proto/src/tools.rs"
name_files=(crates/fm-engine/src/*.rs crates/fm-core/src/*.rs crates/fm-mcp/src/*.rs(N)
  crates/fm-proto/src/{results,policy,handler}.rs)
bad_names=$(awk -v TOOLS="$tools" -f scripts/lint/tool-names.awk $name_files || true)
[[ -z $bad_names ]] || { print -u2 -- "$bad_names"; problem "a tool is named by its Mac name; use fm_proto::os::TOOL_PREFIX or localize()" }

# 5. Clippy.
if (( ! source_only )); then
  section "clippy"
  cargo clippy -q --workspace --all-targets -- -D warnings || problem "clippy"
fi

(( fail )) && exit 1
print -u2 -- "lint: ok"
