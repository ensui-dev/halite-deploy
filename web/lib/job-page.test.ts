import { describe, expect, it } from "vitest";
import type { Api } from "./api";
import { announcement, chainLine, inProgress, logFileName, resultCopy, sentence, versionStatus } from "./jobs";

const base: Api["JobDetail"] = {
  id: 42,
  project: "vclubroom-prod",
  kind: "deploy",
  version: "v1.5.0",
  state: "succeeded",
  by: "lee-m",
  started_at: 1765100000,
  finished_at: 1765100042,
  duration_ms: 42000,
  message: null,
  abandoned_by: null,
  abandoned_at: null,
  live_before: "v1.4.2",
  live_after: "v1.5.0",
  server: "vclubroom-prod-1",
  running_job: null,
};

describe("the job page's copy (CD-5)", () => {
  it("says what a success left live", () => {
    expect(resultCopy(base, "dee").lines).toEqual(["Deployed v1.5.0. vclubroom-prod is running it."]);
    expect(resultCopy({ ...base, kind: "rollback", version: "", live_after: "v1.4.1" }, "dee").lines).toEqual([
      "Rolled back. vclubroom-prod is running v1.4.1.",
    ]);
  });

  it("says a failure kept the previous version live, unless the job left another one", () => {
    const failed = { ...base, state: "failed" as const, message: "Health check timed out after 60 s" };
    expect(resultCopy({ ...failed, live_after: "v1.4.2" }, "dee").lines).toEqual([
      "Health check timed out after 60 s.",
      "v1.4.2 is still live.",
    ]);
    expect(resultCopy(failed, "dee").lines).toEqual(["Health check timed out after 60 s.", "vclubroom-prod is now running v1.5.0."]);
    expect(resultCopy({ ...failed, live_after: null }, "dee").lines[1]).toBe("v1.4.2 is still live.");
  });

  it("tells the person who started it plainly that it didn't start, and others calmly", () => {
    const busy = { ...base, state: "busy" as const, live_after: null };
    expect(resultCopy(busy, "lee-m")).toEqual({
      title: "Deploy v1.5.0 didn't start",
      lines: ["Another job was running on vclubroom-prod, so nothing ran."],
    });
    expect(resultCopy(busy, "dee").title).toBeUndefined();
    const refused = resultCopy({ ...busy, state: "rejected", message: "it doesn't manage this project" }, "dee");
    expect(refused.lines[0]).toBe("vclubroom-prod refused: it doesn't manage this project. Check halite-host's config file on its server.");
  });

  it("explains lost and broken jobs", () => {
    expect(resultCopy({ ...base, state: "lost" }, "dee").lines[0]).toMatch(/^The server disconnected/);
    expect(resultCopy({ ...base, state: "broken", message: "the host restarted" }, "dee").lines).toEqual([
      "The job stopped and can't finish: the host restarted.",
    ]);
    expect(resultCopy({ ...base, state: "broken", abandoned_by: "dee" }, "dee").lines).toEqual([]);
  });

  it("announces state changes only, with the job's title", () => {
    expect(announcement({ ...base, state: "running" })).toBe("Deploy v1.5.0 to vclubroom-prod started");
    expect(announcement({ ...base, state: "failed", message: "health check timed out" })).toBe(
      "Deploy v1.5.0 to vclubroom-prod failed: health check timed out",
    );
  });

  it("names the output file after the job", () => {
    expect(logFileName(base)).toBe("deploy-v1.5.0-vclubroom-prod-42.log");
    expect(logFileName({ ...base, kind: "rollback", version: "" })).toBe("rollback-vclubroom-prod-42.log");
    expect(logFileName({ ...base, version: "v1/../x y" })).toBe("deploy-v1_.._x_y-vclubroom-prod-42.log");
  });

  it("knows which states may still change, and ends sentences", () => {
    expect(["sent", "running", "lost"].every((s) => inProgress(s as Api["JobState"]))).toBe(true);
    expect(inProgress("busy")).toBe(false);
    expect(sentence("done")).toBe("done.");
    expect(sentence("done!")).toBe("done!");
  });
});

describe("the project page's words (CD-4)", () => {
  const v = (version: string, major = false) => ({ version, candidate: false, published_at: null, major_from_current: major });
  const list = [v("v2.0.0", true), v("v1.5.0"), v("v1.4.2"), v("v1.4.1"), v("v1.3.0")];
  const statuses = list.map((x, i) => versionStatus(x, i, list, "v1.4.2", "v1.4.1"));

  it("marks live, previous, major and older versions, and leaves newer ones plain", () => {
    expect(statuses.map((s) => s?.word ?? null)).toEqual(["Major version", null, "Live", "Previous", "Older"]);
    expect(statuses[3]?.hint).toBe("Roll back returns to this version");
  });

  it("says where a project sits in its chain", () => {
    const promotion = { to: "shop-prod", chain: "shop" } as Api["Promotion"];
    expect(chainLine({ promoted_from: "shop-dev", promotion })).toBe("In the shop chain, after shop-dev and before shop-prod");
    expect(chainLine({ promoted_from: null, promotion })).toBe("First stage of the shop chain, before shop-prod");
    expect(chainLine({ promoted_from: "shop-qa", promotion: null })).toBe("Last stage of its chain, after shop-qa");
    expect(chainLine({ promoted_from: null, promotion: null })).toBeNull();
  });
});
