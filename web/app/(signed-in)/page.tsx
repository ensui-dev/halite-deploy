import { EmptyState, ErrorPanel, PageHeader, Section, Skeleton, Status } from "@halite/ui";
import type { Metadata } from "next";
import { Suspense } from "react";
import { AppLink, TextLink } from "@/components/app-link";
import { JobRows } from "@/components/job-rows";
import rows from "@/components/job-rows.module.css";
import { When } from "@/components/when";
import { me, read, type Api } from "@/lib/api";
import { jobStatus, jobTitle } from "@/lib/jobs";
import styles from "./overview.module.css";

export const metadata: Metadata = { title: "Overview" };

/** How far back "Needs attention" looks for failed and lost jobs. */
const DAY_S = 24 * 60 * 60;

/**
 * CD-2: in five seconds, is anything wrong, and what needs me? Summary before detail. Promotions
 * waiting for approval ("Waiting for you") come with the approvals API, and live updates with its
 * events.
 */
export default function OverviewPage() {
  return (
    <>
      <PageHeader title="Overview" />
      <Suspense fallback={<Skeleton rows={6} label="Loading the overview" />}>
        <Overview />
      </Suspense>
    </>
  );
}

async function Overview() {
  const [projects, servers, troubled, active, viewer] = await Promise.all([
    read<Api["ProjectSummary"][]>("/api/v1/projects"),
    read<Api["Server"][]>("/api/v1/servers"),
    read<Api["JobPage"]>("/api/v1/jobs?state=failed%2Clost"),
    read<Api["JobPage"]>("/api/v1/jobs?state=sent%2Crunning"),
    me(),
  ]);
  if ("problem" in projects) {
    return <ErrorPanel title="Couldn't load the overview" {...(projects.problem.detail ? { message: projects.problem.detail } : {})} />;
  }
  const admin = "data" in viewer && viewer.data.role === "admin";
  if (projects.data.length === 0) {
    return (
      <EmptyState title="No projects yet" {...(admin ? { action: <TextLink href="/servers">Add server</TextLink> } : {})}>
        Projects appear once a server connects and lists them.
      </EmptyState>
    );
  }
  const now = Date.now();
  const recent = "data" in troubled ? troubled.data.items.filter((j) => j.started_at >= now / 1000 - DAY_S) : [];
  const offline = "data" in servers ? servers.data.filter((s) => !s.online) : [];
  const running = "data" in active ? active.data.items : [];
  return (
    <>
      {recent.length || offline.length ? (
        <Section heading="Needs attention" id="attention">
          <ul className={rows.rows}>
            {recent.map((j) => (
              <li key={`job-${j.id}`} className={rows.row}>
                <AppLink className={rows.title} href={`/jobs/${j.id}`}>
                  {jobTitle(j)} {j.state === "lost" ? "is lost" : "failed"}
                </AppLink>
                <span className="detail">
                  <Status {...jobStatus(j.state)} /> · <When at={j.started_at} now={now} />
                </span>
              </li>
            ))}
            {offline.map((s) => (
              <li key={`server-${s.name}`} className={rows.row}>
                <AppLink className={rows.title} href={`/servers/${encodeURIComponent(s.name)}`}>
                  {s.name} is offline
                </AppLink>
                <span className="detail">
                  <Status kind="offline" word="Offline" />
                  {s.last_seen ? (
                    <>
                      {" · last seen "}
                      <When at={s.last_seen} now={now} />
                    </>
                  ) : (
                    " · never connected"
                  )}
                </span>
              </li>
            ))}
          </ul>
        </Section>
      ) : (
        <p className={`${styles.calm} body`}>Everything&apos;s running.</p>
      )}

      {running.length ? (
        <Section heading="Running now" id="running">
          <JobRows jobs={running} now={now} />
        </Section>
      ) : null}

      <Section heading="Projects" id="projects">
        <ul className={rows.rows}>
          {projects.data.map((p) => {
            const last = p.last_deploy ? jobStatus(p.last_deploy.outcome) : null;
            return (
              <li key={p.name} className={rows.row}>
                <AppLink className={rows.title} href={`/projects/${encodeURIComponent(p.name)}`}>
                  {p.display_name ?? p.name}
                </AppLink>
                <span className="detail">
                  {p.current_version ? `${p.current_version} on ${p.server}` : `Nothing live on ${p.server}`}
                  {last ? (
                    <>
                      {" · "}
                      <Status kind={last.kind} word={last.word} />
                    </>
                  ) : null}
                </span>
              </li>
            );
          })}
        </ul>
        <p className={styles.more}>
          <TextLink href="/projects">See all projects</TextLink>
        </p>
      </Section>

      {"data" in servers ? (
        <Section heading="Servers" id="servers">
          <p className="body">
            {servers.data.length === 1 ? "1 server" : `${servers.data.length} servers`}: {servers.data.length - offline.length} online,{" "}
            {offline.length} offline. 
            <TextLink href="/servers">See the servers</TextLink>
          </p>
        </Section>
      ) : null}
    </>
  );
}
