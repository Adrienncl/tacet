export interface CoreRetryOptions {
  /** Maximum number of attempts per fetch (clamped to 1..5). */
  attempts?: number;
  /** Base delay in milliseconds between attempts (linear backoff). */
  baseDelayMs?: number;
  /** Injectable wait used by tests to avoid real timers. */
  sleep?: (delayMs: number) => Promise<void>;
}

export type CoreFetchResult<T> =
  | { ok: true; value: T; attempts: number }
  | { ok: false; error: unknown; attempts: number };

const DEFAULT_ATTEMPTS = 3;
const MAX_ATTEMPTS = 5;
const DEFAULT_BASE_DELAY_MS = 100;

function defaultSleep(delayMs: number): Promise<void> {
  return new Promise<void>((resolve) => {
    setTimeout(resolve, delayMs);
  });
}

/**
 * Runs one bounded fetch with retries so transient daemon/IPC races do not
 * leave the dashboard with stale empty data. Failures are always returned to
 * the caller instead of being swallowed.
 */
export async function retryCoreFetch<T>(
  load: () => Promise<T>,
  options: CoreRetryOptions = {},
): Promise<CoreFetchResult<T>> {
  const requestedAttempts = Number.isFinite(options.attempts)
    ? Math.trunc(options.attempts as number)
    : DEFAULT_ATTEMPTS;
  const attempts = Math.max(1, Math.min(MAX_ATTEMPTS, requestedAttempts));
  const baseDelayMs = Number.isFinite(options.baseDelayMs)
    ? Math.max(0, Math.trunc(options.baseDelayMs as number))
    : DEFAULT_BASE_DELAY_MS;
  const sleep = options.sleep ?? defaultSleep;

  let lastError: unknown;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      const value = await load();
      return { ok: true, value, attempts: attempt };
    } catch (error) {
      lastError = error;
      if (attempt < attempts) {
        await sleep(baseDelayMs * attempt);
      }
    }
  }
  return { ok: false, error: lastError, attempts };
}

export interface CoreBurstOutcome<
  T extends Record<string, () => Promise<unknown>>,
> {
  values: { [K in keyof T]?: Awaited<ReturnType<T[K]>> };
  failures: Array<{
    key: keyof T & string;
    error: unknown;
    attempts: number;
  }>;
}

/**
 * Fetches every core resource concurrently, retrying individual failures
 * without discarding successful siblings. All failures are reported back.
 */
export async function retryCoreBurst<
  T extends Record<string, () => Promise<unknown>>,
>(fetchers: T, options: CoreRetryOptions = {}): Promise<CoreBurstOutcome<T>> {
  const keys = Object.keys(fetchers) as Array<keyof T & string>;
  const results = await Promise.all(
    keys.map(async (key) => ({
      key,
      result: await retryCoreFetch(fetchers[key], options),
    })),
  );
  const values: { [K in keyof T]?: Awaited<ReturnType<T[K]>> } = {};
  const failures: CoreBurstOutcome<T>["failures"] = [];
  for (const { key, result } of results) {
    if (result.ok) {
      values[key] = result.value as Awaited<ReturnType<T[typeof key]>>;
    } else {
      failures.push({ key, error: result.error, attempts: result.attempts });
    }
  }
  return { values, failures };
}
