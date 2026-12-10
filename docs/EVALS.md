# Agent evals (fm-eval)

How Familiar for Mac is measured with agents (DESIGN 15.4). The harness is the crate `crates/fm-eval`, run as `./familiar-mac eval <mode>` or `cargo run -p fm-eval -- <mode>`. Changes to shaping, tool descriptions and result formats are judged by these numbers.

## The tasks

25 task files in `crates/fm-eval/tasks/`, one JSON file each (`./familiar-mac eval list` prints them):

- 17 fixture tasks against Familiar Fixture: form fill, checkbox, pop-up pick, sheet cancel then save, alert, nested menu path, disabled menu item, an element that appears late (`mac_wait_for`), a label that changes, table row selection, context menu, table read; and the M2 ones: paging the 500-row table, a ref kept through the recreating table, keys into the Key Log (`mac_key`), window move and resize (`mac_window`), the form in one `mac_batch`.
- 8 tasks on other apps, for agent runs: TextEdit (write and save, format through menus), Finder (rename and move), Notes, Safari (a local form through the web tree), Chrome (fill a web form, then answer the native print-to-PDF dialog; run with and without the Familiar extension), one Electron app (Visual Studio Code by default) and one thin-tree app (the fixture's canvas window).

Each task has:

| Field | Meaning |
|---|---|
| `id`, `title` | The file name without `.json`, and a short title. |
| `group` | `fixture`, `textedit`, `finder`, `notes`, `safari`, `chrome`, `electron`, `thin`. The exit targets count `fixture` and `textedit`. |
| `app` | The app as `mac_context` names it. |
| `milestone` | 1 when M1 tools are enough, 2 when a tool or parameter arrives in M2. |
| `surfaces` | `mac`, plus `browser` when the familiar (browser) server's tools belong in the task. |
| `prompt` | What an agent is asked. `$EVAL_DIR` is the run's scratch folder. |
| `tools` | The tools a good run uses (`mac_*`, or `familiar.<tool>` for the browser server). |
| `script` | Scripted calls for offline and live runs: `tool`, `args`, `bind`, `expect`. |
| `checker` | The automatic checker (below). Every task has one. |
| `seed` | Files an agent run creates in `$EVAL_DIR` first (a path ending in `/` is a folder). |
| `live_only` | Why the script cannot be checked offline (it needs the real app). |
| `setup`, `notes` | What a run needs, and anything a reader should know. |

Script steps bind refs from a result line that contains a needle: `"bind": {"form": "w:Fixture Form"}` takes the first `w<n>` on that line, `"m:Submit"` the first `m<n>`. Later steps use `$form` in any string argument. `$app` is bound before the first step to this run's fixture as `pid:<n>` (the model's pid offline, the launched instance's pid live), and fixture scripts must target `"app": "$app"`, never the name: another Familiar Fixture on the Mac (a dev one in use, a leftover) would make a name ambiguous or the wrong target. The schema test enforces it. `expect` holds `error` (the step must fail with that code; by default it must not fail), `contains` and `absent`.

Checkers: `log` lists lines the fixture's JSONL log must contain, in order, each matched as a subset (`{"event": "value", "control": "form.name", "value": "Ada"}`); `log_absent` lines it must not contain; `answer_contains` texts the answer must contain (case-insensitive: for scripted runs any result text, for agent runs the agent's final message); `files` paths under `$EVAL_DIR` that must exist (or not) and what they contain.

The schema test (`cargo test -p fm-eval --test tasks`) parses all 25 files and checks: every `mac_` tool is in the table of DESIGN 6.2, a tool this build does not ship makes the task milestone 2, browser tools only in tasks with the browser surface, every task has a checker, fixture tasks have a script, target `$app` and check the log.

## Modes

### offline (no permission, no app)

```
FM_TEST_SCRATCH=<scratch folder> ./familiar-mac eval offline [-v] [--task <id>]...
```

Runs the scripted fixture tasks in process: `Engine<TimedAx, FakePlatform, FakeClock>` loaded with the fixture model in `crates/fm-eval/models/` (the snapshot `fixture.json` plus hooks in `src/model.rs` that imitate the fixture's form, lists, recreating table, dialogs, timing window, menus and window events). Every call goes through `ToolCall::parse`, the way the MCP layer hands calls to the engine. The hooks write the same JSONL lines as the real fixture, and a poller imitates the fixture's 100 ms value poller after each call, so the checkers read the same log format offline and live. Time is the FakeClock: the element that appears after 1.5 s and the slow button's timeout cost no real time.

A task that needs a tool or parameter missing from `fm_proto::tools::SHIPPED` is reported `skipped: <tool> not in this build` (`mac_read limit, offset not in this build` for parameters). When `mac_batch` is shipped, offline runs expand each batch into its steps (with a note), so each item is checked and counted. Tasks on other apps are `skipped: agent only`.

Output: one line per task (PASS, FAIL or SKIP with calls, result bytes, error codes, Verified and Unverifiable counts and FakeClock milliseconds), totals, and the JSON report `$FM_TEST_SCRATCH/fm-eval/offline-report.json`. Without `FM_TEST_SCRATCH` no file is written. `-v` prints every call and result. Exit code 0 when no task failed.

### live (needs the grant; start it on purpose)

```
FM_EVAL_LIVE=1 FM_TEST_SCRATCH=... ./familiar-mac eval live [--task <id>]... [--helper <path>] [--fixture <app>]
```

The same scripts through `familiar-mac call <tool> <json>` (the dev bundle's own helper by default, since the signed app accepts only its bundled helper) against the real Familiar Fixture (`target/bundle/dev/Familiar Fixture.app`, launched with `open -g -j -n` and `--menu-bar`, a fresh instance and log per task, targeted by its pid, and stopped (and waited for) before the next task starts), with one `FAMILIAR_SESSION` per task so refs carry between calls. A fixture that does not start fails that task only; the other tasks still run and the report is written. The checkers read the fixture's JSONL log, waiting up to 4 s for it to catch up. It needs the dev app running with its Accessibility grant: it asks first (`familiar-mac status --json`, which never starts the app), and when the app is down or reports no grant of its own, every task is skipped with that reason. Without `FM_EVAL_LIVE=1` it refuses with exit code 2 before reading anything. It never clicks, types, moves the mouse or activates an app.

### agent (headless Claude Code or pi)

```
./familiar-mac eval agent --runner claude --dry-run [--task <id>]...
./familiar-mac eval agent --runner pi --dry-run [--model chat]
FM_EVAL_LIVE=1 FM_TEST_SCRATCH=... ./familiar-mac eval agent --runner claude
```

- Claude Code: `CLAUDE_CONFIG_DIR=<scratch>/claude-config ENABLE_TOOL_SEARCH=false claude -p <prompt> --mcp-config <scratch>/mcp.json --strict-mcp-config --setting-sources project --tools "" --no-session-persistence --output-format stream-json --verbose --allowedTools mcp__familiar-mac mcp__familiar`. The config names only familiar-mac (the dev bundle's helper, with `FAMILIAR_SESSION=eval-<task>-<unix seconds>`) and familiar (the browser server). The scratch `CLAUDE_CONFIG_DIR` keeps Claude's own state (`.claude.json`, projects, sessions) out of HOME and leaves out the user's settings, permission allow-lists, hooks, plugins and CLAUDE.md; `--tools ""` removes every built-in tool (Bash, Edit, Write, Read and the rest), so only the Mac and browser tools can do a task, and with no ToolSearch the MCP tools load up front. Because the keychain login belongs to the real config folder, a real run authenticates from `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` (`claude setup-token` makes one) and refuses to start without either; the value is never printed.
- pi: `pi --agent-dir <scratch>/pi-agent --no-session --no-extensions --no-builtin-tools --provider llm-lan --model chat --mode json -p <prompt>`, with `PI_CODING_AGENT_DIR` set to the same folder, which holds its own `models.json` (an OpenAI-compatible gateway, `http://localhost:4000/v1` unless `FM_EVAL_LLM_BASE_URL` is set, `"apiKey": "$LLM_LAN_API_KEY"`: pi reads `$NAME` from the environment and sends any other value literally; the key is never printed) and `mcp.json` (the same two servers, direct exposure).

Each run of a task gets its own session (`eval-<task>-<unix seconds>`), so it never starts with an earlier run's refs and its audit log holds only its own lines. A fixture task's prompt names the fixture launched for it by pid (`"app": "pid:<n>"`); dry runs print the placeholder `$FIXTURE_PID`.

Every file goes under `$FM_TEST_SCRATCH/fm-eval/agent-<runner>/<task>/` (the per-user temp folder when `FM_TEST_SCRATCH` is not set); neither the harness nor the agents it starts write `~/.claude.json`, `~/.claude`, `~/.pi` or anything else under HOME. The familiar server's command comes from `FM_EVAL_FAMILIAR_CMD`, else from the `familiar` entry of `~/.pi/agent/mcp.json` (read only, command and args only); without either it is left out with a note. `FM_EVAL_LLM_BASE_URL` overrides the gateway URL.

`--dry-run` prints each task's files (with their JSON) and the command, and writes nothing. A real run needs `FM_EVAL_LIVE=1` (it drives the live app): it seeds `$EVAL_DIR`, launches a fresh fixture for fixture tasks, runs the agent with a 10 minute limit, saves the transcript, reads the app's audit log for the task's session, runs the checker, prints one line per task and the exit targets, and writes `agent-report.json`.

## Metrics

| Metric | Where it comes from | Meaning |
|---|---|---|
| success | the checker | The task's effect happened (fixture log, files, answer). Scripted runs also need every step's `expect` to hold. |
| tool calls | scripts; transcripts | Calls made. Agent runs also split them into Mac and browser calls. |
| tokens | transcripts | Input (with cache reads and writes) and output tokens, as the runner reports them. |
| wall time | the runner | Milliseconds per task. Offline this is FakeClock time, which counts the engine's waits (settle polls, `mac_wait_for`) without sleeping. |
| error codes | results | `Error [code]` of each failed call, in order. A scripted task may expect one (the disabled menu item). |
| Verified, Unverifiable, no change | results; the audit log | Verdict lines of action results; agent runs also count the audit log's `verdict` field per session. |
| screenshots used | transcripts | `mac_computer` (or the browser `computer`) calls with `screenshot` or `zoom`. M2 has no screenshots, so this is 0 until M3. |
| browser and Mac tool confusion | transcripts | Browser tools used in a task without the browser surface, plus `browser_ref` errors (a browser ref sent to a Mac tool). |
| result bytes | results | Bytes of result text returned to the agent; under pi this is what a local model has to read. |
| coordinate accuracy on windows over 1,568 pt | (M3) | Needs coordinate clicks and screenshots; not measured before M3. |

## Exit targets for M2

Over the fixture and TextEdit tasks of one agent run: Claude Code succeeds on at least 90%, the local model under pi on at least 70%, and over 80% of those tasks finish without a screenshot. `fm-eval agent` prints each as MET or MISS with the counts.

## Adding a task

Write `crates/fm-eval/tasks/<id>.json`, run `cargo test -p fm-eval` (the schema test) and `./familiar-mac eval offline --task <id> -v`. A fixture task that needs a control the model lacks gets it in `models/fixture.json` and, when it reacts, a hook in `src/model.rs` that logs the same line the real fixture logs (`crates/fm-fixture/src/log.rs`).

## Fixture log lines added for M2

`window` (`{"change": "moved" | "resized" | "minimized" | "deminiaturized" | "closed", "frame": [x, y, w, h]}` in whole points from the primary display's top-left, the origin AX and CG use), `key` from the Key Log text view (`form.keys`) in the form window (`{"key_code": 4, "chars": "h", "modifiers": ["shift"]}`), and `reload` for each reload of the recreating table (`{"reloads": 1, "rows": 6}`).

The Key Log is in the form window because pid-targeted keys go to the fixture's front window, and the fixture never makes a window key; the timing window is the one kept from being key (the Key Only button). The key task sends Tab rather than Return, which would press the form's default button.
