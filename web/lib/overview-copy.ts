import type { Api } from "./api";
import { duration, sentence } from "./jobs";

/**
 * The servers line (CD-2): every server, revoked first, then online or offline among the rest.
 * A zero revoked count is left out: "3 servers: 2 online, 1 offline."
 */
export function serversLine(servers: readonly Pick<Api["Server"], "online" | "revoked">[]): string {
  const revoked = servers.filter((s) => s.revoked).length;
  const online = servers.filter((s) => !s.revoked && s.online).length;
  const offline = servers.length - revoked - online;
  const parts = [`${online} online`, `${offline} offline`];
  if (revoked) parts.push(`${revoked} revoked`);
  return `${servers.length === 1 ? "1 server" : `${servers.length} servers`}: ${parts.join(", ")}.`;
}

/**
 * A failed or lost job's detail under "Needs attention" (CD-2), before its time: the job's message
 * as a sentence, then what's live, as the job page says it.
 */
export function attentionDetail(job: Pick<Api["Job"], "state" | "message" | "version" | "project">, live: string | null | undefined): string {
  if (job.state === "lost") return "The server disconnected during the job.";
  const parts = job.message ? [sentence(job.message)] : ["The deploy failed."];
  if (live && live === job.version) parts.push(`${job.project} is now running ${live}.`);
  else if (live) parts.push(`${live} is still live.`);
  return parts.join(" ");
}

/** A job in progress under "Running now" (CD-2): "Running for 1 min 12 s · by ana-r", "Waiting for vclubroom-qa · by ana-r". */
export function runningDetail(job: Pick<Api["Job"], "state" | "started_at" | "project" | "by">, nowMs: number): string {
  const what = job.state === "running" ? `Running for ${duration(nowMs - job.started_at * 1000)}` : `Waiting for ${job.project}`;
  return `${what} · by ${job.by}`;
}
