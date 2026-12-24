import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  DAEMON_ALREADY_RUNNING_MESSAGE,
  RECONNECT_BASE_DELAY_MS,
  RECONNECT_MAX_DELAY_MS,
  isLocalDaemonStartSuccess,
  localDaemonResultKind,
  localDaemonResultMessage,
  nextReconnectDelayMs,
} from "../src/lib/connection.ts";

describe("desktop connection retry helpers", () => {
  it("backs off exponentially and caps the retry delay", () => {
    assert.equal(nextReconnectDelayMs(0), RECONNECT_BASE_DELAY_MS);
    assert.equal(nextReconnectDelayMs(1), 4000);
    assert.equal(nextReconnectDelayMs(2), 8000);
    assert.equal(nextReconnectDelayMs(3), 16000);
    assert.equal(nextReconnectDelayMs(4), RECONNECT_MAX_DELAY_MS);
    assert.equal(nextReconnectDelayMs(20), RECONNECT_MAX_DELAY_MS);
    assert.equal(nextReconnectDelayMs(1000), RECONNECT_MAX_DELAY_MS);
  });

  it("normalizes invalid or custom backoff inputs", () => {
    assert.equal(nextReconnectDelayMs(-3), RECONNECT_BASE_DELAY_MS);
    assert.equal(nextReconnectDelayMs(Number.NaN), RECONNECT_BASE_DELAY_MS);
    assert.equal(nextReconnectDelayMs(5, 500, 2000), 2000);
    assert.equal(nextReconnectDelayMs(0, 500, 2000), 500);
    assert.equal(nextReconnectDelayMs(2, 500, 500), 500);
    assert.equal(nextReconnectDelayMs(4, 0, 500), 0);
  });

  it("classifies local daemon start results for UI feedback", () => {
    assert.equal(isLocalDaemonStartSuccess({ status: "started" }), true);
    assert.equal(isLocalDaemonStartSuccess({ status: "already_running" }), true);
    assert.equal(isLocalDaemonStartSuccess({ status: "not_installed" }), false);
    assert.equal(isLocalDaemonStartSuccess({ status: "failed" }), false);
    assert.equal(isLocalDaemonStartSuccess({ status: "not_loopback" }), false);
    assert.equal(isLocalDaemonStartSuccess(null), false);

    assert.equal(localDaemonResultKind({ status: "started" }), "success");
    assert.equal(localDaemonResultKind({ status: "already_running" }), "success");
    assert.equal(localDaemonResultKind({ status: "not_installed" }), "info");
    assert.equal(localDaemonResultKind({ status: "failed" }), "error");
    assert.equal(localDaemonResultKind({ status: "not_loopback" }), "error");
    assert.equal(localDaemonResultKind(undefined), "error");
  });

  it("surfaces the dedicated already-running daemon message in UI feedback", () => {
    assert.equal(
      localDaemonResultMessage({
        error_code: "daemon_already_running",
        message: "raw log line",
      }),
      DAEMON_ALREADY_RUNNING_MESSAGE,
    );
    assert.equal(
      localDaemonResultMessage({
        error_code: "missing_driver",
        message: "Un autre message",
      }),
      "Un autre message",
    );
    assert.ok(
      DAEMON_ALREADY_RUNNING_MESSAGE.includes(
        "Un daemon Tacet tourne déjà pour cet utilisateur",
      ),
    );
  });
});
