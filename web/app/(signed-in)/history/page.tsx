import { EmptyState, ErrorPanel, PageHeader, Skeleton, Status } from "@halite/ui";
import type { Metadata } from "next";
import { Suspense } from "react";
import { AppLink, TextLink } from "@/components/app-link";
import { FilterBar } from "@/components/filter-bar";
import styles from "@/components/table.module.css";
import { When } from "@/components/when";
import { read, type Api } from "@/lib/api";
import { STATE_FILTERS, duration, filterStates, jobStatus, jobTitle } from "@/lib/jobs";

export const metadata: Metadata = { title: "History" };

type Query = { project?: string; state?: string; by?: string; before?: string };

/** CD-6: every job, newest first, filtered by project, state and who started it. */
export default function HistoryPage({ searchParams }: { searchParams: Promise<Query> }) {
  return (
    <>
      <PageHeader title="History" />
      <Suspense fallback={<Skeleton rows={8} label="Loading history" />}>
        <JobList searchParams={searchParams} />
      </Suspense>
    </>
  );
}

async function JobList({ searchParams }: { searchParams: Promise<Query> }) {
  const query = await searchParams;
  const api = new URLSearchParams();
  if (query.project) api.set("project", query.project);
  const states = filterStates(query.state);
  if (states) api.set("state", states.join(","));
  if (query.by) api.set("requested_by", query.by);
  if (query.before && /^\d+$/.test(query.before)) api.set("before", query.before);
  const [jobs, projects] = await Promise.all([
    read<Api["JobPage"]>(`/api/v1/jobs${api.size ? `?${api}` : ""}`),
    read<Api["ProjectSummary"][]>("/api/v1/projects"),
  ]);
  if ("problem" in jobs) {
    return <ErrorPanel title="Couldn't load the history" {...(jobs.problem.detail ? { message: jobs.problem.detail } : {})} />;
  }
  const filtered = Boolean(query.project || query.state || query.by);
  const now = Date.now();
  const names = "data" in projects ? projects.data.map((p) => p.name).sort() : query.project ? [query.project] : [];
  const older = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) if (v && k !== "before") older.set(k, v);
  if (jobs.data.next) older.set("before", jobs.data.next);
  return (
    <>
      <FilterBar
        filters={[
          { kind: "select", name: "project", label: "Project", all: "All projects", options: names.map((n) => ({ value: n, label: n })) },
          { kind: "select", name: "state", label: "State", all: "Any state", options: STATE_FILTERS },
          { kind: "search", name: "by", label: "Started by (login)" },
        ]}
      />
      {jobs.data.items.length === 0 ? (
        filtered ? (
          <EmptyState title="No jobs match these filters." action={<TextLink href="/history">Clear filters</TextLink>} />
        ) : query.before ? (
          <EmptyState title="No older jobs." action={<TextLink href="/history">Back to the newest</TextLink>} />
        ) : (
          <EmptyState title="No jobs yet">Deploys and rollbacks appear here once someone starts one.</EmptyState>
        )
      ) : (
        <>
          <table className={styles.table}>
            <thead>
              <tr>
                <th scope="col">What</th>
                <th scope="col">Project</th>
                <th scope="col">State</th>
                <th scope="col">By</th>
                <th scope="col">When</th>
                <th scope="col">Took</th>
              </tr>
            </thead>
            <tbody>
              {jobs.data.items.map((j) => {
                const s = jobStatus(j.state, j.abandoned_by);
                return (
                  <tr key={j.id}>
                    <td>
                      <AppLink className={styles.key} href={`/jobs/${j.id}`}>
                        {jobTitle(j)}
                      </AppLink>
                    </td>
                    <td>{j.project}</td>
                    <td>
                      <Status kind={s.kind} word={s.word} />
                    </td>
                    <td>{j.by}</td>
                    <td>
                      <When at={j.started_at} now={now} />
                    </td>
                    <td>{j.duration_ms === null ? <span className={styles.muted}>—</span> : duration(j.duration_ms)}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          <ul className={styles.list}>
            {jobs.data.items.map((j) => {
              const s = jobStatus(j.state, j.abandoned_by);
              return (
                <li key={j.id} className={styles.item}>
                  <AppLink className={styles.key} href={`/jobs/${j.id}`}>
                    {jobTitle(j)}
                  </AppLink>
                  <span className="detail">
                    <Status kind={s.kind} word={s.word} /> · {j.by} · <When at={j.started_at} now={now} />
                    {j.duration_ms === null ? null : ` · ${duration(j.duration_ms)}`}
                  </span>
                </li>
              );
            })}
          </ul>
          {jobs.data.next ? (
            <p className={styles.more}>
              <TextLink href={`/history?${older}`}>Show older jobs</TextLink>
            </p>
          ) : null}
        </>
      )}
    </>
  );
}
