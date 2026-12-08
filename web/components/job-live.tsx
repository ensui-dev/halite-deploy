"use client";

import { PageHeader, StatusGlyph } from "@halite/ui";
import { useState, useRef, type ReactNode } from "react";
import { ActionDialog } from "@/components/action-dialog";
import { TextLink } from "@/components/app-link";
import { JobTitle } from "@/components/job-title";
import { Output } from "@/components/output";
import { useLive } from "@/components/use-live";
import { ClockTime, When } from "@/components/when";
import { abandonJob, deployVersion, rollBack } from "@/lib/actions";
import type { Api } from "@/lib/api";
import { announcement, detailsLine, duration, inProgress, jobStatus, notStarted, resultPanel, type JobUpdate } from "@/lib/jobs";
import styles from "./job-live.module.css";

type Line = Api["LogLine"];
type Initial = { job: Api["JobDetail"]; lines: Line[]; base: number; nextSeq: number; done: boolean };

/** Output lines per API call: a full page means more is waiting. */
const PAGE = 1000;

/** Text with `backticks` around a program's name, set in `mono` (pattern 6: "`halite-host`"). */
function withCode(text: string): ReactNode {
  return text.split("`").map((part, i) =>
    i % 2 ? (
      <code key={i} className="mono">
        {part}
      </code>
    ) : (
      part
    ),
  );
}

/**
 * The job page's content (CD-5): the heading block (title, status row, details), the result
 * panel, the actions, and the output, kept up to date by polling while the job may still change,
 * or while another job holds the project (busy: Deploy again turns on when it ends). The status
 * text is the page's one live region, and it speaks only when the state changes.
 */
export function JobLive({ initial, viewer, role, now }: { initial: Initial; viewer?: string; role?: Api["RoleName"]; now: number }) {
  const [job, setJob] = useState(initial.job);
  const [lines, setLines] = useState(initial.lines);
  const [done, setDone] = useState(initial.done);
  const [said, setSaid] = useState("");
  const [clock, setClock] = useState(now);
  const cursor = useRef({ nextSeq: initial.nextSeq, state: initial.job.state, abandoned: initial.job.abandoned_by });
  const id = initial.job.id;
  const active = !done || inProgress(job.state) || job.running_job !== null;

  const paused = useLive(async () => {
    for (let i = 0; i < 5; i++) {
      const res = await fetch(`/jobs/${id}/live?after_seq=${cursor.current.nextSeq}`, { cache: "no-store" });
      if (res.status === 401) {
        window.location.assign("/login");
        return true;
      }
      if (!res.ok) return false;
      const update = (await res.json()) as JobUpdate;
      setClock(Date.now());
      if (update.output.lines.length) setLines((old) => [...old, ...update.output.lines]);
      if (update.job.state !== cursor.current.state || update.job.abandoned_by !== cursor.current.abandoned) setSaid(announcement(update.job));
      cursor.current = { nextSeq: update.output.next_seq, state: update.job.state, abandoned: update.job.abandoned_by };
      setJob(update.job);
      setDone(update.output.done);
      // A full page means more is waiting: ask again at once.
      if (update.output.lines.length < PAGE) break;
    }
    return true;
  }, active);

  const status = jobStatus(job.state, job.abandoned_by);
  const panel = resultPanel(job, viewer);
  const took = job.duration_ms !== null ? duration(job.duration_ms) : null;
  const deployer = role !== undefined && role !== "viewer";
  const fileHref = `/jobs/${id}/live?output=file`;

  // The status row (J-3): glyph and word, then who and when. A finished job's start is a clock
  // time (it never changes, J-12); nothing ran: no "started", no "took" (J-4).
  const when: ReactNode = notStarted(job.state) ? (
    <When at={job.started_at} now={now} />
  ) : job.state === "running" ? (
    `Running for ${duration(clock - job.started_at * 1000)}.`
  ) : job.state === "sent" ? (
    `Waiting for ${job.project}.`
  ) : inProgress(job.state) ? (
    <>
      started <When at={job.started_at} now={now} />
    </>
  ) : (
    <>
      started <ClockTime at={job.started_at} now={now} />
    </>
  );

  const earlier = async () => {
    const first = lines[0]?.seq;
    if (first === undefined) return false;
    const res = await fetch(`/jobs/${id}/live?before_seq=${first}&base=${initial.base}`, { cache: "no-store" }).catch(() => null);
    if (!res?.ok) return false;
    const { lines: older } = (await res.json()) as { lines: Line[] };
    setLines((old) => [...older.filter((l) => l.seq < (old[0]?.seq ?? Infinity)), ...old]);
    return true;
  };

  const actions = deployer ? <JobActions job={job} admin={role === "admin"} /> : null;
  return (
    <>
      <PageHeader
        title={<JobTitle job={job} />}
        back={{ href: `/projects/${encodeURIComponent(job.project)}`, label: job.project, reload: true }}
        meta={
          <div className={styles.meta}>
            <p className={styles.statusRow}>
              <span className={`${styles.word} label`}>
                <StatusGlyph kind={status.kind} />
                {status.word}
              </span>
              <span className={styles.muted}>
                by {job.by} · {when}
                {took && !notStarted(job.state) ? ` · took ${took}` : null}
              </span>
            </p>
            <p className={`${styles.details} caption`}>{detailsLine(job)}</p>
            {/* The page's one live region (pattern 6): empty until the state changes. */}
            <p className={styles.hidden} role="status">
              {said}
            </p>
          </div>
        }
      />

      {paused ? <p className={`${styles.paused} detail`}>Live updates paused; reconnecting.</p> : null}

      {panel ? (
        <div className={`${styles.panel} ${styles[panel.tone]}`}>
          <StatusGlyph kind={panel.glyph} />
          <p className={styles.panelText}>
            {panel.abandoned ? (
              <strong className={styles.first}>
                Abandoned by {panel.abandoned.by}
                {panel.abandoned.at ? (
                  <>
                    , <When at={panel.abandoned.at} now={now} />
                  </>
                ) : null}
                .
              </strong>
            ) : (
              <>
                <strong className={styles.first}>{withCode(panel.first)}</strong>
                {panel.rest ? <> {withCode(panel.rest)}</> : null}
              </>
            )}
          </p>
        </div>
      ) : null}

      <div className={`${styles.actions} ${panel ? "" : styles.actionsTight}`}>
        {actions}
        {lines.length ? (
          <a className={styles.quietLink} href={fileHref} download>
            Download output
          </a>
        ) : null}
      </div>

      <Output
        lines={lines}
        base={initial.base}
        hasEarlier={(lines[0]?.seq ?? initial.base) > initial.base}
        onEarlier={earlier}
        inProgress={inProgress(job.state)}
        lost={job.state === "lost"}
        project={job.project}
        fileHref={fileHref}
      />
    </>
  );
}

/**
 * What the person can do about a finished or lost job (pattern 6), the main one primary: after a
 * failure, roll back only when the job left a different version live, otherwise deploy again;
 * deploy again when nothing started (off while another job holds the project); abandon a lost
 * job (admins, a danger confirmation).
 */
function JobActions({ job, admin }: { job: Api["JobDetail"]; admin: boolean }) {
  const changed = job.live_after && job.live_before && job.live_after !== job.live_before;
  if (job.state === "lost") {
    return admin ? (
      <ActionDialog
        trigger="Abandon job…"
        triggerVariant="secondary"
        title={`Abandon job ${job.id} on ${job.project}?`}
        confirmLabel="Abandon job"
        pendingLabel="Abandoning…"
        variant="danger"
        run={(key) => abandonJob(job.id, key)}
      >
        <p>{job.project} is freed for new jobs. If the server reports later, its result is kept.</p>
      </ActionDialog>
    ) : null;
  }
  if (job.state === "failed" && changed && job.live_before) {
    const back = job.live_before;
    return (
      <ActionDialog
        trigger={`Roll back to ${back}…`}
        triggerVariant="primary"
        title={`Roll back ${job.project} from ${job.live_after ?? job.version} to ${back}?`}
        confirmLabel={`Roll back to ${back}`}
        pendingLabel="Rolling back…"
        run={(key) => rollBack(job.project, back, key)}
      >
        <p>
          The server restarts {job.project} with {back}. You can deploy {job.live_after ?? job.version} again afterwards.
        </p>
      </ActionDialog>
    );
  }
  if ((job.state === "failed" || notStarted(job.state)) && job.kind === "deploy" && job.version) {
    const blocking = job.running_job;
    return (
      <ActionDialog
        trigger="Deploy again…"
        triggerVariant="primary"
        unavailable={
          blocking === null
            ? undefined
            : {
                text: `Deploy is off while job ${blocking} is running.`,
                node: (
                  <>
                    Deploy is off while <TextLink href={`/jobs/${blocking}`}>job {blocking}</TextLink> is running.
                  </>
                ),
              }
        }
        title={`Deploy ${job.version} to ${job.project} again?`}
        confirmLabel={`Deploy ${job.version}`}
        pendingLabel={`Deploying ${job.version}…`}
        version={job.version}
        run={(key, ack) => deployVersion(job.project, job.version, key, ack)}
      >
        <p>
          {job.project} restarts with {job.version}. Requests may fail for a few seconds.
          {(job.live_after ?? job.live_before) ? ` You can roll back to ${job.live_after ?? job.live_before} afterwards.` : ""}
        </p>
      </ActionDialog>
    );
  }
  return null;
}
