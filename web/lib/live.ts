/** How often live data refreshes while the page is visible (pattern 4b; suite D42). */
export const EVERY_MS = 5_000;

/** Pattern 4b's retries after a failure: at once, then after 5, 10, 30 and 60 s, then every 60 s. */
const RETRY_MS = [0, 5_000, 10_000, 30_000, 60_000] as const;

/** The wait before the next try, after `failures` failures in a row (0: none, the normal pace). */
export function nextDelay(failures: number): number {
  if (failures <= 0) return EVERY_MS;
  return RETRY_MS[Math.min(failures - 1, RETRY_MS.length - 1)] ?? EVERY_MS;
}

/** How often relative times ("3 min ago") are brought up to date while the page is visible (T-1). */
export const TICK_MS = 30_000;
