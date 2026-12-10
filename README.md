# Familiar for Mac

Familiar for Mac lets AI agents (Claude Code, pi, or any MCP client,
including ones driven by local models) operate the apps on your Mac through
macOS accessibility: windows, buttons, text fields, menus, lists and tables,
by name. It is the desktop sibling of Familiar, the browser extension that
does the same for a browser tab.

It is a small menu bar app. The app holds the Accessibility permission and
serves the `mac_*` tools over MCP; agents start a tiny helper inside the app
bundle (`familiar-mac mcp`), which relays their calls to the app over a
private local socket. Most actions run in the background: the agent presses
buttons, fills fields and picks menu items without moving your cursor or
switching apps.

**Source only.** There is no signed download and no installer. You build the
app from this repository and sign it with your own Apple Development
certificate, on your own Mac.

## What agents get

| Tool | What it does |
|---|---|
| `mac_context` | Running apps and their windows, plus what Familiar is allowed to do. Call it first. |
| `mac_open` | Launch or reopen an app in the background, optionally with a file or URL. |
| `mac_read`, `mac_find`, `mac_get_text` | Read a window's accessibility tree (with refs to act on), find elements, or read its text. Password fields are never read. |
| `mac_press`, `mac_set_value`, `mac_type`, `mac_key` | Press, set values, type and send keys to one app, in the background. |
| `mac_menu`, `mac_menu_list` | Pick or list menu bar and context menu items. |
| `mac_window`, `mac_quit` | Raise, minimize, move, resize or close windows; quit an app the way its own Quit item does. |
| `mac_wait_for` | Wait until text, an element, a window or a value appears or changes. |
| `mac_computer` | Screenshots (needs Screen Recording) and coordinate clicks, drags, scrolls and keys for apps with poor accessibility. |
| `mac_batch` | Up to 25 calls in order, each checked like its own call. |

## Safety model

- **The stop key.** Control-Option-Command-. (period) pauses every agent at
  once, from anywhere. Only you resume, from the menu bar (Resume agents).
  If another app already holds that key, the menu says so and
  `./familiar-mac doctor` reports it.
- **Take-over is off by default.** Moving the real mouse and keyboard is a
  separate mode, set to Never until you change it in Settings (Allowed, Ask
  first, or Never). When it is on, an indicator shows while an agent has
  control, and touching the mouse or keyboard yourself wins.
- **Always-refused apps.** Password managers, Keychain Access, the privacy
  panes of System Settings and Familiar itself are refused by default: their
  windows are not read, not screenshotted and not acted on. You can edit the
  list in Settings (Familiar's own entries stay).
- **Password fields** are never read under any setting, and by default never
  typed into.
- **Ask modes.** Out of the box nothing asks, so agents run at full speed.
  Settings offer "ask once per app" and "ask every time" for Mac apps (calls
  passed on to the Familiar browser extension follow the extension's own
  settings). A change that loosens protection takes effect only after you
  confirm it in a native panel, so an agent that edits the settings file
  cannot loosen it.
- **Audit trail.** Every call is logged locally (`./familiar-mac audit`),
  kept 30 days by default, readable only by your user.
- **Local only.** The socket lives in your per-user temp folder (folder 0700,
  socket 0600), and the app accepts only its own bundled helper, checked by
  code signature. Nothing listens on the network.
- **What it does not protect against.** An agent connected to Familiar can do
  what you can do in any app that is not refused, Terminal included, and any
  program running as your user can start the helper. Give it to agents you
  would trust at your keyboard, and use the refused list and the ask modes
  for the rest.

## Requirements

- A Mac with Apple silicon, macOS 15 or later.
- The Xcode Command Line Tools (`xcode-select --install`) for `codesign`,
  `ditto` and the linker.
- Rust through rustup, at least the `rust-version` in `Cargo.toml`. The
  scripts never install a toolchain; setup prints the rustup command when one
  is missing.
- An **Apple Development** signing certificate in your login keychain (next
  section). A free Apple ID is enough for a build that runs on your own Mac.

## Get a signing certificate

macOS ties the Accessibility permission to the app's code signature, so the
app must be signed with a stable identity; an unsigned or ad-hoc signed
rebuild would lose the permission every time.

1. Open Xcode, then Xcode > Settings > Accounts, and sign in with your Apple
   ID.
2. Select your team (a free account shows as "Personal Team"), click Manage
   Certificates, then + and Apple Development.
3. Check it: `security find-identity -v -p codesigning` should list an
   "Apple Development: ..." identity.

The build picks the identity on its own when there is exactly one valid
Apple Development identity. With several, pass
`--identity "Apple Development: <name> (<team id>)"` to `setup`, `update` or
`scripts/bundle.sh`; setup records the choice in
`~/.config/familiar/mac/build.json`. Identities are handled by name only; no
certificate hash is printed.

## Install

```
git clone <this repository> ~/git/familiar-mac
cd ~/git/familiar-mac
./familiar-mac setup
```

Setup shows its plan and asks once. Then it:

1. builds and signs the app (a few minutes the first time),
2. installs it as `~/Applications/Familiar for Mac.app`,
3. registers it with Claude Code and pi (below),
4. starts it and walks you through the Accessibility permission,
5. checks everything (the same checks as `doctor`).

`--yes` answers yes for you (scripts, agents); `--dry-run` shows what would
change and changes nothing.

### Grant Accessibility

At its first start the app asks macOS for Accessibility and opens System
Settings > Privacy & Security > Accessibility for you: switch on
**Familiar for Mac**. That is the only step. Later, "Set up permissions..."
in the menu bar menu opens the same walkthrough.

Screen Recording is optional and only needed for `mac_computer`
screenshots; grant it the same way if you want them.

A build signed by a different certificate is a different app to macOS and
loses both permissions. Setup and update notice that and ask before
installing such a build (`--accept-regrant` when there is no terminal to
ask).

### Register with Claude Code and pi

Setup does this for you, after backing up each config file:

- **Claude Code**, through its own CLI:

  ```
  claude mcp add-json --scope user familiar-mac \
    '{"type":"stdio","command":"<helper>","args":["mcp"],"timeout":190000}'
  ```

- **pi**, by adding a `familiar-mac` entry to `~/.pi/agent/mcp.json`
  (keeping every other entry):

  ```json
  "familiar-mac": {
    "command": "<helper>",
    "args": ["mcp"],
    "timeout": 190,
    "exposure": "direct"
  }
  ```

`<helper>` is
`~/Applications/Familiar for Mac.app/Contents/Helpers/familiar-mac` (use the
full path). Any other MCP client can run the same stdio command. Restart the
agent after registering so it picks up the tools.

### Update, check, remove

```
./familiar-mac update      # git pull --ff-only, rebuild, swap the app in place, relaunch
./familiar-mac doctor      # checks everything, changes nothing
./familiar-mac uninstall   # quits the app, removes the MCP entries, moves the app to the Trash
```

`uninstall` keeps the audit trail unless you pass `--purge`, and prints the
two `tccutil reset` commands that remove the permissions, for you to run.

Update builds whatever the checkout's `origin` serves: review what you pull.

## Building and testing

```
./familiar-mac build      # release build, then the signed dev bundle in target/bundle/dev/
./familiar-mac test       # cargo test, lints, protocol tests, bundle tests
./familiar-mac check      # fmt, clippy, tests, lints, bundle and signing checks (scripts/check.sh)
```

The dev bundle (`Familiar for Mac (dev).app`, bundle id
`io.heretik.familiar-mac.dev`) has its own socket, settings and permissions,
so it never disturbs the installed app. The regular tests never prompt for a
permission, move the mouse or press keys. The live suite
(`./familiar-mac test-live`) needs the dev app's Accessibility permission and
skips without it; its take-over cases move the real mouse and run only with
`FM_TAKEOVER_LIVE=1` while you are at the Mac.

`scripts/bundle.sh --variant dev|prod [--identity "<name>"]` builds and signs
a bundle without installing it; `scripts/check-dr.sh` checks that two builds
keep the same designated requirement (so a rebuild keeps its permissions).
More in [docs/DEVELOPING.md](docs/DEVELOPING.md).

## Layout

```
familiar-mac          the entry script: build, test, check, setup, update, doctor, uninstall, audit
crates/
  fm-proto            wire format, tool table and schemas, paths, errors
  fm-ax-api           the accessibility backend traits, snapshot format, fakes
  fm-sec              socket peer checks (uid, audit token, code signature)
  fm-mcp              the MCP server core
  fm-helper           the familiar-mac helper: stdio MCP relay and CLI
  fm-engine           tree shaping, refs, actions and verdicts
  fm-ax-live          the live macOS backend (objc2)
  fm-core, fm-app     the menu bar app, settings, approvals, audit
  fm-install          setup, update, doctor, uninstall
  fm-fixture          Familiar Fixture.app, the app the tests drive
  fm-livetest         bundle and live test suites
  fm-eval             agent evals (docs/EVALS.md)
  fm-linux, fm-atspi-live   the experimental Linux port (AT-SPI)
docs/                 DEVELOPING.md (bundle, variants, lints), DESIGN.md (the full design),
                      DECISIONS.md, EVALS.md, LINUX-SPIKES.md
```

## Status

Early software, built and tested on recent macOS on Apple silicon. The Linux
port in this tree is experimental. Windows is not supported.

## License

Copyright 2026 Heretik. Familiar for Mac is licensed under the
[PolyForm Noncommercial License 1.0.0](LICENSE): free for personal use,
research, hobby projects and noncommercial organizations. Any commercial use
needs a separate license from Heretik.
