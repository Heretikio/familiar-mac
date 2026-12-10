#!/usr/bin/env node
// Runs the protocol tests: builds the helper and fm-testserver, then the
// official SDK client test and the pi-mcp client test (which skips with a
// message when pi is not installed). Exit code 0 only when both pass.

import { build } from "./_harness.mjs";

build();
let code = 0;
for (const name of ["sdk", "pi"]) {
  const mod = await import(`./${name}.test.mjs`);
  try {
    code |= await mod.main();
  } catch (err) {
    console.log(`FAIL ${name}: ${(err && err.stack) || err}`);
    code = 1;
  }
}
process.exitCode = code;
