import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  retryCoreBurst,
  retryCoreFetch,
} from "../src/lib/coreRefresh.ts";

describe("core refresh retry helpers", () => {
  it("retries transient failures and succeeds on a later attempt", async () => {
    let calls = 0;
    const delays: number[] = [];
    const result = await retryCoreFetch(
      async () => {
        calls += 1;
        if (calls < 3) {
          throw new Error("temporary IPC failure");
        }
        return { drivers: ["claude"] };
      },
      {
        attempts: 3,
        baseDelayMs: 50,
        sleep: async (delayMs) => {
          delays.push(delayMs);
        },
      },
    );

    assert.deepEqual(result, {
      ok: true,
      value: { drivers: ["claude"] },
      attempts: 3,
    });
    assert.equal(calls, 3);
    assert.deepEqual(delays, [50, 100]);
  });

  it("reports the last error instead of silently resolving stale data", async () => {
    let calls = 0;
    const result = await retryCoreFetch(
      async () => {
        calls += 1;
        throw new Error(`failure ${calls}`);
      },
      { attempts: 2, sleep: async () => {} },
    );

    assert.equal(calls, 2);
    assert.equal(result.ok, false);
    if (!result.ok) {
      assert.equal(String(result.error), "Error: failure 2");
      assert.equal(result.attempts, 2);
    }
  });

  it("recovers a transient drivers/settings race after starting the local daemon", async () => {
    let driverCalls = 0;
    let settingsCalls = 0;
    const outcome = await retryCoreBurst(
      {
        drivers: async () => {
          driverCalls += 1;
          if (driverCalls === 1) {
            throw new Error("pipe busy");
          }
          return {
            drivers: [{ kind: "claude", active: true }],
          };
        },
        settings: async () => {
          settingsCalls += 1;
          if (settingsCalls === 1) {
            throw new Error("pipe busy");
          }
          return { driver: { active: "claude", model: "sonnet", reason: "detected_cli" } };
        },
        sessions: async () => ({ sessions: [] }),
      },
      { attempts: 3, sleep: async () => {} },
    );

    assert.deepEqual(outcome.failures, []);
    assert.equal(driverCalls, 2);
    assert.equal(settingsCalls, 2);
    assert.deepEqual(outcome.values.drivers, {
      drivers: [{ kind: "claude", active: true }],
    });
    assert.deepEqual(outcome.values.settings, {
      driver: { active: "claude", model: "sonnet", reason: "detected_cli" },
    });
  });

  it("exposes persistent failures to the UI instead of leaving them empty", async () => {
    const outcome = await retryCoreBurst(
      {
        drivers: async () => {
          throw new Error("still offline");
        },
        settings: async () => ({ driver: { active: "claude" } }),
      },
      { attempts: 2, sleep: async () => {} },
    );

    assert.equal(outcome.failures.length, 1);
    assert.equal(outcome.failures[0].key, "drivers");
    assert.equal(outcome.failures[0].attempts, 2);
    assert.equal(String(outcome.failures[0].error), "Error: still offline");
    assert.deepEqual(outcome.values.settings, {
      driver: { active: "claude" },
    });
  });
});
