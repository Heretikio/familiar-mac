// Shared pieces of the protocol tests: where the binaries are, a scratch
// folder per test, fm-testserver on a scratch socket, the environment the
// helper runs with, and a small pass/fail reporter.

import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";

export const REPO = path.resolve(import.meta.dirname, "../..");
const BIN = path.join(REPO, "target", "debug");
export const HELPER = path.join(BIN, "familiar-mac");
export const TESTSERVER = path.join(BIN, "fm-testserver");

/** Builds the helper and fm-testserver (debug) so the tests run the current code. */
export function build() {
  const env = { ...process.env, PATH: `${os.homedir()}/.cargo/bin:${process.env.PATH}` };
  const r = spawnSync("cargo", ["build", "-q", "-p", "fm-helper", "-p", "fm-mcp", "--bins"], {
    cwd: REPO,
    env,
    stdio: "inherit"
  });
  if (r.status !== 0) throw new Error("cargo build failed");
}

/**
 * How many tools the helper lists, from its own `familiar-mac tools --json`
 * (11 in M1; it grows as M2 tools land), so no test pins a literal count.
 */
export function expectedToolCount() {
  const r = spawnSync(HELPER, ["tools", "--json"], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`familiar-mac tools --json failed: ${r.stderr || r.status}`);
  const tools = JSON.parse(r.stdout).tools;
  if (!Array.isArray(tools) || tools.length === 0) throw new Error("familiar-mac tools --json listed no tools");
  return tools.length;
}

/** A new folder for one test, under FM_TEST_SCRATCH when set, else the temp folder. */
export function scratch(name) {
  const base = process.env.FM_TEST_SCRATCH || os.tmpdir();
  const dir = fs.mkdtempSync(path.join(base, `fmp-${name}-`));
  if (path.join(dir, "mac.sock").length >= 100) throw new Error(`socket path too long under ${base}`);
  return dir;
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Polls `fn` until it returns something truthy, or fails after `ms`. */
export async function until(fn, ms = 10000, what = "condition") {
  const end = Date.now() + ms;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await sleep(10);
  }
}

function connects(sock) {
  return new Promise((resolve) => {
    const c = net.connect(sock);
    c.once("connect", () => {
      c.destroy();
      resolve(true);
    });
    c.once("error", () => resolve(false));
  });
}

/** Starts fm-testserver on `<dir>/mac.sock`; resolves once it accepts. */
export async function startServer(dir, extra = {}) {
  const sock = path.join(dir, "mac.sock");
  const log = path.join(dir, "server.log");
  const child = spawn(TESTSERVER, [], {
    env: { FAMILIAR_MAC_SOCK: sock, FM_TESTSERVER_LOG: log, FM_TESTSERVER_PROGRESS_MS: "100", ...extra },
    stdio: "ignore"
  });
  await until(() => connects(sock), 10000, "fm-testserver to listen");
  return {
    sock,
    log,
    events: () => events(log),
    kill: () => child.kill("SIGKILL")
  };
}

/** The JSON lines fm-testserver logged. */
export function events(log) {
  let text = "";
  try {
    text = fs.readFileSync(log, "utf8");
  } catch {
    return [];
  }
  return text
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l));
}

/** The helper's environment: scratch HOME, the scratch socket, a short start wait. */
export function helperEnv(dir, extra = {}) {
  return {
    PATH: "/usr/bin:/bin",
    HOME: dir,
    FAMILIAR_MAC_SOCK: path.join(dir, "mac.sock"),
    FAMILIAR_MAC_START_WAIT_MS: "3000",
    ...extra
  };
}

let failures = 0;
let passes = 0;

export function section(name) {
  console.log(`\n# ${name}`);
}

export function ok(cond, msg) {
  if (cond) {
    passes++;
    console.log(`ok   ${msg}`);
  } else {
    failures++;
    console.log(`FAIL ${msg}`);
  }
}

/** Prints the totals and returns the exit code. */
export function finish(name) {
  console.log(`\n${name}: ${passes} passed, ${failures} failed`);
  const code = failures ? 1 : 0;
  passes = 0;
  failures = 0;
  return code;
}

/** Removes a scratch folder this test made. */
export function cleanup(dir) {
  fs.rmSync(dir, { recursive: true, force: true });
}
