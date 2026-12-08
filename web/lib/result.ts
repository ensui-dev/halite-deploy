import type { StatusKind } from "@halite/ui";
import type { Api } from "./api";
import { sentence } from "./jobs";

// The job page's result panel (CD-5), apart from lib/jobs.ts so the other pages' scripts don't
// carry its copy.

type Detail = Api["JobDetail"];

/** A finished job's result panel (CD-5): its tone, glyph, first sentence (in `label` weight) and the rest. */
export type ResultPanel = {
  tone: "success" | "danger" | "warning" | "calm";
  glyph: StatusKind;
  /** Text in backticks is a program's name, set in `mono`: "Check `halite-host`'s config file". */
  first: string;
  rest?: string;
  /** An abandoned job: the page writes "Abandoned by lee-m, 3 min ago." with the time. */
  abandoned?: { by: string; at: number | null };
};

/**
 * What the job page says about the result (CD-5, pattern 6), or null while there's nothing to
 * say yet (waiting or running: the status row says it). The person who started a job that
 * didn't start is told plainly: "Deploy v1.5.0 didn't start."
 */
export function resultPanel(job: Detail, viewer: string | undefined): ResultPanel | null {
  const live = job.live_after ?? job.live_before;
  switch (job.state) {
    case "sent":
    case "running":
      return null;
    case "lost":
      return { tone: "warning", glyph: "lost", first: "The server disconnected during the job.", rest: "It reports the result when it reconnects." };
    case "succeeded":
      return job.kind === "rollback"
        ? { tone: "success", glyph: "succeeded", first: job.version ? `Rolled back to ${job.version}.` : "Rolled back.", rest: `${job.project} is running ${job.live_after ?? job.version ?? "the previous version"}.` }
        : { tone: "success", glyph: "succeeded", first: `Deployed ${job.version}.`, rest: `${job.project} is running it.` };
    case "failed": {
      const first = job.message ? sentence(job.message) : job.kind === "rollback" ? "The rollback failed." : "The deploy failed.";
      const changed = job.live_after && job.live_before && job.live_after !== job.live_before;
      const rest = changed ? `${job.project} is now running ${job.live_after}.` : live ? `${live} is still live.` : undefined;
      return rest ? { tone: "danger", glyph: "failed", first, rest } : { tone: "danger", glyph: "failed", first };
    }
    case "rejected":
    case "busy": {
      const reason =
        job.state === "busy"
          ? [`Another job was running on ${job.project}, so nothing ran.`]
          : refusal(job);
      if (job.by === viewer) {
        const what = job.kind === "rollback" ? (job.version ? `Roll back to ${job.version}` : `Roll back ${job.project}`) : `Deploy ${job.version}`;
        return { tone: "calm", glyph: "not-started", first: `${what} didn't start.`, rest: reason.join(" ") };
      }
      const [first = "", ...rest] = reason;
      return rest.length ? { tone: "calm", glyph: "not-started", first, rest: rest.join(" ") } : { tone: "calm", glyph: "not-started", first };
    }
    case "broken":
      return job.abandoned_by
        ? { tone: "danger", glyph: "failed", first: "", abandoned: { by: job.abandoned_by, at: job.abandoned_at } }
        : { tone: "danger", glyph: "failed", first: `The job stopped and can't finish${job.message ? `: ${sentence(job.message)}` : "."}` };
  }
}

const CONFIG = "`halite-host`'s config file";

/**
 * What the page says about a refused job, in sentences (pattern 6, J-6): the server refuses, not
 * the project. `halite-host`'s own reasons for a setup problem are put in pattern 6's words (the
 * design review's round 2 decisions); any other reason is the host's own, followed by where to
 * look. The host's error detail (an OS error, say) isn't shown here.
 */
export function refusal(job: Pick<Detail, "server" | "project" | "message">): string[] {
  const { server, project } = job;
  const message = (job.message ?? "").trim();
  if (/^project \S+ isn't configured on this host\.?$/.test(message)) {
    return [`${server} refused: its \`halite-host\` doesn't manage this project.`, `Check ${CONFIG} on ${server}.`];
  }
  const candidate = /^\S+ doesn't accept candidate versions such as (\S+): release_candidates isn't set for it in the host's configuration\.?$/.exec(message);
  if (candidate) {
    return [`${server} refused: ${project} doesn't take release candidates such as ${candidate[1]}.`, `Set \`release_candidates\` for it in ${CONFIG} on ${server}.`];
  }
  if (message.startsWith("cannot start the script")) {
    return [`${server} couldn't start ${project}'s deploy script.`, `Check its path and permissions in ${CONFIG} on ${server}.`];
  }
  if (message.startsWith("the host can't record this job")) {
    return [`${server} couldn't record the job, so it didn't run it.`, `Check the disk and \`halite-host\`'s state folder on ${server}.`];
  }
  return [`${server} refused${message ? `: ${sentence(message)}` : "."}`, `Check ${CONFIG} on ${server}.`];
}
