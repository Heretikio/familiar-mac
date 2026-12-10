#!/usr/bin/env node
// familiar-mac mcp driven by the official MCP TypeScript SDK client (1.32.2)
// against fm-testserver on a scratch socket: connect and negotiate, list the
// tools with annotations (app up and app down; the count comes from
// `familiar-mac tools --json`), call the echo tool, an
// image result, an invalid call, progress, and a cancelled slow call that
// reaches the handler.
//
// Run: node tests/protocol/sdk.test.mjs   (or npm test in tests/protocol)

import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { HELPER, cleanup, expectedToolCount, finish, helperEnv, ok, scratch, section, startServer, until } from "./_harness.mjs";

const EM_DASH = String.fromCharCode(0x2014);

async function connect(dir, extra = {}) {
  const transport = new StdioClientTransport({
    command: HELPER,
    args: ["mcp"],
    env: helperEnv(dir, extra),
    cwd: dir,
    stderr: "pipe"
  });
  const client = new Client({ name: "familiar-mac-protocol-test", version: "0.0.0" });
  await client.connect(transport);
  return client;
}

function checkTools(tools, where) {
  const want = expectedToolCount();
  ok(tools.length === want, `${where}: ${want} tools listed (${tools.length})`);
  ok(tools.every((t) => t.name.startsWith("mac_")), `${where}: every name starts with mac_`);
  ok(
    tools.every((t) => typeof t.annotations?.readOnlyHint === "boolean"),
    `${where}: every tool has readOnlyHint`
  );
  const press = tools.find((t) => t.name === "mac_press");
  const read = tools.find((t) => t.name === "mac_read");
  ok(press?.annotations?.destructiveHint === true && press.annotations.readOnlyHint === false, `${where}: mac_press is destructive`);
  ok(read?.annotations?.readOnlyHint === true, `${where}: mac_read is read-only`);
  ok(tools.every((t) => t.inputSchema?.type === "object"), `${where}: every inputSchema is an object schema`);
  ok(!JSON.stringify(tools).includes(EM_DASH), `${where}: no em dash in the listed tools`);
}

export async function main() {
  const dir = scratch("sdk");
  section("the app down: the helper still comes up and lists its compiled tools");
  {
    const client = await connect(dir);
    ok(client.getServerVersion()?.name === "familiar-mac", "server name familiar-mac");
    ok((client.getInstructions() || "").startsWith("Familiar for Mac operates Mac apps"), "instructions are sent");
    ok(client.getServerCapabilities()?.tools?.listChanged === true, "tools capability with listChanged");
    checkTools((await client.listTools()).tools, "app down");
    await client.close();
  }

  const server = await startServer(dir);
  const client = await connect(dir);

  section("the app up: tools/list is relayed");
  checkTools((await client.listTools()).tools, "app up");
  ok(server.events().some((e) => e.event === "hello" && e.hello.kind === "mcp"), "the app received a hello");

  section("calls");
  {
    const r = await client.callTool({ name: "mac_find", arguments: { query: "hello" } });
    ok(!r.isError && r.content[0].text === 'echo {"query":"hello"}', `the echo tool answers (${r.content[0].text})`);
    const fixed = await client.callTool({ name: "mac_find", arguments: { query: "x", limit: "3", app: "TextEdit.app" } });
    ok(fixed.content[0].text === 'echo {"app":"TextEdit","limit":3,"query":"x"}', `arguments are repaired (${fixed.content[0].text})`);
    const bad = await client.callTool({ name: "mac_find", arguments: {} });
    ok(bad.isError === true && bad.content[0].text.startsWith("Error [invalid_args]: mac_find: query is required"), "an invalid call is invalid_args");
    ok(bad.content[0].text.includes("\nExample: "), "with an example");
    const img = await client.callTool({ name: "mac_open", arguments: { app: "TextEdit" } });
    ok(img.content[1]?.type === "image" && img.content[1].mimeType === "image/png", "an image block comes through");
  }

  section("progress");
  {
    const seen = [];
    const r = await client.callTool(
      { name: "mac_wait_for", arguments: { idle: true, timeout_s: 0.55 } },
      undefined,
      { onprogress: (p) => seen.push(p) }
    );
    ok(!r.isError && r.content[0].text === "waited 0.55 s", "the slow call finishes");
    ok(seen.length >= 2, `progress notifications arrive (${seen.length})`);
    ok(seen.every((p, i) => i === 0 || p.progress > seen[i - 1].progress), "progress only increases");
  }

  section("cancel");
  {
    const ac = new AbortController();
    const outcome = client
      .callTool({ name: "mac_wait_for", arguments: { timeout_s: 20 } }, undefined, { signal: ac.signal })
      .then(
        () => "finished",
        () => "aborted"
      );
    await until(() => server.events().some((e) => e.event === "call" && e.tool === "mac_wait_for" && e.args.timeout_s === 20), 10000, "the slow call");
    const t0 = Date.now();
    ac.abort();
    ok((await outcome) === "aborted", "the client sees its own cancel");
    await until(() => server.events().some((e) => e.event === "cancelled"), 10000, "the cancel at the handler");
    ok(Date.now() - t0 < 5000, "the cancel reached the handler's token");
    const r = await client.callTool({ name: "mac_find", arguments: { query: "after" } });
    ok(!r.isError, "the session goes on after a cancel");
  }

  await client.close();
  server.kill();
  cleanup(dir);
  return finish("sdk");
}

if (import.meta.url === `file://${process.argv[1]}`) {
  process.exitCode = await main();
}
