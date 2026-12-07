"use client";

import { useEffect, useState } from "react";
import { exact, relative } from "@/lib/time";

/**
 * A time, relative while recent ("3 min ago"), with the exact time and date on hover and for
 * screen readers (voice rule 7). The server writes it in UTC; once in the browser it's rewritten
 * in the viewer's own time zone, so the text may change on load (hence suppressHydrationWarning).
 */
export function When({ at, now }: { at: number; now: number }) {
  const [zone, setZone] = useState<string>("UTC");
  useEffect(() => setZone(Intl.DateTimeFormat().resolvedOptions().timeZone), []);
  const text = relative(at, zone === "UTC" ? now : Date.now(), zone);
  const full = exact(at, zone);
  return (
    <time dateTime={new Date(at * 1000).toISOString()} title={full} aria-label={`${text}, ${full}`} suppressHydrationWarning>
      {text}
    </time>
  );
}
