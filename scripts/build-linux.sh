#!/bin/zsh
# Cross-builds the Linux binaries on this Mac as static musl binaries
# (LINUX-VIABILITY 4.5, DECISIONS 26): zbus and atspi are pure Rust, so the
# binaries need no C library and the test machine needs nothing installed. The linker is
# zig through cargo-zigbuild (both found on PATH or in ~/.cargo/bin; this
# script installs nothing).
#
#   scripts/build-linux.sh [--arch x86_64|aarch64] [--debug] [--out <dir>]
#
# Output: <out>/<arch>/ (default <repo>/target/linux/<arch>/) holding
# familiar-desktop (the helper), familiar-desktop-app (the daemon),
# fm-atspi-record and fm-livetest (the Linux suite). Each must be a static
# ELF for the arch, or the script fails.
# --out must stay inside the checkout's target/ or build/. Copying to the test machine is
# scripts/linux-live.sh. To install on a Linux machine, copy the folder there
# and run its `familiar-desktop setup` (it installs from the folder it runs
# from; `update` the same way for a newer build).
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

arch=x86_64 profile=release out=""
while (( $# )); do
  case $1 in
    --arch) arch=${2:-}; shift 2 ;;
    --debug) profile=debug; shift ;;
    --out) out=${2:-}; shift 2 ;;
    -h|--help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) fm_die "unknown argument: $1 (see --help)" ;;
  esac
done
case $arch in
  x86_64|aarch64) ;;
  *) fm_die "--arch must be x86_64 or aarch64 (got ${arch:-nothing})" ;;
esac
out=${out:-$REPO/target/linux}
[[ $out == /* ]] || out=$REPO/$out
out=${out:a}
case $out in
  $REPO/target|$REPO/target/*|$REPO/build|$REPO/build/*) ;;
  *) fm_die "--out must be inside $REPO/target or $REPO/build (got $out)" ;;
esac

target=$arch-unknown-linux-musl
bins=(familiar-desktop familiar-desktop-app fm-atspi-record fm-livetest)

command -v zig >/dev/null 2>&1 || fm_die "zig is not on PATH (Homebrew: /opt/homebrew/bin/zig)"
command -v cargo-zigbuild >/dev/null 2>&1 \
  || fm_die "cargo-zigbuild is missing; install it into ~/.cargo with: cargo install --locked cargo-zigbuild"
if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx "$target"; then
  fm_die "the Rust target $target is not installed; add it with: rustup target add $target"
fi

flags=(--target "$target")
[[ $profile == release ]] && flags+=(--release)
for b in $bins; do flags+=(--bin "$b"); done
fm_note "build-linux: cargo zigbuild ${flags[*]}"
cargo zigbuild -q "${flags[@]}"

dest=$out/$arch
mkdir -p "$dest"
elf_arch=${${arch/aarch64/ARM aarch64}/x86_64/x86-64}
for b in $bins; do
  src=$REPO/target/$target/$profile/$b
  [[ -x $src ]] || fm_die "missing build output $src"
  desc=$(file -b "$src")
  [[ $desc == *ELF*"$elf_arch"* ]] || fm_die "$b is not an ELF for $arch: $desc"
  [[ $desc == *static* ]] || fm_die "$b is not statically linked: $desc"
  cp -f "$src" "$dest/$b"
done
print -- "build-linux: $target ($profile) in $dest"
for b in $bins; do print -- "  $b  $(file -b "$dest/$b" | cut -d, -f1-2)"; done
print -- "install: copy $dest to the Linux machine, then run familiar-desktop setup from that folder"
