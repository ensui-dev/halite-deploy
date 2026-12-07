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
