"use client";

import { Button, ErrorPanel } from "@halite/ui";
import { useRouter } from "next/navigation";
import { useEffect, useRef, useSyncExternalStore, useTransition } from "react";
import { HOLE_RETRY_MS, holeError } from "@/lib/hole-error";
import type { HoleProblem } from "@/lib/overview";

const onlineNow = () => navigator.onLine;
const onlineOnServer = () => true;
function subscribeOnline(change: () => void) {
  window.addEventListener("online", change);
  window.addEventListener("offline", change);
  return () => {
    window.removeEventListener("online", change);
    window.removeEventListener("offline", change);
  };
}

/**
 * A hole that failed to load, said as pattern 4's kinds (E-1): can't reach and offline are calm,
 * a server error is danger with the server's `detail`. Try again asks the server for the page's
 * holes again (`router.refresh()`); it also happens by itself after 5, 10, 30 and 60 s while the
 * page is visible, and as soon as the browser is back online. Never announced again on a retry
 * that fails the same way: the panel stays as it was.
 */
export function HoleError({ problem }: { problem: HoleProblem }) {
  const router = useRouter();
  const [pending, start] = useTransition();
  const online = useSyncExternalStore(subscribeOnline, onlineNow, onlineOnServer);
  const tries = useRef(0);
  const retry = () => start(() => router.refresh());

  useEffect(() => {
    if (!online) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      clearTimeout(timer);
      if (document.visibilityState !== "visible") return;
      const wait = HOLE_RETRY_MS[Math.min(tries.current, HOLE_RETRY_MS.length - 1)] ?? 60_000;
      timer = setTimeout(() => {
        tries.current += 1;
        start(() => router.refresh());
        schedule();
      }, wait);
    };
    schedule();
    document.addEventListener("visibilitychange", schedule);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", schedule);
    };
  }, [online, router]);

  // Back online: load it at once.
  const wasOnline = useRef(online);
  useEffect(() => {
    if (online && !wasOnline.current) start(() => router.refresh());
    wasOnline.current = online;
  }, [online, router]);

  const copy = holeError(online ? problem : { kind: "offline" });
  return (
    <ErrorPanel
      title={copy.title}
      message={copy.message}
      tone={copy.tone}
      action={
        copy.retry ? (
          <Button size="compact" variant="secondary" onPress={retry} pending={pending} pendingLabel="Trying again…">
            Try again
          </Button>
        ) : (
          <span hidden />
        )
      }
    />
  );
}
