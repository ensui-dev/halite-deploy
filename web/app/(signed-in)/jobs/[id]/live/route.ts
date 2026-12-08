import type { ApiProblem } from "@halite/session";
import { api, apiSettings } from "@halite/session/next";
import { apiRequest } from "@halite/session";
import { cookies } from "next/headers";
import type { NextRequest } from "next/server";
import type { Api } from "@/lib/api";
import type { JobUpdate } from "@/lib/jobs";
import { earlier } from "@/lib/output";

const headers = { "Cache-Control": "private, no-store" };

/** The API's problem, as a status the page acts on: 401 sends it to sign-in, the rest pause updates. */
function refused(p: ApiProblem): Response {
  const status = p.kind === "signed-out" ? 401 : p.kind === "refused" ? p.status : 502;
  return Response.json({ code: p.code ?? p.kind }, { status, headers });
}

/**
 * The whole output as a file (pattern 7; L-1), streamed from the API's `log.txt` as it comes, so
 * it has every line, not just the ones the page holds. The API names it
 * (`deploy-v1.5.0-vclubroom-prod-42.log`).
 */
async function download(id: string): Promise<Response> {
  const s = apiSettings();
  const jar = await cookies();
  let raw: Response | undefined;
  // The API client reads JSON; for the file, keep its own response and stream that body.
  const r = await apiRequest(s, jar.get(s.cookieName)?.value, "GET", `/api/v1/jobs/${id}/log.txt`, {
    fetch: async (url, init) => {
      raw = await fetch(url, init);
      return raw.ok ? new Response("null", { status: raw.status }) : raw;
    },
  });
  if (!r.ok || !raw?.body) return r.ok ? Response.json({ code: "unavailable" }, { status: 502, headers }) : refused(r.problem);
  const disposition = raw.headers.get("content-disposition") ?? `attachment; filename="job-${id}.log"`;
  return new Response(raw.body, { headers: { ...headers, "Content-Type": "text/plain; charset=utf-8", "Content-Disposition": disposition } });
}

/**
 * The job page's live updates (pattern 4b): the API has no events for jobs yet, so the page polls
 * here every 5 seconds while it's visible. Read-only; it asks the API as the person viewing, like
 * the page itself, so the API decides what they may see. On the same path, which the tunnel sends
 * here: `?output=file` downloads the whole output, `?before_seq=` gives earlier lines.
 */
export async function GET(request: NextRequest, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const q = request.nextUrl.searchParams;
  if (!/^\d{1,18}$/.test(id)) return Response.json({ code: "not_found" }, { status: 404, headers });
  if (q.get("output") === "file") return download(id);
  const before = q.get("before_seq");
  if (before !== null) {
    const base = q.get("base") ?? "0";
    if (!/^\d{1,18}$/.test(before) || !/^-?\d{1,18}$/.test(base)) return Response.json({ code: "not_found" }, { status: 404, headers });
    const lines = await earlier(id, Number(before), Number(base));
    return lines ? Response.json({ lines }, { headers }) : Response.json({ code: "unavailable" }, { status: 502, headers });
  }
  const after = q.get("after_seq") ?? "-1";
  if (!/^-?\d{1,18}$/.test(after)) return Response.json({ code: "not_found" }, { status: 404, headers });
  const [job, output] = await Promise.all([
    api<Api["JobDetail"]>("GET", `/api/v1/jobs/${id}`),
    api<Api["LogLines"]>("GET", `/api/v1/jobs/${id}/log/lines?after_seq=${after}`),
  ]);
  if (!job.ok) return refused(job.problem);
  if (!output.ok) return refused(output.problem);
  return Response.json({ job: job.data, output: output.data } satisfies JobUpdate, { headers });
}
