import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  DAEMON_ALREADY_RUNNING_MESSAGE,
  HEALTH_MONITOR_DEFAULT_INTERVAL_MS,
  HEALTH_MONITOR_MAX_INTERVAL_MS,
  HEALTH_MONITOR_MIN_INTERVAL_MS,
  HealthMonitor,
  RECONNECT_BASE_DELAY_MS,
  RECONNECT_MAX_DELAY_MS,
  attemptDaemonRecovery,
  healthMonitorIntervalMs,
  isLocalDaemonStartSuccess,
  localDaemonResultKind,
  localDaemonResultMessage,
  nextReconnectDelayMs,
  shouldAutoRecoverLocalDaemon,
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

function fakeHealth(refreshHintSeconds?: number) {
  return {
    pid: 1,
    state: "ready",
    state_label: "Prêt",
    started_at: "now",
    last_turn_at: "jamais",
    turns_completed: 0,
    turns_failed: 0,
    scheduler_enabled_jobs: 0,
    scheduler_next_due_at: "aucune",
    scheduler_last_run: "jamais",
    scheduler_limits: "0 tours / 0 tokens",
    ...(refreshHintSeconds !== undefined
      ? { refresh_hint_seconds: refreshHintSeconds }
      : {}),
  };
}

describe("connected health surveillance helpers", () => {
  it("bounds the health monitoring interval using refresh_hint_seconds", () => {
    assert.equal(healthMonitorIntervalMs(15), 15000);
    assert.equal(healthMonitorIntervalMs(2.5), 2500);
    assert.equal(healthMonitorIntervalMs(0.1), HEALTH_MONITOR_MIN_INTERVAL_MS);
    assert.equal(healthMonitorIntervalMs(600), HEALTH_MONITOR_MAX_INTERVAL_MS);
    assert.equal(
      healthMonitorIntervalMs(undefined),
      HEALTH_MONITOR_DEFAULT_INTERVAL_MS,
    );
    assert.equal(
      healthMonitorIntervalMs(0),
      HEALTH_MONITOR_DEFAULT_INTERVAL_MS,
    );
    assert.equal(
      healthMonitorIntervalMs(Number.NaN),
      HEALTH_MONITOR_DEFAULT_INTERVAL_MS,
    );
  });

  it("schedules health probes at the bounded hint and cleans up on stop", async () => {
    const scheduled: Array<{ callback: () => void | Promise<void>; delay: number }> =
      [];
    const cancelled: unknown[] = [];
    const seen: unknown[] = [];
    let failures = 0;
    let fetchCount = 0;
    const monitor = new HealthMonitor({
      fetchHealth: async () => {
        fetchCount += 1;
        return fakeHealth(10);
      },
      onHealth: (health) => seen.push(health),
      onFailure: () => {
        failures += 1;
      },
      initialHealth: fakeHealth(5),
      schedule: (callback, delay) => {
        scheduled.push({ callback, delay });
        return scheduled.length;
      },
      cancel: (handle) => cancelled.push(handle),
    });

    monitor.start();
    assert.equal(scheduled.length, 1);
    assert.equal(scheduled[0].delay, 5000);

    await scheduled[0].callback();
    assert.equal(fetchCount, 1);
    assert.equal(seen.length, 1);
    assert.equal(scheduled.length, 2);
    assert.equal(scheduled[1].delay, 10000);
    assert.equal(failures, 0);

    monitor.stop();
    assert.deepEqual(cancelled, [2]);
  });

  it("prevents overlapping health requests", async () => {
    let resolveFetch: ((value: ReturnType<typeof fakeHealth>) => void) | null =
      null;
    let fetchCount = 0;
    const callbacks: Array<() => void | Promise<void>> = [];
    const monitor = new HealthMonitor({
      fetchHealth: () => {
        fetchCount += 1;
        return new Promise((resolve) => {
          resolveFetch = resolve;
        });
      },
      onHealth: () => {},
      onFailure: () => {},
      schedule: (callback) => {
        callbacks.push(callback);
        return callbacks.length;
      },
      cancel: () => {},
    });
    monitor.start();
    assert.equal(callbacks.length, 1);

    const first = callbacks[0]();
    const second = monitor.tick();
    assert.equal(fetchCount, 1);
    resolveFetch?.(fakeHealth(15));
    await Promise.all([first, second]);
    assert.equal(fetchCount, 1);
    assert.equal(callbacks.length, 2);
    monitor.stop();
  });

  it("transitions offline once on health failure without rescheduling", async () => {
    let failures = 0;
    let schedules = 0;
    let fetchAttempts = 0;
    const monitor = new HealthMonitor({
      fetchHealth: async () => {
        fetchAttempts += 1;
        throw new Error("daemon down");
      },
      onHealth: () => {},
      onFailure: () => {
        failures += 1;
      },
      schedule: () => ++schedules,
      cancel: () => {},
    });
    monitor.start();
    await monitor.tick();
    assert.equal(fetchAttempts, 1);
    assert.equal(failures, 1);
    // The offline reconnect effect takes over after onFailure; no timer left.
    assert.equal(schedules, 1);
    monitor.stop();
  });
});

describe("daemon recovery decisions", () => {
  const localDaemon = (overrides: Record<string, unknown> = {}) => ({
    status: "started",
    spawned: true,
    authenticated: true,
    binary_path: null,
    message: "Le serveur Tacet local a démarré.",
    ...overrides,
  });

  it("allows local daemon recovery only for desktop loopback targets", () => {
    const localAuth = { authenticated: true, mode: "local_ipc" };
    assert.equal(
      shouldAutoRecoverLocalDaemon({
        apiUrl: "http://127.0.0.1:7878",
        authStatus: { authenticated: false, mode: "none" },
        isDesktop: true,
      }),
      true,
    );
    assert.equal(
      shouldAutoRecoverLocalDaemon({
        apiUrl: "",
        authStatus: localAuth,
        isDesktop: true,
      }),
      true,
    );
    assert.equal(
      shouldAutoRecoverLocalDaemon({
        apiUrl: "https://vps.example.com",
        authStatus: { authenticated: true, mode: "paired" },
        isDesktop: true,
      }),
      false,
    );
    assert.equal(
      shouldAutoRecoverLocalDaemon({
        apiUrl: "http://127.0.0.1:7878",
        authStatus: localAuth,
        isDesktop: false,
      }),
      false,
    );
  });

  it("restarts the local daemon once, refreshes core data, and restarts live", async () => {
    let refreshCalls = 0;
    let startCalls = 0;
    let liveCalls = 0;
    const outcome = await attemptDaemonRecovery({
      refreshCore: async () => {
        refreshCalls += 1;
        return refreshCalls >= 2;
      },
      startLive: async () => {
        liveCalls += 1;
      },
      startLocalDaemon: async () => {
        startCalls += 1;
        return localDaemon();
      },
      canStartLocalDaemon: true,
    });
    assert.deepEqual(outcome, {
      connected: true,
      spawnedLocalDaemon: true,
      startedLive: true,
    });
    assert.equal(refreshCalls, 2);
    assert.equal(startCalls, 1);
    assert.equal(liveCalls, 1);
  });

  it("only retries health checks for remote targets and never spawns locally", async () => {
    let startCalls = 0;
    let liveCalls = 0;
    const outcome = await attemptDaemonRecovery({
      refreshCore: async () => false,
      startLive: async () => {
        liveCalls += 1;
      },
      startLocalDaemon: async () => {
        startCalls += 1;
        return localDaemon();
      },
      canStartLocalDaemon: false,
    });
    assert.deepEqual(outcome, {
      connected: false,
      spawnedLocalDaemon: false,
      startedLive: false,
    });
    assert.equal(startCalls, 0);
    assert.equal(liveCalls, 0);
  });

  it("handles already-running local daemons without reporting a new spawn", async () => {
    let startCalls = 0;
    let liveCalls = 0;
    let refreshCalls = 0;
    const outcome = await attemptDaemonRecovery({
      refreshCore: async () => {
        refreshCalls += 1;
        return refreshCalls === 2;
      },
      startLive: async () => {
        liveCalls += 1;
      },
      startLocalDaemon: async () => {
        startCalls += 1;
        return localDaemon({ status: "already_running", spawned: false });
      },
      canStartLocalDaemon: true,
    });
    assert.deepEqual(outcome, {
      connected: true,
      spawnedLocalDaemon: false,
      startedLive: true,
    });
    assert.equal(startCalls, 1);
    assert.equal(liveCalls, 1);
  });

  it("does not start live updates when local daemon recovery fails", async () => {
    let startCalls = 0;
    let liveCalls = 0;
    const outcome = await attemptDaemonRecovery({
      refreshCore: async () => false,
      startLive: async () => {
        liveCalls += 1;
      },
      startLocalDaemon: async () => {
        startCalls += 1;
        return localDaemon({ status: "failed", spawned: false });
      },
      canStartLocalDaemon: true,
    });
    assert.equal(outcome.connected, false);
    assert.equal(outcome.startedLive, false);
    assert.equal(startCalls, 1);
    assert.equal(liveCalls, 0);
  });

  it("recovers from a simple health retry without touching local daemon start", async () => {
    let startCalls = 0;
    let liveCalls = 0;
    const outcome = await attemptDaemonRecovery({
      refreshCore: async () => true,
      startLive: async () => {
        liveCalls += 1;
      },
      startLocalDaemon: async () => {
        startCalls += 1;
        return localDaemon();
      },
      canStartLocalDaemon: true,
    });
    assert.deepEqual(outcome, {
      connected: true,
      spawnedLocalDaemon: false,
      startedLive: true,
    });
    assert.equal(startCalls, 0);
    assert.equal(liveCalls, 1);
  });
});

