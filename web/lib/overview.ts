import "server-only";
import type { ApiProblem } from "@halite/session";
import { me, read, type Api } from "./api";

/** How far back "Needs attention" looks for failed and lost jobs. */
const DAY_S = 24 * 60 * 60;

/** What the overview shows (CD-2), read in one go for the first paint and every live refresh. */
export type OverviewData = {
  projects: Api["ProjectSummary"][];
  /** Every server, revoked ones included (`revoked`), or null when they couldn't be read. */
  servers: Api["Server"][] | null;
  /** Failed and lost jobs from the last 24 h. */
  troubled: Api["Job"][];
  /** Jobs in progress (waiting or running). */
  running: Api["Job"][];
  admin: boolean;
  /** The server's clock when it was read (ms). */
  now: number;
};

/** A problem in pattern 4's terms, as a client component needs it. */
export type HoleProblem = { kind: ApiProblem["kind"]; detail?: string };

export type OverviewResult = { data: OverviewData } | { problem: HoleProblem };

export const problemOf = (p: ApiProblem): HoleProblem => (p.detail ? { kind: p.kind, detail: p.detail } : { kind: p.kind });

export async function loadOverview(): Promise<OverviewResult> {
  const [projects, servers, troubled, active, viewer] = await Promise.all([
    read<Api["ProjectSummary"][]>("/api/v1/projects"),
    read<Api["Server"][]>("/api/v1/servers?include_revoked=true"),
    read<Api["JobPage"]>("/api/v1/jobs?state=failed%2Clost"),
    read<Api["JobPage"]>("/api/v1/jobs?state=sent%2Crunning"),
    me(),
  ]);
  if ("problem" in projects) return { problem: problemOf(projects.problem) };
  const now = Date.now();
  return {
    data: {
      projects: projects.data,
      servers: "data" in servers ? servers.data : null,
      troubled: "data" in troubled ? troubled.data.items.filter((j) => j.started_at >= now / 1000 - DAY_S) : [],
      running: "data" in active ? active.data.items : [],
      admin: "data" in viewer && viewer.data.role === "admin",
      now,
    },
  };
}
