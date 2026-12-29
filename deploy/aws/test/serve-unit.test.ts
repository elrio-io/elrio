// The orchestrator's elrio-serve.service (ARCHITECTURE.md §14.7). Run with
// `pnpm test`; no AWS account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const unit = readFileSync(join(__dirname, "../scripts/elrio-serve.service"), "utf8");

test("restarting the server leaves runs going", () => {
  // elrio serve starts each run as a process of its own. By default systemd
  // stops every process the service started, runs included, when the
  // service restarts in an upgrade; with KillMode=process it stops only
  // elrio serve. That elrio serve itself leaves them going is proven by
  // crates/cli/tests/agent.rs#stopping_serve_does_not_stop_a_launched_run.
  const service = unit.slice(unit.indexOf("[Service]"), unit.indexOf("[Install]"));
  assert.match(service, /^KillMode=process$/m);
});
