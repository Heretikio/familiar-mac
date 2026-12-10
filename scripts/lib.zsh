# Shared setup for the scripts in this folder and the ./familiar-mac entry.
# Source it; it defines REPO, puts cargo and the toolchain's own tools
# (clippy, rustfmt) on PATH without installing anything, and exports the build
# environment so every cargo invocation fingerprints the same way.

REPO=${${(%):-%x}:A:h:h}
export REPO

path=("$HOME/.cargo/bin" $path)
() {
  setopt localoptions nullglob
  command -v rustc >/dev/null 2>&1 || return 0
  local sysroot objcopy
  sysroot="$(rustc --print sysroot 2>/dev/null)"
  [[ -x "$sysroot/bin/cargo-clippy" ]] && path=("$sysroot/bin" $path)
  # The release profile strips debuginfo, which rustc does with rust-objcopy.
  # Some rustup toolchains ship rust-objcopy without libLLVM where its rpath
  # looks (lib/rustlib/<host>/lib); the library sits in the toolchain's lib/.
  # When rust-objcopy cannot start, let the loader fall back to that folder.
  # Nothing in the toolchain is changed.
  objcopy=("$sysroot"/lib/rustlib/*/bin/rust-objcopy)
  if (( ${#objcopy} )) && ! "${objcopy[1]}" --version >/dev/null 2>&1; then
    export DYLD_FALLBACK_LIBRARY_PATH="$sysroot/lib:$HOME/lib:/usr/local/lib:/usr/lib"
  fi
}
export PATH

# Matches LSMinimumSystemVersion in bundle/*.plist.in (DESIGN 19.1).
export MACOSX_DEPLOYMENT_TARGET=15.0

fm_die() { print -u2 -- "error: $*"; exit 1 }
fm_note() { print -u2 -- "$*" }

# Version from [workspace.package] in the root Cargo.toml.
fm_version() {
  sed -n '/^\[workspace\.package\]/,/^\[/{s/^version = "\(.*\)"/\1/p;}' "$REPO/Cargo.toml" | head -1
}

fm_commit() { git -C "$REPO" rev-parse --short HEAD 2>/dev/null || print unknown }
fm_build_number() { git -C "$REPO" rev-list --count HEAD 2>/dev/null || print 0 }

# The commit the binaries carry (option_env!("FM_GIT_COMMIT")).
export FM_GIT_COMMIT="${FM_GIT_COMMIT:-$(fm_commit)}"
