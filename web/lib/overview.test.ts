import { describe, expect, it } from "vitest";
import { attentionDetail, runningDetail, serversLine } from "./overview-copy";

describe("the overview's words (CD-2)", () => {
  const s = (online: boolean, revoked = false) => ({ online, revoked });
  it("counts servers in words, revoked first, and leaves a zero revoked count out", () => {
    expect(serversLine([s(true), s(true), s(false)])).toBe("3 servers: 2 online, 1 offline.");
    expect(serversLine([s(true), s(false), s(false, true), s(true, true)])).toBe("4 servers: 1 online, 1 offline, 2 revoked.");
    expect(serversLine([s(true)])).toBe("1 server: 1 online, 0 offline.");
  });

  it("says why a job needs attention, then what's live", () => {
    const failed = { state: "failed" as const, message: "Health check timed out after 60 s", version: "v2.0.0", project: "vclubroom-prod" };
    expect(attentionDetail(failed, "v1.4.2")).toBe("Health check timed out after 60 s. v1.4.2 is still live.");
    expect(attentionDetail(failed, "v2.0.0")).toBe("Health check timed out after 60 s. vclubroom-prod is now running v2.0.0.");
    expect(attentionDetail({ ...failed, message: null }, null)).toBe("The deploy failed.");
    expect(attentionDetail({ ...failed, state: "lost" }, "v1.4.2")).toBe("The server disconnected during the job.");
  });

  it("says how long a job has run, or what it waits for", () => {
    const job = { state: "running" as const, started_at: 1_000, project: "vclubroom-qa", by: "ana-r" };
    expect(runningDetail(job, 1_072_000)).toBe("Running for 1 min 12 s · by ana-r");
    expect(runningDetail({ ...job, state: "sent" }, 1_072_000)).toBe("Waiting for vclubroom-qa · by ana-r");
  });
});
