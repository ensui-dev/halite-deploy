"use client";

import { EmptyState, Section } from "@halite/ui";
import { StatusGlyph } from "@/components/status";
import { useState } from "react";
import { AppLink, TextLink } from "@/components/app-link";
import { JobTitle } from "@/components/job-title";
import { Row, Rows } from "@/components/job-rows";
import table from "@/components/table.module.css";
import { useLive } from "@/components/use-live";
import { ClockTime, When } from "@/components/when";
import { inProgress, jobStatus } from "@/lib/jobs";
import type { Api } from "@/lib/api";
import type { OverviewData } from "@/lib/overview";
import { attentionDetail, runningDetail, serversLine } from "@/lib/overview-copy";
import { refreshOverview } from "@/lib/refresh";
import styles from "./overview.module.css";

/** At most this many projects on the overview, then "See all projects" (CD-2). */
const PROJECTS_SHOWN = 8;

/**
 * CD-2's holes, kept live (pattern 4b): the data is asked for again every 5 s while the tab is
 * visible and replaced in place, with no skeleton. A failed refresh keeps what's shown and says
 * "Live updates paused; reconnecting." above the first section.
 */
export function OverviewLive({ initial }: { initial: OverviewData }) {
  const [data, setData] = useState(initial);
  const paused = useLive(async () => {
    const r = await refreshOverview();
    if ("problem" in r) return false;
    setData(r.data);
    return true;
  });
  const { projects, servers, troubled, running, admin, now } = data;
  const pausedLine = paused ? <p className={`${styles.paused} detail`}>Live updates paused; reconnecting.</p> : null;

  if (projects.length === 0) {
    return (
      <>
        {pausedLine}
        <EmptyState
          title="No projects yet."
          {...(admin
            ? {
                action: (
                  <AppLink className={styles.primaryLink} href="/servers">
                    Add server
                  </AppLink>
                ),
              }
            : {})}
        >
          Projects appear once a server connects and lists them.
        </EmptyState>
      </>
    );
  }

  const live = new Map(projects.map((p) => [p.name, p.current_version]));
  const offline = (servers ?? []).filter((s) => !s.online && !s.revoked);
  return (
    <>
      {pausedLine}
      {troubled.length || offline.length ? (
        <Section heading="Needs attention" id="attention">
          <Rows>
            {troubled.map((j) => (
              <Row
                key={`job-${j.id}`}
                glyph={jobStatus(j.state).kind}
                href={`/jobs/${j.id}`}
                title={<JobTitle job={j} suffix={j.state === "lost" ? "is lost" : "failed"} />}
                detail={
                  <>
                    {attentionDetail(j, live.get(j.project))} · <When at={j.finished_at ?? j.started_at} now={now} />
                  </>
                }
                action={{ href: `/jobs/${j.id}`, label: "See the job" }}
              />
            ))}
            {offline.map((s) => (
              <Row
                key={`server-${s.name}`}
                glyph="offline"
                href={`/servers/${encodeURIComponent(s.name)}`}
                title={`${s.name} is offline`}
                detail={
                  s.last_seen ? (
                    <>
                      Last seen <ClockTime at={s.last_seen} now={now} />
                    </>
                  ) : (
                    "Never connected"
                  )
                }
              />
            ))}
          </Rows>
        </Section>
      ) : (
        <p className={`${styles.calm} body`}>Everything&apos;s running.</p>
      )}

      {running.length ? (
        <Section heading="Running now" id="running">
          <Rows>
            {running.map((j) => (
              <Row key={j.id} glyph={jobStatus(j.state).kind} href={`/jobs/${j.id}`} title={<JobTitle job={j} />} detail={runningDetail(j, now)} />
            ))}
          </Rows>
        </Section>
      ) : null}

      <Section heading="Projects" id="projects">
        <Projects projects={projects.slice(0, PROJECTS_SHOWN)} now={now} />
        <p className={table.more}>
          <TextLink href="/projects">See all projects</TextLink>
        </p>
      </Section>

      {servers ? (
        <Section heading="Servers" id="servers">
          <p className={`${styles.servers} body`}>
            {serversLine(servers)} <TextLink href="/servers">See the servers</TextLink>
          </p>
        </Section>
      ) : null}
    </>
  );
}

type Project = OverviewData["projects"][number];

/**
 * Waiting and running say only their word; every other last job has its time: "Failed 2 h ago",
 * "Lost 15 min ago" (lost is still in progress, but when it was lost matters, O-4).
 */
const untimed = (outcome: Api["JobState"]) => inProgress(outcome) && outcome !== "lost";

/** The project's last job as glyph, word and time: "Failed 2 h ago", "Lost 15 min ago"; waiting and running have no time. */
function LastJob({ p, now }: { p: Project; now: number }) {
  if (!p.last_deploy) return <span className={table.muted}>No jobs yet</span>;
  const s = jobStatus(p.last_deploy.outcome);
  return (
    <span className={styles.lastJob}>
      <StatusGlyph kind={s.kind} />
      <span>
        {s.word}
        {untimed(p.last_deploy.outcome) ? null : (
          <>
            {" "}
            <When at={p.last_deploy.at} now={now} />
          </>
        )}
      </span>
    </span>
  );
}

/** Projects (CD-2): a table from 840 px (Project, Server, Live, Last job), the compact list below. */
function Projects({ projects, now }: { projects: Project[]; now: number }) {
  const href = (p: Project) => `/projects/${encodeURIComponent(p.name)}`;
  return (
    <>
      <div className={`${table.panel} ${table.tableOnly}`}>
        <table className={table.table}>
          <thead>
            <tr>
              <th scope="col">Project</th>
              <th scope="col">Server</th>
              <th scope="col">Live</th>
              <th scope="col">Last job</th>
            </tr>
          </thead>
          <tbody>
            {projects.map((p) => (
              <tr key={p.name}>
                <td>
                  <AppLink className={table.key} href={href(p)}>
                    {p.display_name ?? p.name}
                  </AppLink>
                </td>
                <td className={table.muted}>{p.server}</td>
                <td>{p.current_version ?? <span className={table.muted}>Nothing live</span>}</td>
                <td className={table.nowrap}>
                  <LastJob p={p} now={now} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <div className={`${table.panel} ${table.listOnly}`}>
        <ul className={table.list}>
          {projects.map((p) => {
            const s = p.last_deploy ? jobStatus(p.last_deploy.outcome) : null;
            return (
              <li key={p.name} className={table.item}>
                <AppLink className={table.key} href={href(p)} aria-describedby={`project-${p.name}`}>
                  {p.display_name ?? p.name}
                </AppLink>
                <span id={`project-${p.name}`} className={`${table.muted} detail`}>
                  {p.current_version ? `${p.current_version} on ${p.server}` : `Nothing live on ${p.server}`}
                  {s && p.last_deploy ? (
                    <>
                      {` · ${s.word}`}
                      {untimed(p.last_deploy.outcome) ? null : (
                        <>
                          {" "}
                          <When at={p.last_deploy.at} now={now} />
                        </>
                      )}
                    </>
                  ) : null}
                </span>
              </li>
            );
          })}
        </ul>
      </div>
    </>
  );
}
