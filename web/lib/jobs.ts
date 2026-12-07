import type { StatusKind } from "@halite/ui";
import type { Api } from "./api";

type Job = Api["Job"];
type JobState = Api["JobState"];

/** The job's title is its action, not its number (pattern 6): "Deploy v1.5.0 to vclubroom-prod". */
export function jobTitle(job: Pick<Job, "kind" | "version" | "project">): string {
  return job.kind === "rollback" ? `Roll back ${job.project}` : `Deploy ${job.version} to ${job.project}`;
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

/** The eight states in the order filters offer them, with their words. */
export const JOB_STATES: readonly { state: JobState; label: string }[] = [
  { state: "sent", label: "Waiting" },
  { state: "running", label: "Running" },
  { state: "lost", label: "Lost" },
  { state: "succeeded", label: "Succeeded" },
  { state: "failed", label: "Failed" },
  { state: "rejected", label: "Not started: refused" },
  { state: "busy", label: "Not started: busy" },
  { state: "broken", label: "Broken" },
];

export function isJobState(s: string | undefined): s is JobState {
  return s !== undefined && s in STATES;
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
