import { ErrorPanel } from "@halite/ui";
import type { Metadata } from "next";
import { Suspense } from "react";
import { JobLive } from "@/components/job-live";
import { NoJob } from "@/components/no-job";
import styles from "@/components/job-live.module.css";
import { jobDetail, me } from "@/lib/api";
import { jobTitle } from "@/lib/jobs";
import { tail } from "@/lib/output";

type Params = Promise<{ id: string }>;

const VALID = /^\d{1,18}$/;

/** The tab names the job (J-10): "Deploy v1.5.0 to vclubroom-prod · Halite Deploy". */
export async function generateMetadata({ params }: { params: Params }): Promise<Metadata> {
  const { id } = await params;
  if (!VALID.test(id)) return { title: "Not found" };
  const job = await jobDetail(id);
  if ("problem" in job) return { title: job.problem.code === "not_found" ? "Not found" : `Job ${id}` };
  return { title: jobTitle(job.data) };
}

/** CD-5: follow a deploy or rollback, understand the result, act on it. */
export default function JobPage({ params }: { params: Params }) {
  return (
    <Suspense fallback={<JobShell />}>
      <JobView params={params} />
    </Suspense>
  );
}

/**
 * CD-5's shell (J-11): the breadcrumb, the title and the status row as bones, then the "Output"
 * heading and the output box's frame; the data fills in.
 */
function JobShell() {
  return (
    <div role="status" aria-label="Loading the job">
      <div className={styles.shell}>
        <span className={`${styles.bone} ${styles.boneBack}`} />
        <span className={`${styles.bone} ${styles.boneTitle}`} />
        <span className={`${styles.bone} ${styles.boneStatus}`} />
        <span className={`${styles.bone} ${styles.boneDetails}`} />
      </div>
      <div className={styles.shellOutput}>
        <h2 className="title-section">Output</h2>
        <div className={styles.shellBox} />
      </div>
    </div>
  );
}

async function JobView({ params }: { params: Params }) {
  const { id } = await params;
  if (!VALID.test(id)) return <NoJob id={id} />;
  const [job, viewer] = await Promise.all([jobDetail(id), me()]);
  if ("problem" in job) {
    if (job.problem.code === "not_found") return <NoJob id={id} />;
    return <ErrorPanel title="Couldn't load the job" {...(job.problem.detail ? { message: job.problem.detail } : {})} />;
  }
  // The last 2,000 lines; the page polls for the rest while the job runs (L-1).
  const output = await tail(id);
  return (
    <JobLive
      initial={{ job: job.data, ...output }}
      now={Date.now()}
      {...("data" in viewer ? { viewer: viewer.data.login, role: viewer.data.role } : {})}
    />
  );
}
