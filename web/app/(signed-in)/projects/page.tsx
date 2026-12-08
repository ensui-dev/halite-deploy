import { EmptyState, PageHeader, Skeleton } from "@halite/ui";
import { Status } from "@/components/status";
import type { Metadata } from "next";
import { Suspense } from "react";
import { AppLink, TextLink } from "@/components/app-link";
import { FilterBar } from "@/components/filter-bar";
import { PendingProvider } from "@/components/pending";
import styles from "@/components/table.module.css";
import { When } from "@/components/when";
import { read, type Api } from "@/lib/api";
import { STATE_FILTERS, filterStates, jobStatus } from "@/lib/jobs";
import { HoleError } from "@/components/hole-error";
import { problemOf } from "@/lib/overview";

export const metadata: Metadata = { title: "Projects" };

type Project = Api["ProjectSummary"];
type Query = { server?: string; state?: string; q?: string };

/** CD-3: every project with its server, live version and last job. */
export default function ProjectsPage({ searchParams }: { searchParams: Promise<Query> }) {
  return (
    <>
      <PageHeader title="Projects" />
      <PendingProvider>
        <Suspense fallback={<Skeleton rows={5} label="Loading projects" />}>
          <ProjectList searchParams={searchParams} />
        </Suspense>
      </PendingProvider>
    </>
  );
}

async function ProjectList({ searchParams }: { searchParams: Promise<Query> }) {
  const [r, query] = await Promise.all([read<Project[]>("/api/v1/projects"), searchParams]);
  if ("problem" in r) {
    return <HoleError problem={problemOf(r.problem)} />;
  }
  if (r.data.length === 0) {
    return <EmptyState title="No projects yet">Projects appear once a server connects and lists them.</EmptyState>;
  }
  const now = Date.now();
  const text = (query.q ?? "").trim().toLowerCase();
  const states = filterStates(query.state);
  const shown = r.data.filter(
    (p) =>
      (!query.server || p.server === query.server) &&
      (!states || (p.last_deploy !== null && states.includes(p.last_deploy.outcome))) &&
      (!text || p.name.toLowerCase().includes(text) || (p.display_name ?? "").toLowerCase().includes(text)),
  );
  const servers = [...new Set(r.data.map((p) => p.server))].sort();
  return (
    <>
      <FilterBar
        filters={[
          { kind: "select", name: "server", label: "Server", all: "All servers", options: servers.map((s) => ({ value: s, label: s })) },
          { kind: "select", name: "state", label: "Last job", all: "Any state", options: STATE_FILTERS },
          { kind: "search", name: "q", label: "Search projects", apply: "pause" },
        ]}
        values={query}
      />
      {shown.length === 0 ? (
        <EmptyState title="No projects match these filters." action={<TextLink href="/projects">Clear filters</TextLink>} />
      ) : (
        <>
          <div className={`${styles.panel} ${styles.tableOnly}`}>
          <table className={styles.table}>
            <thead>
              <tr>
                <th scope="col">Project</th>
                <th scope="col">Server</th>
                <th scope="col">Live version</th>
                <th scope="col">Last job</th>
              </tr>
            </thead>
            <tbody>
              {shown.map((p) => (
                <tr key={p.name}>
                  <td>
                    <AppLink className={styles.key} href={href(p)}>
                      {p.name}
                    </AppLink>
                  </td>
                  <td>{p.server}</td>
                  <td>{p.current_version ?? <span className={styles.muted}>Not known yet</span>}</td>
                  <td>
                    <LastJob p={p} now={now} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          </div>
          <div className={`${styles.panel} ${styles.listOnly}`}>
          <ul className={styles.list}>
            {shown.map((p) => (
              <li key={p.name} className={styles.item}>
                <AppLink className={styles.key} href={href(p)}>
                  {p.name}
                </AppLink>
                <span className="detail">
                  {p.current_version ? `${p.current_version} on ${p.server}` : `On ${p.server}`}
                  {p.last_deploy ? (
                    <>
                      {" · "}
                      {jobStatus(p.last_deploy.outcome).word} <When at={p.last_deploy.at} now={now} />
                    </>
                  ) : null}
                </span>
              </li>
            ))}
          </ul>
          </div>
        </>
      )}
    </>
  );
}

function LastJob({ p, now }: { p: Project; now: number }) {
  if (!p.last_deploy) return <span className={styles.muted}>No jobs yet</span>;
  const { kind, word } = jobStatus(p.last_deploy.outcome);
  return (
    <Status kind={kind} word={word} detail={<When at={p.last_deploy.at} now={now} />} />
  );
}

const href = (p: Project) => `/projects/${encodeURIComponent(p.name)}`;
