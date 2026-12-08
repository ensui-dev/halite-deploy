import { describe, expect, it } from "vitest";
import { duration, jobStatus, jobTitle } from "./jobs";
import { exact, relative } from "./time";

describe("jobs (pattern 6)", () => {
  it("titles a job by its action", () => {
    expect(jobTitle({ kind: "deploy", version: "v1.5.0", project: "vclubroom-prod" })).toBe("Deploy v1.5.0 to vclubroom-prod");
    expect(jobTitle({ kind: "rollback", version: "v1.4.1", project: "vclubroom-prod" })).toBe("Roll back vclubroom-prod to v1.4.1");
    // An older rollback, from before the API recorded its version.
    expect(jobTitle({ kind: "rollback", version: "", project: "vclubroom-prod" })).toBe("Roll back vclubroom-prod");
  });

  it("gives every state a glyph and word, and calls nothing-ran calm", () => {
    expect(jobStatus("rejected")).toEqual({ kind: "not-started", word: "Not started" });
    expect(jobStatus("busy")).toEqual({ kind: "not-started", word: "Not started" });
    expect(jobStatus("broken")).toEqual({ kind: "failed", word: "Broken" });
    expect(jobStatus("broken", "lee-m").word).toBe("Abandoned");
    expect(jobStatus("sent").word).toBe("Waiting");
  });

  it("writes durations as the voice rules do", () => {
    expect(duration(42_000)).toBe("42 s");
    expect(duration(190_000)).toBe("3 min 10 s");
    expect(duration(180_000)).toBe("3 min");
    expect(duration(3_900_000)).toBe("1 h 5 min");
  });
});

describe("time (voice rule 7)", () => {
  const now = Date.UTC(2026, 11, 7, 15, 0, 0);
  const at = (ms: number) => Math.floor(ms / 1000);
  it("is relative for recent events", () => {
    expect(relative(at(now - 10_000), now, "UTC")).toBe("just now");
    expect(relative(at(now - 180_000), now, "UTC")).toBe("3 min ago");
    expect(relative(at(now - 2 * 3_600_000), now, "UTC")).toBe("2 h ago");
    expect(relative(at(Date.UTC(2026, 11, 6, 14, 2)), now, "UTC")).toBe("yesterday at 14:02");
    expect(relative(at(Date.UTC(2026, 10, 30, 9, 5)), now, "UTC")).toBe("30 Nov at 09:05");
    expect(relative(at(Date.UTC(2025, 11, 7, 9, 5)), now, "UTC")).toBe("7 Dec 2025");
  });

  it("follows the viewer's time zone", () => {
    // 23:30 UTC on the 6th is 08:30 on the 7th in Tokyo, and "now" (15:00 UTC) is already the 8th there.
    expect(relative(at(Date.UTC(2026, 11, 6, 23, 30)), now, "Asia/Tokyo")).toBe("yesterday at 08:30");
    expect(relative(at(Date.UTC(2026, 11, 6, 23, 30)), now, "UTC")).toBe("yesterday at 23:30");
  });

  it("writes a finished thing's time as a clock time, with the date when not today", async () => {
    const { clock } = await import("./time");
    expect(clock(at(Date.UTC(2026, 11, 7, 12, 31)), now, "UTC")).toBe("12:31");
    expect(clock(at(Date.UTC(2026, 11, 6, 12, 31)), now, "UTC")).toBe("6 Dec, 12:31");
    expect(clock(at(Date.UTC(2025, 11, 7, 12, 31)), now, "UTC")).toBe("7 Dec 2025, 12:31");
  });

  it("gives the exact time with its zone", () => {
    expect(exact(at(Date.UTC(2026, 11, 7, 14, 2)), "UTC")).toBe("7 December 2026 at 14:02 UTC");
  });
});

describe("state filters (pattern 6's words)", () => {
  it("offers seven, with Not started covering refused and busy", async () => {
    const { STATE_FILTERS, filterStates } = await import("./jobs");
    expect(STATE_FILTERS.map((f) => f.label)).toEqual(["Waiting", "Running", "Lost", "Succeeded", "Failed", "Not started", "Broken or abandoned"]);
    expect(filterStates("not-started")).toEqual(["rejected", "busy"]);
    expect(filterStates("nonsense")).toBeUndefined();
  });
});
