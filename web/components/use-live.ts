"use client";

import { useEffect, useRef, useState } from "react";
import { nextDelay } from "@/lib/live";

/**
 * Keeps data live by asking again (pattern 4b, until the API has events): every 5 s while the tab
 * is visible, at once when it becomes visible or the connection comes back. `tick` resolves to
 * true when it got fresh data; after a failure it retries at once, then after 5, 10, 30 and 60 s.
 * Returns whether updates are paused (the last try failed). `active` false stops it (a finished
 * job never changes).
 */
export function useLive(tick: () => Promise<boolean>, active = true): boolean {
  const [paused, setPaused] = useState(false);
  const latest = useRef(tick);
  latest.current = tick;
  useEffect(() => {
    if (!active) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let failures = 0;
    let stopped = false;
    let busy = false;
    const schedule = (ms: number) => {
      clearTimeout(timer);
      if (!stopped) timer = setTimeout(run, ms);
    };
    async function run() {
      if (stopped || busy) return;
      if (document.visibilityState === "hidden") return; // resumes on visibilitychange
      busy = true;
      const ok = await latest.current().catch(() => false);
      busy = false;
      if (stopped) return;
      failures = ok ? 0 : failures + 1;
      setPaused(!ok);
      schedule(nextDelay(failures));
    }
    const now = () => {
      if (document.visibilityState === "visible") schedule(0);
    };
    document.addEventListener("visibilitychange", now);
    window.addEventListener("online", now);
    schedule(nextDelay(0));
    return () => {
      stopped = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", now);
      window.removeEventListener("online", now);
    };
  }, [active]);
  return paused;
}
