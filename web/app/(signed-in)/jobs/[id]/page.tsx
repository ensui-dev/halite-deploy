import { ErrorPanel, Skeleton } from "@halite/ui";
import type { Metadata } from "next";
import { notFound } from "next/navigation";
import { Suspense } from "react";
import { JobLive } from "@/components/job-live";
import { me, read, type Api } from "@/lib/api";

export const metadata: Metadata = { title: "Job" };

/** Output lines per API call (the API's own page size). */
const PAGE = 1000;

/** CD-5: follow a deploy or rollback, understand the result, act on it. */
export default function JobPage({ params }: { params: Promise<{ id: string }> }) {
  return (
    <Suspense fallback={<Skeleton lines={4} label="Loading the job" />}>
      <JobView params={params} />
    </Suspense>
  );
}

async function JobView({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  if (!/^\d{1,18}$/.test(id)) notFound();
  const [job, viewer] = await Promise.all([read<Api["JobDetail"]>(`/api/v1/jobs/${id}`), me()]);
  if ("problem" in job) {
    if (job.problem.code === "not_found") notFound();
    return <ErrorPanel title="Couldn't load the job" {...(job.problem.detail ? { message: job.problem.detail } : {})} />;
  }
  // The output so far, a page at a time; the page polls for the rest while the job runs.
  const lines: Api["LogLine"][] = [];
  let nextSeq = -1;
  let done = false;
  for (;;) {
    const page = await read<Api["LogLines"]>(`/api/v1/jobs/${id}/log/lines?after_seq=${nextSeq}`);
    if ("problem" in page) break;
    lines.push(...page.data.lines);
    nextSeq = page.data.next_seq;
    done = page.data.done;
    if (page.data.lines.length < PAGE) break;
  }
  return (
    <JobLive
      initial={{ job: job.data, lines, nextSeq, done }}
      now={Date.now()}
      {...("data" in viewer ? { viewer: viewer.data.login, role: viewer.data.role } : {})}
    />
  );
}
