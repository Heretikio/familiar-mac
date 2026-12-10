# Familiar for Mac: decisions (the owner, 2026-12-07)

Purpose: agents (Claude Code, pi, local models) operate any Mac app, and the web, the way Familiar operates a browser tab. The point is restoring accessibility: sites and apps that fight bots make things harder for people and their agents alike.

1. Scope: any Mac app plus web pages. Web through each browser's accessibility tree (any browser, no extension) AND through the Familiar browser extension; the two work together and can call each other, so one agent session can use both.
2. Product: its own app, "Familiar for Mac", a menu bar app (no Dock icon). It holds the Accessibility and Screen Recording permissions, serves the Mac tools to agents over MCP, shows status, walks through granting permissions, lights up while an agent acts, and has the settings.
3. Repo: a new private git repo, familiar-mac, checked out in ~/git/familiar-mac. Project notes live outside the repo. Same name and style as the browser extension (familiar); each one's setup can install the other.
4. How it sees and acts: accessibility tree first (windows, buttons, fields, menus by name; press, set value, pick menu items). Screenshots and real mouse/keyboard are the fallback for apps with poor accessibility.
5. Background by default: actions that do not move the cursor or switch apps. Taking over the real mouse and keyboard is a mode, with an indicator; its gate is a setting that can be turned off.
6. Default fully automatic: nothing asks out of the box. Settings offer "ask once per app", "ask every time" and the take-over gate. An always-refused list (password managers, Keychain Access, System Settings privacy panes) starts on and can be cleared. As automatic as possible is the goal.
7. Machines: the owner's Macs first, testers later. Built to move to any Mac the owner has; update with one command (pull, rebuild). Signed with the owner's Apple Development certificate for now; Developer ID and notarization when testers need it. Apple silicon, current macOS.
8. Code: our own, written from scratch. Existing engines (open source, any license) are references to learn from and improve on, never copied.
9. Install review: the build ends with a review of install, update and setup for both the Mac app and the browser extension, including the problems seen on the second Mac on 2026-12-07 (3-minute Load unpacked stall, version-pinned node path, settings lost when the folder moves, speech key, no Firefox in setup, red Agent connection). Whether Familiar also becomes a Claude Code plugin is one option that review weighs.
10. Order: design round (first tests permission behavior of a signed menu bar app on this Mac), then a short round of questions on what the design leaves open, then the ultracode build and install review. Nothing is built before the owner approves the design.

## Round 3 (the owner, 2026-12-07, after the design round; DESIGN.md recommended native-first)
11. Take-over default: no ask. The agent takes the real mouse and keyboard at once, with the indicator, the stop hotkey and the user-active guard; "ask first" is a setting.
12. Private macOS calls: the read-only responsibility_get_pid_responsible_for_pid check now (with its fallback). SkyLight background clicks decided after M0 measures public API reach.
13. Language: Rust everywhere (app, helper, MCP layer), via the objc2 crates. Menu bar menu in AppKit through objc2; settings and the permission walkthrough as a small local web page shown inside the app. DESIGN.md was written for Swift and must be updated to Rust before building. Update the browser product's ROADMAP to match.
14. The second Mac gets its own Apple Development certificate (Xcode account settings); each Mac builds and signs its own copy.
15. Day-one apps: the default list (TextEdit, Notes, Finder, Mail drafts only, Safari, Chrome, one Electron app, System Settings general panes) as a start.
16. MCP layer: our own code, tested against the official clients.
17. Browser-side integration lands on the Familiar branch mit (what the owner runs).
