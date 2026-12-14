// More jobs for the stand-in API: every state, long names, a 3,500-line output, a rollback with
// its version. Job pages 50 to 64 always answer; the lists use them once /__control/rich/on.
const now = Math.floor(Date.now() / 1000);
const job = (id, o) => ({
  id, project: "vclubroom-prod", kind: "deploy", version: "v1.5.0", state: "succeeded", by: "lee-m",
  started_at: now - 3600, finished_at: now - 3540, duration_ms: 60000, message: null, abandoned_by: null, abandoned_at: null, ...o,
});
export const richJobs = [
  job(61, { project: "vclubroom-qa", version: "v1.6.0-rc.1", state: "running", by: "ana-r", started_at: now - 72, finished_at: null, duration_ms: null }),
  job(60, { project: "vclubroom-production-eu-west-1-blue", version: "v12.40.3-rc.17+build.2026.12.08", state: "sent", by: "ana-r", started_at: now - 20, finished_at: null, duration_ms: null }),
  job(58, { started_at: now - 180, finished_at: now - 138, duration_ms: 42000 }),
  job(57, { kind: "rollback", version: "v1.4.1", started_at: now - 86400 - 3000, finished_at: now - 86400 - 2980, duration_ms: 20000 }),
  job(56, { project: "vclubroom-staging", state: "lost", started_at: now - 900, finished_at: null, duration_ms: null }),
  job(55, { project: "vclubroom-qa", state: "busy", started_at: now - 7200, finished_at: now - 7200, duration_ms: null }),
  job(54, { version: "v2.0.0", state: "failed", started_at: now - 7300, finished_at: now - 7236, duration_ms: 64000, message: "Health check timed out after 60 s" }),
  job(53, { project: "status-page", state: "rejected", started_at: now - 7400, finished_at: now - 7400, duration_ms: null, message: "project status-page isn't configured on this host" }),
  job(52, { project: "status-page", version: "v3.2.0", state: "broken", started_at: now - 90000, finished_at: now - 89000, duration_ms: null, message: "the host restarted", abandoned_by: "lee-m", abandoned_at: now - 180 }),
  job(51, { project: "status-page", version: "v3.2.0", state: "broken", started_at: now - 95000, finished_at: now - 94000, duration_ms: null, message: "the host restarted" }),
  job(50, { version: "v1.4.3", state: "failed", started_at: now - 100000, finished_at: now - 99940, duration_ms: 60000, message: "Health check timed out after 60 s" }),
];

const details = {
  61: { live_before: "v1.5.0", live_after: null, server: "vclubroom-qa-1", running_job: null },
  60: { live_before: "v12.40.2", live_after: null, server: "eu-west-1", running_job: null },
  58: { live_before: "v1.4.2", live_after: "v1.5.0", server: "vclubroom-prod-1", running_job: null },
  57: { live_before: "v1.4.2", live_after: "v1.4.1", server: "vclubroom-prod-1", running_job: null },
  56: { live_before: "v1.4.2", live_after: null, server: "vclubroom-staging-1", running_job: null },
  55: { live_before: "v1.5.0", live_after: null, server: "vclubroom-qa-1", running_job: 61 },
  54: { live_before: "v1.4.2", live_after: "v2.0.0", server: "vclubroom-prod-1", running_job: null },
  53: { live_before: "v3.1.0", live_after: null, server: "edge-1", running_job: null },
  52: { live_before: "v3.1.0", live_after: null, server: "edge-1", running_job: null },
  51: { live_before: "v3.1.0", live_after: null, server: "edge-1", running_job: null },
  50: { live_before: "v1.4.2", live_after: "v1.4.2", server: "vclubroom-prod-1", running_job: null },
};

/**
 * Job pages only (never in the lists): halite-host's other refusals (J-6), as the host words
 * them: a release candidate the project doesn't take, a script that couldn't start, a job the
 * host couldn't record. lee-m, who the stand-in signs in as, started them, so the panel leads
 * with "<title> didn't start." as for job 53 (pattern 6).
 */
const refusals = {
  62: job(62, { version: "v1.6.0-rc.1", state: "rejected", started_at: now - 600, finished_at: now - 600, duration_ms: null, message: "vclubroom-prod doesn't accept candidate versions such as v1.6.0-rc.1: release_candidates isn't set for it in the host's configuration" }),
  63: job(63, { state: "rejected", started_at: now - 500, finished_at: now - 500, duration_ms: null, message: "cannot start the script: Permission denied (os error 13)" }),
  64: job(64, { state: "rejected", started_at: now - 400, finished_at: now - 400, duration_ms: null, message: "the host can't record this job, so it won't run it: No space left on device (os error 28)" }),
};
const refusalDetail = { live_before: "v2.0.0", live_after: null, server: "vclubroom-prod-1", running_job: null };

export function richDetail(id) {
  if (refusals[id]) return { ...refusals[id], ...refusalDetail };
  const j = richJobs.find((x) => x.id === id);
  return j ? { ...j, ...details[id] } : undefined;
}

/** A job's whole output: job 54 has 3,500 lines with its error near the end. */
export function richLog(id) {
  if (id === 54) {
    return Array.from({ length: 3500 }, (_, i) => {
      const seq = i + 1;
      if (seq === 3400) return { seq, stream: "stderr", text: "Health check timed out after 60 s" };
      if (seq > 3400) return { seq, stream: "stdout", text: seq === 3500 ? "v2.0.0 is running (the health check never passed)" : `healthz: connection refused (attempt ${seq - 3400} of 100)` };
      return { seq, stream: "stdout", text: `step ${seq}: pulling layer sha256:${(seq * 2654435761 % 4294967296).toString(16).padStart(8, "0")} of registry.example.dev/vclubroom:2.0.0` };
    });
  }
  if (id === 61 || id === 60 || id === 56) return [{ seq: 1, stream: "stdout", text: "Pulling registry.example.dev/vclubroom" }];
  if (id === 63) return [{ seq: 1, stream: "stderr", text: "cannot start the script: Permission denied (os error 13)" }];
  if (id === 55 || id === 53 || id === 62 || id === 64) return [];
  return [
    { seq: 1, stream: "stdout", text: "Pulling registry.example.dev/vclubroom:1.5.0" },
    { seq: 2, stream: "stdout", text: "Pulled in 6.1 s" },
    { seq: 3, stream: "stdout", text: "v1.5.0 is live" },
  ];
}

export const richProjects = [
  { name: "vclubroom-prod", server: "vclubroom-prod-1", current_version: "v2.0.0", last_deploy: { job_id: 54, at: now - 7236, outcome: "failed" } },
  { name: "vclubroom-qa", server: "vclubroom-qa-1", current_version: "v1.5.0", last_deploy: { job_id: 61, at: now - 72, outcome: "running" } },
  { name: "vclubroom-staging", server: "vclubroom-staging-1", current_version: "v1.4.2", last_deploy: { job_id: 56, at: now - 900, outcome: "lost" } },
  { name: "vclubroom-production-eu-west-1-blue", server: "eu-west-1", current_version: "v12.40.2", last_deploy: { job_id: 60, at: now - 20, outcome: "sent" } },
  { name: "status-page", server: "edge-1", current_version: "v3.1.0", last_deploy: { job_id: 53, at: now - 7400, outcome: "rejected" } },
].map((p) => ({ display_name: null, description: null, timeout: null, pending_images: null, ...p }));
