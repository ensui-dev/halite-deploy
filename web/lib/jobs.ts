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
  return job.kind === "rollback"
    ? [{ text: "Roll back " }, { text: job.project, name: true }]
    : [{ text: "Deploy " }, { text: job.version, name: true }, { text: " to " }, { text: job.project, name: true }];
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

/** The output's file name (pattern 7): `deploy-v1.5.0-vclubroom-prod-42.log`. */
export function logFileName(job: Pick<Job, "id" | "kind" | "version" | "project">): string {
  const parts = job.kind === "rollback" ? ["rollback", job.project, job.id] : ["deploy", job.version, job.project, job.id];
  return `${parts.join("-").replace(/[^\w.-]+/g, "_")}.log`;
}

type Detail = Api["JobDetail"];

/** What the job page's poll gets (`/jobs/{id}/live`): the job, and its output after `after_seq`. */
export type JobUpdate = { job: Detail; output: Api["LogLines"] };

/**
 * What the job page says about the result (CD-5, pattern 6): an optional title, said plainly to
 * the person who started a job that didn't start, then sentences. Abandoned jobs are left to the
 * page, which writes the time.
 */
export function resultCopy(job: Detail, viewer: string | undefined): { title?: string; lines: string[] } {
  const live = job.live_after ?? job.live_before;
  switch (job.state) {
    case "sent":
      return { lines: [`Waiting for ${job.project}.`] };
    case "running":
      return { lines: [] };
    case "lost":
      return { lines: ["The server disconnected during the job. It reports the result when it reconnects."] };
    case "succeeded":
      return {
        lines: [
          job.kind === "rollback"
            ? `Rolled back. ${job.project} is running ${job.live_after ?? "the previous version"}.`
            : `Deployed ${job.version}. ${job.project} is running it.`,
        ],
      };
    case "failed": {
      const lines = job.message ? [sentence(job.message)] : [];
      if (job.live_after && job.live_before && job.live_after !== job.live_before) {
        lines.push(`${job.project} is now running ${job.live_after}.`);
      } else if (live) {
        lines.push(`${live} is still live.`);
      }
      return { lines };
    }
    case "rejected":
    case "busy": {
      const what = job.kind === "rollback" ? `Roll back ${job.project}` : `Deploy ${job.version}`;
      const reason =
        job.state === "busy"
          ? `Another job was running on ${job.project}, so nothing ran.`
          : `${job.project} refused${job.message ? `: ${sentence(job.message)}` : "."} Check halite-host's config file on its server.`;
      return job.by === viewer ? { title: `${what} didn't start`, lines: [reason] } : { lines: [reason] };
    }
    case "broken":
      return { lines: job.abandoned_by ? [] : [`The job stopped and can't finish${job.message ? `: ${sentence(job.message)}` : "."}`] };
  }
}

/** What the page's one live region says when a job's state changes (pattern 6), never otherwise. */
export function announcement(job: Pick<Job, "kind" | "version" | "project" | "state" | "message">): string {
  const title = jobTitle(job);
  switch (job.state) {
    case "sent":
      return `${title} is waiting`;
    case "running":
      return `${title} started`;
    case "lost":
      return `${title} lost`;
    case "succeeded":
      return `${title} succeeded`;
    case "failed":
      return job.message ? `${title} failed: ${job.message}` : `${title} failed`;
    case "rejected":
    case "busy":
      return `${title} didn't start`;
    case "broken":
      return `${title} broken`;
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
