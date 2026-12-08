"use client";

import { useSyncExternalStore } from "react";
import { clock, exact, relative } from "@/lib/time";
import { TICK_MS } from "@/lib/live";

/**
 * The page's one clock (T-1): every time on the page reads it, and it ticks every 30 s while the
 * page is visible (at once when it shows again). Nothing is announced when it ticks.
 */
type Clock = { now: number; zone: string };
let current: Clock | null = null;
const listeners = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | undefined;

function tick() {
  current = { now: Date.now(), zone: current?.zone ?? Intl.DateTimeFormat().resolvedOptions().timeZone };
  for (const l of listeners) l();
}

function onVisibility() {
  clearInterval(timer);
  timer = undefined;
  if (document.visibilityState !== "visible") return;
  tick();
  timer = setInterval(tick, TICK_MS);
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  if (listeners.size === 1) {
    document.addEventListener("visibilitychange", onVisibility);
    if (document.visibilityState === "visible") timer = setInterval(tick, TICK_MS);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      document.removeEventListener("visibilitychange", onVisibility);
      clearInterval(timer);
      timer = undefined;
    }
  };
}

function snapshot(): Clock {
  if (!current) tick();
  return current as Clock;
}

/** The server (and the first render in the browser) writes UTC at the request's time. */
const onServer = (): Clock | null => null;

function useClock(now: number): Clock {
  return useSyncExternalStore(subscribe, snapshot, onServer) ?? { now, zone: "UTC" };
}

/**
 * A time, relative while recent ("3 min ago"), with the exact time and date on hover and for
 * screen readers (voice rule 7). The server writes it in UTC; once in the browser it's rewritten
 * in the viewer's own time zone and kept current by the page's clock (hence
 * suppressHydrationWarning).
 */
export function When({ at, now }: { at: number; now: number }) {
  const c = useClock(now);
  const text = relative(at, c.now, c.zone);
  const full = exact(at, c.zone);
  return (
    <time dateTime={new Date(at * 1000).toISOString()} title={full} aria-label={`${text}, ${full}`} suppressHydrationWarning>
      {text}
    </time>
  );
}

/** An absolute time ("14:02", "7 Dec, 14:02") in the viewer's zone, with the exact time on hover. */
export function ClockTime({ at, now }: { at: number; now: number }) {
  const c = useClock(now);
  const text = clock(at, c.now, c.zone);
  const full = exact(at, c.zone);
  return (
    <time dateTime={new Date(at * 1000).toISOString()} title={full} aria-label={full} suppressHydrationWarning>
      {text}
    </time>
  );
}
