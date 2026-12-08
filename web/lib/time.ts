/**
 * Relative time for recent events (voice rule 7): "just now", "3 min ago", "2 h ago",
 * "yesterday at 14:02", "7 Dec at 14:02", "7 Dec 2025". `timeZone` is the viewer's; the server
 * passes "UTC" and the browser corrects it (components/when.tsx).
 */
export function relative(at: number, now: number, timeZone?: string): string {
  const seconds = Math.max(0, Math.round(now / 1000 - at));
  if (seconds < 45) return "just now";
  if (seconds < 3600) return `${Math.max(1, Math.round(seconds / 60))} min ago`;
  const day = (t: number) => new Intl.DateTimeFormat("en-CA", { timeZone, year: "numeric", month: "2-digit", day: "2-digit" }).format(t);
  const clock = new Intl.DateTimeFormat("en-GB", { timeZone, hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(at * 1000);
  if (day(at * 1000) === day(now)) return `${Math.floor(seconds / 3600)} h ago`;
  if (day(at * 1000) === day(now - 86_400_000)) return `yesterday at ${clock}`;
  const year = (t: number) => new Intl.DateTimeFormat("en-GB", { timeZone, year: "numeric" }).format(t);
  const date = new Intl.DateTimeFormat("en-GB", { timeZone, day: "numeric", month: "short" }).format(at * 1000);
  return year(at * 1000) === year(now) ? `${date} at ${clock}` : `${date} ${year(at * 1000)}`;
}

/** The exact time and date, for hover and screen readers: "7 December 2026 at 14:02 GMT+1". */
export function exact(at: number, timeZone?: string): string {
  return new Intl.DateTimeFormat("en-GB", { timeZone, dateStyle: "long", timeStyle: "short" }).format(at * 1000) +
    " " +
    (new Intl.DateTimeFormat("en-GB", { timeZone, timeZoneName: "short" }).formatToParts(at * 1000).find((p) => p.type === "timeZoneName")?.value ?? "");
}

/**
 * An absolute time, for things that don't change (a finished job's start, a server's last
 * connection; CD-2, CD-5): "14:02" today, "7 Dec, 14:02" this year, "7 Dec 2025, 14:02" before.
 */
export function clock(at: number, now: number, timeZone?: string): string {
  const day = (t: number) => new Intl.DateTimeFormat("en-CA", { timeZone, year: "numeric", month: "2-digit", day: "2-digit" }).format(t);
  const time = new Intl.DateTimeFormat("en-GB", { timeZone, hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(at * 1000);
  if (day(at * 1000) === day(now)) return time;
  const year = (t: number) => new Intl.DateTimeFormat("en-GB", { timeZone, year: "numeric" }).format(t);
  const date = new Intl.DateTimeFormat("en-GB", { timeZone, day: "numeric", month: "short" }).format(at * 1000);
  return year(at * 1000) === year(now) ? `${date}, ${time}` : `${date} ${year(at * 1000)}, ${time}`;
}
