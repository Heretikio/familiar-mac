# Developing Familiar for Mac

Notes for working on the code: the bundle, the variants, the lints and the test conventions. For what the app is and how to install it, see the [README](../README.md); for the full design, [DESIGN.md](DESIGN.md).

## Building

Needs: Apple silicon, macOS 15 or later, the Command Line Tools (`codesign`,
`ditto`, the linker), Rust 1.99 or later through rustup (`~/.cargo/bin`), and
one valid "Apple Development" signing identity in the login keychain for the
bundle. The scripts never install anything.

```
./familiar-mac build      # cargo build --release, then sign the dev bundle
./familiar-mac test       # cargo test, lints, protocol tests, bundle tests
./familiar-mac lint       # scripts/lint.sh
./familiar-mac check      # everything below in one go (scripts/check.sh)
```

`scripts/check.sh` is what to run before a commit: `cargo fmt --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo test
--workspace`, the script tests, the bundle tests, the DR check and the lints.
`--quick` skips the bundle and DR checks (no signing).

### The bundle

```
scripts/bundle.sh --variant dev|prod [--identity "<name>"] [--out <dir>] [--no-build]
```

Builds the release binaries (unless `--no-build`) with
`MACOSX_DEPLOYMENT_TARGET=15.0` and `FM_GIT_COMMIT`, then writes to
`target/bundle/<variant>/`:

- `Familiar for Mac (dev).app` (prod: `Familiar for Mac.app`), with
  `Contents/MacOS/familiar-mac-app`, `Contents/Helpers/familiar-mac`,
  `Contents/Resources/tools.json` (from `familiar-mac tools --json`) and
  `Contents/Resources/web/` when `crates/fm-app/web/` exists
- `Familiar Fixture.app`, with `Resources/web/` from `crates/fm-fixture/web/`
  when present (LSUIElement like the app; the fixture may switch its own
  activation policy at run time if its menu tests need a menu bar)
- `app.dr.txt` and `helper.dr.txt`, the designated requirements

The identity comes from `--identity`, else `build.json`, else the single valid
Apple Development identity in the keychain; more than one stops with a list of
names. Identities are handled by name only; no hash is printed. The helper is
signed first with its own identifier (`-i`), then the app, both with the
hardened runtime, and both bundles must pass `codesign --verify --strict
--deep`. `--out` must stay inside the checkout's `target/` or `build/`;
nothing is ever written to `~/Applications` (installing is `setup`'s job).

Variants, decided at run time by bundle id or signing identifier:

| | prod | dev | fixture |
|---|---|---|---|
| Bundle id | `io.heretik.familiar-mac` | `io.heretik.familiar-mac.dev` | `io.heretik.familiar-mac.fixture` |
| Helper id | `io.heretik.familiar-mac.helper` | `io.heretik.familiar-mac.dev.helper` | |
| Socket | `<user temp>/familiar-mac/mac.sock` | `<user temp>/familiar-mac-dev/mac.sock` | |
| Settings | `~/.config/familiar/mac/` | `~/.config/familiar/mac-dev/` | |

`<user temp>` is `confstr(_CS_DARWIN_USER_TEMP_DIR)`; `FAMILIAR_MAC_SOCK`
overrides the socket for tests (the installed prod app ignores it, as it
ignores `HOME`), and `FAMILIAR_MAC_START_WAIT_MS` (default
10000) shortens how long the helper waits for the app it started. Everything else follows `HOME`, so tests that
write run with a scratch `HOME`.

`scripts/check-dr.sh` builds and signs the dev bundle twice with different code
(a build salt compiled into the binaries) and checks that both DRs are
identical while the code differs: a rebuild keeps the Accessibility grant.

### Lints

`scripts/lint.sh` fails on: an em dash in any tracked or new file; `_AX*`,
`_CGEventPost*`, grant-check or ScreenCaptureKit symbols in the helper (`nm
-u`), or AppKit, ApplicationServices, CoreGraphics or ScreenCaptureKit linked
into it (`otool -L`); `objc2-application-services`, `objc2-core-graphics`,
`objc2-screen-capture-kit` or `objc2-app-kit` in `cargo tree -p fm-helper`;
clippy warnings. Two files are allowlisted:

- `crates/fm-app/src/prompter.rs`: the only place the prompting calls
  (`AXIsProcessTrustedWithOptions` with prompt, `CGRequestScreenCaptureAccess`,
  `CGRequestPostEventAccess`) may appear, behind the onboarding Grant path
  and the first start from setup. The ways to it are allowlisted too: the
  Prompter's prompt is called only from `onboarding.rs`, `LivePrompter` is
  made only in `ui/mod.rs`, and setup's first-launch marker is taken only by
  `app.rs` (DESIGN 15.1).
- `crates/fm-ax-live/src/capture.rs`: the only place ScreenCaptureKit may
  appear (M3).

`scripts/lint.sh --source-only` runs only the text checks (no build).

### Conventions for tests and stubs

- No test prompts for a permission, checks grants in its own process, uses
  LiveAx in a `cargo test` process, clicks, types, moves the mouse, activates
  an app or opens System Settings (DESIGN 19.8).
- Exit code 77 means "skipped, with a message": `./familiar-mac test` and
  `test-live` treat it as a pass. Live tests skip this way while the dev app
  has no Accessibility grant.

### Toolchain note

The release profile strips debuginfo, which rustc does with `rust-objcopy`.
Some rustup toolchains ship `rust-objcopy` without `libLLVM.dylib` where its
rpath looks; `scripts/lib.zsh` detects that and points the loader's fallback
path at the toolchain's own `lib/` for builds started from these scripts.
A plain `cargo build --release` on such a toolchain warns and leaves the
binaries unstripped, which is harmless.

