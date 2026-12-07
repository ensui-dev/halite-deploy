import type { ApiProblem } from "@halite/session";
import { api } from "@halite/session/next";
import type { NextRequest } from "next/server";
import type { Api } from "@/lib/api";
import type { JobUpdate } from "@/lib/jobs";

const headers = { "Cache-Control": "private, no-store" };

/** The API's problem, as a status the page acts on: 401 sends it to sign-in, the rest pause updates. */
function refused(p: ApiProblem): Response {
  const status = p.kind === "signed-out" ? 401 : p.kind === "refused" ? p.status : 502;
  return Response.json({ code: p.code ?? p.kind }, { status, headers });
}

/**
 * The job page's live updates (pattern 4b): the API has no events for jobs yet, so the page polls
 * here every 5 seconds while it's visible. Read-only; it asks the API as the person viewing, like
 * the page itself, so the API decides what they may see.
 */
export async function GET(request: NextRequest, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const after = request.nextUrl.searchParams.get("after_seq") ?? "-1";
  if (!/^\d{1,18}$/.test(id) || !/^-?\d{1,18}$/.test(after)) {
    return Response.json({ code: "not_found" }, { status: 404, headers });
  }
  const [job, output] = await Promise.all([
    api<Api["JobDetail"]>("GET", `/api/v1/jobs/${id}`),
    api<Api["LogLines"]>("GET", `/api/v1/jobs/${id}/log/lines?after_seq=${after}`),
  ]);
  if (!job.ok) return refused(job.problem);
  if (!output.ok) return refused(output.problem);
  return Response.json({ job: job.data, output: output.data } satisfies JobUpdate, { headers });
}
