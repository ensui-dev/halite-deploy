import type { StatusKind } from "@halite/ui";
import type { Api } from "./api";

type Job = Api["Job"];
type JobState = Api["JobState"];

/** The job's title is its action, not its number (pattern 6): "Deploy v1.5.0 to vclubroom-prod". */
export function jobTitle(job: Pick<Job, "kind" | "version" | "project">): string {
  return titleParts(job)
    .map((p) => p.text)
    .join("");
}

/** The title in parts, the version and project marked as names (they're kept whole where they fit). */
export function titleParts(job: Pick<Job, "kind" | "version" | "project">): { text: string; name?: true }[] {
  // A rollback names the version it returns to (J-5); older rollbacks without one just the project.
  if (job.kind === "rollback") {
    return job.version
      ? [{ text: "Roll back " }, { text: job.project, name: true }, { text: " to " }, { text: job.version, name: true }]
      : [{ text: "Roll back " }, { text: job.project, name: true }];
  }
  return [{ text: "Deploy " }, { text: job.version, name: true }, { text: " to " }, { text: job.project, name: true }];
}

const STATES: Record<JobState, { kind: StatusKind; word: string }> = {
  sent: { kind: "waiting", word: "Waiting" },
  running: { kind: "running", word: "Running" },
  lost: { kind: "lost", word: "Lost" },
  succeeded: { kind: "succeeded", word: "Succeeded" },
  failed: { kind: "failed", word: "Failed" },
  rejected: { kind: "not-started", word: "Not started" },
  busy: { kind: "not-started", word: "Not started" },
  broken: { kind: "failed", word: "Broken" },
};

/** Glyph and word for a state (pattern 6). A broken job an admin gave up on is "Abandoned". */
export function jobStatus(state: JobState, abandonedBy?: string | null): { kind: StatusKind; word: string } {
  if (state === "broken" && abandonedBy) return { kind: "failed", word: "Abandoned" };
  return STATES[state];
}

/**
 * What filters offer: pattern 6's seven words, so "Not started" covers both refused and busy
 * (nothing ran either way). `states` is what the API's `state` filter takes, commas for several.
 */
export const STATE_FILTERS: readonly { value: string; label: string; states: readonly JobState[] }[] = [
  { value: "waiting", label: "Waiting", states: ["sent"] },
  { value: "running", label: "Running", states: ["running"] },
  { value: "lost", label: "Lost", states: ["lost"] },
  { value: "succeeded", label: "Succeeded", states: ["succeeded"] },
  { value: "failed", label: "Failed", states: ["failed"] },
  { value: "not-started", label: "Not started", states: ["rejected", "busy"] },
  { value: "broken", label: "Broken or abandoned", states: ["broken"] },
];

/** The states a filter value stands for, or undefined for no (or an unknown) filter. */
export function filterStates(value: string | undefined): readonly JobState[] | undefined {
  return STATE_FILTERS.find((f) => f.value === value)?.states;
}

/** A duration as the voice rules write it: "42 s", "3 min 10 s", "1 h 5 min". */
export function duration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s} s`;
  const min = Math.floor(s / 60);
  if (min < 60) return s % 60 ? `${min} min ${s % 60} s` : `${min} min`;
  const h = Math.floor(min / 60);
  return min % 60 ? `${h} h ${min % 60} min` : `${h} h`;
}

/** Whether a job may still change: waiting, running or lost (pattern 6's "in progress"). */
export function inProgress(state: JobState): boolean {
  return state === "sent" || state === "running" || state === "lost";
}

/** Text as a sentence: the server's messages don't always end with a full stop. */
export function sentence(text: string): string {
  const t = text.trim();
  return /[.!?…]$/.test(t) ? t : `${t}.`;
}

/** The output's file name (pattern 7): `deploy-v1.5.0-vclubroom-prod-42.log`, `rollback-v1.4.1-vclubroom-prod-53.log`. */
export function logFileName(job: Pick<Job, "id" | "kind" | "version" | "project">): string {
  const parts = [job.kind === "rollback" ? "rollback" : "deploy", job.version, job.project, job.id].filter((p) => p !== "");
  return `${parts.join("-").replace(/[^\w.-]+/g, "_")}.log`;
}

type Detail = Api["JobDetail"];

/** What the job page's poll gets (`/jobs/{id}/live`): the job, and its output after `after_seq`. */
export type JobUpdate = { job: Detail; output: Api["LogLines"] };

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

/** Nothing ran: rejected or busy (pattern 6's "Not started"). */
export function notStarted(state: JobState): boolean {
  return state === "rejected" || state === "busy";
}

/**
 * The job's details line (CD-5): "Job 54 · Live before: v1.4.2 · Live after: v2.0.0"; when nothing
 * ran, what's live: "Job 55 · Live: v1.4.2" (J-4).
 */
export function detailsLine(job: Pick<Detail, "id" | "state" | "live_before" | "live_after">): string {
  const parts = [`Job ${job.id}`];
  if (notStarted(job.state)) {
    if (job.live_before) parts.push(`Live: ${job.live_before}`);
  } else {
    if (job.live_before) parts.push(`Live before: ${job.live_before}`);
    if (job.live_after) parts.push(`Live after: ${job.live_after}`);
  }
  return parts.join(" · ");
}

/** What the page's one live region says when a job's state changes (pattern 6), never otherwise. */
export function announcement(job: Pick<Job, "kind" | "version" | "project" | "state" | "message" | "abandoned_by">): string {
  const title = jobTitle(job);
  switch (job.state) {
    case "sent":
      return `${title} is waiting`;
    case "running":
      return `${title} started`;
    case "lost":
      return `${title} lost: the server disconnected`;
    case "succeeded":
      return `${title} succeeded`;
    case "failed":
      return job.message ? `${title} failed: ${job.message}` : `${title} failed`;
    case "rejected":
    case "busy":
      return `${title} didn't start`;
    case "broken":
      if (job.abandoned_by) return `${title} abandoned by ${job.abandoned_by}`;
      return job.message ? `${title} broke: ${job.message}` : `${title} broke`;
  }
}

type Version = Api["VersionEntry"];

/**
 * A version's status on the project page (CD-4): "Live", "Previous" (where a rollback returns),
 * "Major version" (with a warning glyph), "Older" than live, or nothing for a newer one. The
 * registry lists newest first, so whatever comes after the live version is older.
 */
export function versionStatus(
  v: Version,
  index: number,
  versions: readonly Version[],
  live: string | null,
  rollbackTarget: string | null,
): { word: string; major?: boolean; hint?: string } | null {
  if (v.version === live) return { word: "Live" };
  if (v.version === rollbackTarget) return { word: "Previous", hint: "Roll back returns to this version" };
  if (v.major_from_current) return { word: "Major version", major: true };
  const liveAt = live === null ? -1 : versions.findIndex((x) => x.version === live);
  if (liveAt >= 0 && index > liveAt) return { word: "Older" };
  return null;
}

/** Where a project sits in its chain (pattern 15), or nothing outside one. */
export function chainLine(p: Pick<Api["Project"], "promoted_from" | "promotion">): string | null {
  const from = p.promoted_from;
  const next = p.promotion;
  if (from && next) return `In the ${next.chain} chain, after ${from} and before ${next.to}`;
  if (next) return `First stage of the ${next.chain} chain, before ${next.to}`;
  if (from) return `Last stage of its chain, after ${from}`;
  return null;
}

/** The major-version acknowledgement (CD-4). */
export function majorAcknowledgement(version: string): string {
  return `${version} is a new major version. I've checked its release notes and the review is done.`;
}

/** Whether a job page offers an action (pattern 6): see JobActions for which. */
export function hasActions(job: Pick<Api["JobDetail"], "state" | "kind" | "version" | "live_before" | "live_after">, admin: boolean): boolean {
  if (job.state === "lost") return admin;
  const changed = !!job.live_after && !!job.live_before && job.live_after !== job.live_before;
  if (job.state === "failed" && changed) return true;
  return (job.state === "failed" || notStarted(job.state)) && job.kind === "deploy" && !!job.version;
}
