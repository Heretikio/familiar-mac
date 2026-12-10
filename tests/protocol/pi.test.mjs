#!/usr/bin/env node
// familiar-mac mcp driven by pi's own MCP client (@earendil-works/pi-mcp),
// imported read only from the pi installed on this Mac, against
// fm-testserver on a scratch socket. When pi cannot be found the test is
// skipped with a message saying where it looked.
//
// Run: node tests/protocol/pi.test.mjs   (or npm test in tests/protocol)

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { HELPER, cleanup, expectedToolCount, finish, helperEnv, ok, scratch, section, startServer, until } from "./_harness.mjs";

/** pi-mcp's entry inside an installed pi, or null; `looked` collects where it looked. */
export function findPiMcp(looked = []) {
  const roots = [];
  if (process.env.PI_MCP_DIR) roots.push(process.env.PI_MCP_DIR);
  const which = spawnSync("/usr/bin/which", ["pi"], { encoding: "utf8" });
  if (which.status === 0 && which.stdout.trim()) {
    // The pi command is a link into its package; walk up to the package root.
    let dir = path.dirname(fs.realpathSync(which.stdout.trim()));
    for (let i = 0; i < 6; i++) {
      roots.push(path.join(dir, "node_modules", "@earendil-works", "pi-mcp"));
      dir = path.dirname(dir);
    }
  }
  const npmRoot = spawnSync("npm", ["root", "-g"], { encoding: "utf8" });
  if (npmRoot.status === 0 && npmRoot.stdout.trim()) {
    const g = npmRoot.stdout.trim();
    roots.push(path.join(g, "@earendil-works", "pi-mcp"));
    roots.push(path.join(g, "@earendil-works", "pi-coding-agent", "node_modules", "@earendil-works", "pi-mcp"));
  }
  for (const root of roots) {
    const entry = path.join(root, "dist", "index.js");
    looked.push(entry);
    if (fs.existsSync(entry)) {
      let version = "unknown";
      try {
        version = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8")).version;
      } catch {}
      return { entry, version };
    }
  }
  return null;
}

export async function main() {
  const looked = [];
  const found = findPiMcp(looked);
  if (!found) {
    console.log(`pi: skipped: pi's MCP client (@earendil-works/pi-mcp) was not found. Looked in:\n  ${looked.join("\n  ") || "(no pi on PATH and no global npm root)"}`);
    return 0;
  }
  console.log(`pi: using pi-mcp ${found.version} from ${found.entry} (read only)`);
  const { McpClient, StdioTransport } = await import(pathToFileURL(found.entry).href);

  const dir = scratch("pi");
  const server = await startServer(dir);
  const client = new McpClient({ name: "familiar-mac-protocol-test-pi", version: "0.0.0", requestTimeoutMs: 30000 });
  const transport = new StdioTransport({
    command: HELPER,
    args: ["mcp"],
    env: helperEnv(dir),
    inheritEnv: false,
    cwd: dir,
    stderr: "pipe"
  });

  section("connect");
  await client.connect(transport);
  ok(client.protocolVersion === "2025-11-25", `negotiated ${client.protocolVersion}`);
  ok(client.serverInfo?.name === "familiar-mac", "server name familiar-mac");
  ok((client.instructions || "").startsWith("Familiar for Mac operates Mac apps"), "instructions are sent");

  section("tools");
  const tools = await client.listTools();
  const want = expectedToolCount();
  ok(tools.length === want, `${want} tools listed (${tools.length})`);
  ok(tools.every((t) => typeof t.annotations?.readOnlyHint === "boolean"), "every tool has readOnlyHint");

  section("calls");
  const r = await client.callTool("mac_find", { query: "pi" });
  ok(!r.isError && r.content[0].text === 'echo {"query":"pi"}', `the echo tool answers (${r.content?.[0]?.text})`);

  section("progress");
  const seen = [];
  const slow = await client.callTool("mac_wait_for", { idle: true, timeout_s: 0.55 }, { onProgress: (p) => seen.push(p) });
  ok(!slow.isError, "the slow call finishes");
  ok(seen.length >= 2, `progress notifications arrive (${seen.length})`);

  section("cancel");
  const ac = new AbortController();
  const outcome = client.callTool("mac_wait_for", { timeout_s: 20 }, { signal: ac.signal }).then(
    () => "finished",
    () => "aborted"
  );
  await until(() => server.events().some((e) => e.event === "call" && e.tool === "mac_wait_for" && e.args.timeout_s === 20), 10000, "the slow call");
  ac.abort();
  ok((await outcome) === "aborted", "the client sees its own cancel");
  await until(() => server.events().some((e) => e.event === "cancelled"), 10000, "the cancel at the handler");
  ok(true, "the cancel reached the handler's token");

  await client.close();
  server.kill();
  cleanup(dir);
  return finish("pi");
}

if (import.meta.url === `file://${process.argv[1]}`) {
  process.exitCode = await main();
}
