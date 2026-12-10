#!/bin/zsh
# The Linux side of the checks, run on this Mac (LINUX-VIABILITY 4.5): every
# workspace target type-checks and passes clippy for Linux, and the helper
# links no D-Bus crate on Linux (the twin of lint group 3). The Linux crates'
# own unit tests run natively in scripts/check.sh (fm-atspi-live and fm-linux
# build on the Mac too). Skips (exit 77) when the musl target is missing.
#
#   scripts/check-linux.sh [--arch x86_64|aarch64]
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

arch=x86_64
while (( $# )); do
  case $1 in
    --arch) arch=${2:-}; shift 2 ;;
    *) fm_die "unknown argument: $1" ;;
  esac
done
case $arch in
  x86_64|aarch64) ;;
  *) fm_die "--arch must be x86_64 or aarch64 (got ${arch:-nothing})" ;;
esac
target=$arch-unknown-linux-musl
if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx "$target"; then
  print -u2 -- "check-linux: skipped: the Rust target $target is not installed (rustup target add $target)"
  exit 77
fi

step() { print -u2 -- "\n== $*" }

step "cargo check --workspace --all-targets --target $target"
cargo check -q --workspace --all-targets --target "$target"

step "cargo clippy --workspace --all-targets --target $target -- -D warnings"
cargo clippy -q --workspace --all-targets --target "$target" -- -D warnings

step "helper crate graph on Linux (no zbus, no atspi)"
bad=$(cargo tree -p fm-helper --target "$target" -e normal,build --prefix none 2>/dev/null \
  | grep -E '^(zbus|zbus_[a-z]+|atspi|atspi-[a-z]+|objc2[a-z-]*) ' | sort -u || true)
if [[ -n $bad ]]; then
  print -u2 -- "$bad"
  fm_die "fm-helper depends on D-Bus or objc2 crates on Linux"
fi

print -u2 -- "\ncheck-linux: ok"
