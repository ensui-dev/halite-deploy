import { describe, expect, it } from "vitest";
import type { Api } from "./api";
import { announcement, chainLine, detailsLine, hasActions, inProgress, logFileName, sentence, versionStatus } from "./jobs";
import { refusal, resultPanel } from "./result";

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
  it("says what a success left live, in one panel", () => {
    expect(resultPanel(base, "ana-r")).toEqual({ tone: "success", glyph: "succeeded", first: "Deployed v1.5.0.", rest: "vclubroom-prod is running it." });
    expect(resultPanel({ ...base, kind: "rollback", version: "v1.4.1", live_after: "v1.4.1" }, "ana-r")).toMatchObject({
      first: "Rolled back to v1.4.1.",
      rest: "vclubroom-prod is running v1.4.1.",
    });
  });

  it("says a failure kept the previous version live, unless the job left another one", () => {
    const failed = { ...base, state: "failed" as const, message: "Health check timed out after 60 s" };
    expect(resultPanel({ ...failed, live_after: "v1.4.2" }, "ana-r")).toEqual({
      tone: "danger",
      glyph: "failed",
      first: "Health check timed out after 60 s.",
      rest: "v1.4.2 is still live.",
    });
    expect(resultPanel(failed, "ana-r")?.rest).toBe("vclubroom-prod is now running v1.5.0.");
    expect(resultPanel({ ...failed, live_after: null }, "ana-r")?.rest).toBe("v1.4.2 is still live.");
  });

  it("tells the person who started it plainly that it didn't start, and others calmly", () => {
    const busy = { ...base, state: "busy" as const, live_after: null };
    expect(resultPanel(busy, "lee-m")).toEqual({
      tone: "calm",
      glyph: "not-started",
      first: "Deploy v1.5.0 didn't start.",
      rest: "Another job was running on vclubroom-prod, so nothing ran.",
    });
    expect(resultPanel(busy, "ana-r")).toEqual({ tone: "calm", glyph: "not-started", first: "Another job was running on vclubroom-prod, so nothing ran." });
    // The server refuses, not the project (J-6); halite-host's own reason reads as pattern 6.
    const refused = resultPanel({ ...busy, state: "rejected", message: "project vclubroom-prod isn't configured on this host" }, "ana-r");
    expect(refused).toMatchObject({
      first: "vclubroom-prod-1 refused: its `halite-host` doesn't manage this project.",
      rest: "Check `halite-host`'s config file on vclubroom-prod-1.",
    });
    expect(resultPanel({ ...busy, state: "rejected", message: "job 11 was already used for project blog" }, "ana-r")?.first).toBe("vclubroom-prod-1 refused: job 11 was already used for project blog.");
  });

  it("puts halite-host's setup refusals in pattern 6's words, and leaves the rest in the host's (J-6)", () => {
    const job = { server: "vclubroom-prod-1", project: "vclubroom-prod" };
    const busy = { ...base, state: "busy" as const, live_after: null };
    expect(refusal({ ...job, message: "vclubroom-prod doesn't accept candidate versions such as v1.6.0-rc.1: release_candidates isn't set for it in the host's configuration" })).toEqual([
      "vclubroom-prod-1 refused: vclubroom-prod doesn't take release candidates such as v1.6.0-rc.1.",
      "Set `release_candidates` for it in `halite-host`'s config file on vclubroom-prod-1.",
    ]);
    // The host's own error goes to the output, not the panel.
    expect(refusal({ ...job, message: "cannot start the script: Permission denied (os error 13)" })).toEqual([
      "vclubroom-prod-1 couldn't start vclubroom-prod's deploy script.",
      "Check its path and permissions in `halite-host`'s config file on vclubroom-prod-1.",
    ]);
    expect(refusal({ ...job, message: "the host can't record this job, so it won't run it: No space left on device (os error 28)" })).toEqual([
      "vclubroom-prod-1 couldn't record the job, so it didn't run it.",
      "Check the disk and `halite-host`'s state folder on vclubroom-prod-1.",
    ]);
    expect(refusal({ ...job, message: "project vclubroom-prod isn't configured on this host" })[0]).toBe("vclubroom-prod-1 refused: its `halite-host` doesn't manage this project.");
    // A fault, a lock error and a script's own exit-2 reason stay in the host's words.
    for (const message of ["job 11 was already used for project blog", "cannot use the lock file /var/lib/halite-host/locks/vclubroom-prod.lock: Permission denied (os error 13)", "✖ failed: tag not found"]) {
      expect(refusal({ ...job, message })[0]).toBe(`vclubroom-prod-1 refused: ${message.replace(/[.]?$/, ".")}`);
    }
    // In the starter's panel, all of them as job 53: the lead "<title> didn't start." (in label
    // weight), then the refusal sentence and its check line.
    const started = (message: string, version = "v1.5.0") => resultPanel({ ...busy, by: "lee-m", version, state: "rejected", message }, "lee-m");
    expect(started("vclubroom-prod doesn't accept candidate versions such as v1.6.0-rc.1: release_candidates isn't set for it in the host's configuration", "v1.6.0-rc.1")).toEqual({
      tone: "calm",
      glyph: "not-started",
      first: "Deploy v1.6.0-rc.1 didn't start.",
      rest: "vclubroom-prod-1 refused: vclubroom-prod doesn't take release candidates such as v1.6.0-rc.1. Set `release_candidates` for it in `halite-host`'s config file on vclubroom-prod-1.",
    });
    expect(started("cannot start the script: No such file or directory (os error 2)")).toMatchObject({
      first: "Deploy v1.5.0 didn't start.",
      rest: "vclubroom-prod-1 couldn't start vclubroom-prod's deploy script. Check its path and permissions in `halite-host`'s config file on vclubroom-prod-1.",
    });
    expect(started("the host can't record this job, so it won't run it: No space left on device (os error 28)")).toMatchObject({
      first: "Deploy v1.5.0 didn't start.",
      rest: "vclubroom-prod-1 couldn't record the job, so it didn't run it. Check the disk and `halite-host`'s state folder on vclubroom-prod-1.",
    });
    expect(started("project vclubroom-prod isn't configured on this host")).toMatchObject({
      first: "Deploy v1.5.0 didn't start.",
      rest: "vclubroom-prod-1 refused: its `halite-host` doesn't manage this project. Check `halite-host`'s config file on vclubroom-prod-1.",
    });
    expect(resultPanel({ ...busy, kind: "rollback", version: "v1.4.1" }, "lee-m")?.first).toBe("Roll back to v1.4.1 didn't start.");
  });

  it("explains lost and broken jobs, and leaves abandoned ones to the page", () => {
    expect(resultPanel({ ...base, state: "lost" }, "ana-r")).toMatchObject({ tone: "warning", first: "The server disconnected during the job." });
    expect(resultPanel({ ...base, state: "broken", message: "the host restarted" }, "ana-r")?.first).toBe("The job stopped and can't finish: the host restarted.");
    expect(resultPanel({ ...base, state: "broken", abandoned_by: "ana-r", abandoned_at: 5 }, "ana-r")?.abandoned).toEqual({ by: "ana-r", at: 5 });
    expect(resultPanel({ ...base, state: "running" }, "ana-r")).toBeNull();
  });

  it("writes the details line, with what's live when nothing ran (J-4)", () => {
    expect(detailsLine(base)).toBe("Job 42 · Live before: v1.4.2 · Live after: v1.5.0");
    expect(detailsLine({ ...base, state: "rejected", live_after: null })).toBe("Job 42 · Live: v1.4.2");
  });

  it("announces state changes only, with the job's title (T-3)", () => {
    expect(announcement({ ...base, state: "running" })).toBe("Deploy v1.5.0 to vclubroom-prod started");
    expect(announcement({ ...base, state: "failed", message: "health check timed out" })).toBe("Deploy v1.5.0 to vclubroom-prod failed: health check timed out");
    expect(announcement({ ...base, project: "status-page", version: "v3.2.0", state: "broken", message: "the host restarted" })).toBe(
      "Deploy v3.2.0 to status-page broke: the host restarted",
    );
    expect(announcement({ ...base, state: "lost" })).toBe("Deploy v1.5.0 to vclubroom-prod lost: the server disconnected");
    expect(announcement({ ...base, state: "broken", abandoned_by: "lee-m" })).toBe("Deploy v1.5.0 to vclubroom-prod abandoned by lee-m");
  });

  it("names the output file after the job, a rollback with its version (J-5)", () => {
    expect(logFileName(base)).toBe("deploy-v1.5.0-vclubroom-prod-42.log");
    expect(logFileName({ ...base, id: 53, kind: "rollback", version: "v1.4.1" })).toBe("rollback-v1.4.1-vclubroom-prod-53.log");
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

describe("hasActions (pattern 6)", () => {
  const job = { kind: "deploy" as const, version: "v1.5.0", live_before: "v1.4.2", live_after: "v1.4.2" };
  it("offers Deploy again or Roll back after a failure, and Deploy again when nothing started", () => {
    expect(hasActions({ ...job, state: "failed" }, false)).toBe(true);
    expect(hasActions({ ...job, state: "failed", kind: "rollback", live_after: "v1.5.0" }, false)).toBe(true);
    expect(hasActions({ ...job, state: "busy" }, false)).toBe(true);
    expect(hasActions({ ...job, state: "succeeded" }, true)).toBe(false);
  });
  it("offers Abandon on a lost job to admins only", () => {
    expect(hasActions({ ...job, state: "lost" }, true)).toBe(true);
    expect(hasActions({ ...job, state: "lost" }, false)).toBe(false);
  });
});
