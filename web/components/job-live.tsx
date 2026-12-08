"use client";

import { PageHeader, Section, Status } from "@halite/ui";
import { useEffect, useRef, useState } from "react";
import { ActionDialog } from "@/components/action-dialog";
import { Output } from "@/components/output";
import { abandonJob, deployVersion, rollBack } from "@/lib/actions";
import { When } from "@/components/when";
import type { Api } from "@/lib/api";
import { announcement, duration, inProgress, jobStatus, jobTitle, logFileName, resultCopy, type JobUpdate } from "@/lib/jobs";
import styles from "./job-live.module.css";

type Initial = { job: Api["JobDetail"]; lines: Api["LogLine"][]; nextSeq: number; done: boolean };

/** How long to wait before polling again (pattern 4b): 5 s, and after failures 5, 10, 30 then 60 s. */
const EVERY_MS = 5_000;
const RETRY_MS = [0, 5_000, 10_000, 30_000, 60_000];

/**
 * The job page's content (CD-5): heading, result and output, kept up to date by polling while the
 * job may still change. The status text is the page's one live region, and it speaks only when
 * the state changes.
 */
export function JobLive({ initial, viewer, role, now }: { initial: Initial; viewer?: string; role?: Api["RoleName"]; now: number }) {
  const [job, setJob] = useState(initial.job);
  const [lines, setLines] = useState(initial.lines);
  const [paused, setPaused] = useState(false);
  const [said, setSaid] = useState("");
  const [clock, setClock] = useState(now);
  const cursor = useRef({ nextSeq: initial.nextSeq, done: initial.done, state: initial.job.state });

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let failures = 0;
    let stopped = false;
    const finished = () => cursor.current.done && !inProgress(cursor.current.state);
    const schedule = (ms: number) => {
      if (!stopped && !finished()) timer = setTimeout(poll, ms);
    };
    async function poll() {
      if (document.visibilityState === "hidden") return; // resumes on visibilitychange
      try {
        const res = await fetch(`/jobs/${initial.job.id}/live?after_seq=${cursor.current.nextSeq}`, { cache: "no-store" });
        if (res.status === 401) {
          window.location.assign("/login");
          return;
        }
        if (!res.ok) throw new Error(String(res.status));
        const update = (await res.json()) as JobUpdate;
        if (stopped) return;
        failures = 0;
        setPaused(false);
        setClock(Date.now());
        if (update.output.lines.length) setLines((old) => [...old, ...update.output.lines]);
        if (update.job.state !== cursor.current.state) setSaid(announcement(update.job));
        cursor.current = { nextSeq: update.output.next_seq, done: update.output.done, state: update.job.state };
        setJob(update.job);
        // A full page means more is waiting: ask again at once.
        schedule(update.output.lines.length >= 1000 ? 0 : EVERY_MS);
      } catch {
        if (stopped) return;
        failures += 1;
        setPaused(true);
        schedule(RETRY_MS[Math.min(failures, RETRY_MS.length - 1)] ?? EVERY_MS);
      }
    }
    const onVisible = () => {
      if (document.visibilityState === "visible") {
        clearTimeout(timer);
        void poll();
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    schedule(EVERY_MS);
    return () => {
      stopped = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [initial.job.id]);

  const title = jobTitle(job);
  const status = jobStatus(job.state, job.abandoned_by);
  const result = resultCopy(job, viewer);
  const running = job.state === "running";
  const took = job.duration_ms !== null ? duration(job.duration_ms) : null;
  const details = [`Job ${job.id}`];
  if (job.live_before) details.push(`Live before: ${job.live_before}`);
  if (job.live_after) details.push(`Live after: ${job.live_after}`);

  return (
    <>
      <PageHeader title={title} back={{ href: `/projects/${encodeURIComponent(job.project)}`, label: job.project, reload: true }} />
      <div className={styles.heading}>
        <Status
          kind={status.kind}
          word={status.word}
          {...(running ? { detail: `Running for ${duration((clock / 1000 - job.started_at) * 1000)}.` } : {})}
        />
        <p className="detail">
          by {job.by} · started <When at={job.started_at} now={now} />
          {took ? ` · took ${took}` : null}
        </p>
        <p className="detail">{details.join(" · ")}</p>
        {/* The page's one live region (pattern 6): empty until the state changes. */}
        <p className={styles.hidden} role="status">
          {said}
        </p>
      </div>

      {paused ? <p className={`${styles.paused} detail`}>Live updates paused; reconnecting.</p> : null}

      {result.title || result.lines.length || job.abandoned_by ? (
        <Section heading={result.title ?? "Result"} id="result">
          {result.lines.map((line) => (
            <p key={line} className="body">
              {line}
            </p>
          ))}
          {role && role !== "viewer" ? <JobActions job={job} admin={role === "admin"} /> : null}
          {job.abandoned_by ? (
            <p className="body">
              Abandoned by {job.abandoned_by}
              {job.abandoned_at ? (
                <>
                  , <When at={job.abandoned_at} now={now} />
                </>
              ) : null}
              .
            </p>
          ) : null}
        </Section>
      ) : null}

      <Section heading="Output" id="output">
        <Output lines={lines} running={inProgress(job.state)} fileName={logFileName(job)} />
      </Section>
    </>
  );
}

/**
 * What the person can do about a finished or lost job (pattern 6): after a failure, roll back
 * only when the job left a different version live, otherwise deploy again; deploy again when
 * nothing started; abandon a lost job (admins).
 */
function JobActions({ job, admin }: { job: Api["JobDetail"]; admin: boolean }) {
  const changed = job.live_after && job.live_before && job.live_after !== job.live_before;
  if (job.state === "lost" && admin) {
    return (
      <ActionDialog
        trigger="Abandon job…"
        title={`Abandon job ${job.id}?`}
        confirmLabel="Abandon job"
        pendingLabel="Abandoning…"
        variant="danger"
        run={(key) => abandonJob(job.id, key)}
      >
        <p>{job.project} is freed for new jobs. If the server reports later, its result is kept.</p>
      </ActionDialog>
    );
  }
  if (job.state === "failed" && changed && job.live_before) {
    const back = job.live_before;
    return (
      <ActionDialog
        trigger={`Roll back to ${back}…`}
        title={`Roll back ${job.project} from ${job.live_after ?? job.version} to ${back}?`}
        confirmLabel={`Roll back to ${back}`}
        pendingLabel="Rolling back…"
        run={(key) => rollBack(job.project, back, key)}
      >
        <p>The server restarts {job.project} with {back}.</p>
      </ActionDialog>
    );
  }
  if ((job.state === "failed" || job.state === "rejected" || job.state === "busy") && job.kind === "deploy" && job.version) {
    return (
      <ActionDialog
        trigger="Deploy again…"
        title={`Deploy ${job.version} to ${job.project} again?`}
        confirmLabel={`Deploy ${job.version}`}
        pendingLabel={`Deploying ${job.version}…`}
        version={job.version}
        run={(key, ack) => deployVersion(job.project, job.version, key, ack)}
      >
        <p>
          {job.project} restarts with {job.version}. Requests may fail for a few seconds.
          {job.live_after ?? job.live_before ? ` You can roll back to ${job.live_after ?? job.live_before} afterwards.` : ""}
        </p>
      </ActionDialog>
    );
  }
  return null;
}
