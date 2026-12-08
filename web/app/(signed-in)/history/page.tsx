import { EmptyState, ErrorPanel, PageHeader, Skeleton } from "@halite/ui";
import type { Metadata } from "next";
import { Suspense } from "react";
import { TextLink } from "@/components/app-link";
import { FilterBar, type Filter } from "@/components/filter-bar";
import { HistoryList } from "@/components/history-list";
import { PendingProvider } from "@/components/pending";
import table from "@/components/table.module.css";
import { read, type Api } from "@/lib/api";
import { historyUpTo, type HistoryQuery } from "@/lib/history";
import { STATE_FILTERS } from "@/lib/jobs";

export const metadata: Metadata = { title: "History" };

type Params = Promise<HistoryQuery>;

/** History's filters (CD-6). `projects` is null while the project names load (pattern 8b). */
function filters(projects: readonly string[] | null, current?: string): Filter[] {
  // The current value is always an option, so the control shows it even before (or without) the list.
  const names = [...(projects ?? [])];
  if (current && !names.includes(current)) names.unshift(current);
  return [
    { kind: "select", name: "project", label: "Project", all: "All projects", options: names.map((n) => ({ value: n, label: n })) },
    { kind: "select", name: "state", label: "State", all: "Any state", options: STATE_FILTERS },
    // The API matches a login exactly, so it applies on Enter, not per keystroke (H-6).
    { kind: "search", name: "by", label: "By", apply: "enter", placeholder: "A login, for example lee-m" },
  ];
}

/**
 * CD-6: every job, newest first, filtered by project, state and who started it. The filter bar is
 * outside the list's hole, so it stays when the list fails to load; its project names load in a
 * hole of their own, the current value shown meanwhile.
 */
export default function HistoryPage({ searchParams }: { searchParams: Params }) {
  return (
    <>
      <PageHeader title="History" />
      <PendingProvider>
        <Suspense fallback={<FilterBar filters={filters(null)} values={{}} />}>
          <Filters searchParams={searchParams} />
        </Suspense>
        <Suspense
          fallback={
            <div className={table.panel}>
              <Skeleton rows={8} label="Loading history" />
            </div>
          }
        >
          <JobList searchParams={searchParams} />
        </Suspense>
      </PendingProvider>
    </>
  );
}

async function Filters({ searchParams }: { searchParams: Params }) {
  const query = await searchParams;
  return (
    <Suspense fallback={<FilterBar filters={filters(null, query.project)} values={query} />}>
      <FiltersWithProjects query={query} />
    </Suspense>
  );
}

async function FiltersWithProjects({ query }: { query: HistoryQuery }) {
  const projects = await read<Api["ProjectSummary"][]>("/api/v1/projects");
  const names = "data" in projects ? projects.data.map((p) => p.name).sort() : null;
  return <FilterBar filters={filters(names, query.project)} values={query} />;
}

async function JobList({ searchParams }: { searchParams: Params }) {
  const query = await searchParams;
  const jobs = await historyUpTo(query);
  if ("problem" in jobs) {
    return <ErrorPanel title="Couldn't load the history" {...(jobs.problem.detail ? { message: jobs.problem.detail } : {})} />;
  }
  const filtered = Boolean(query.project || query.state || query.by);
  if (jobs.data.items.length === 0) {
    return filtered ? (
      <EmptyState title="No jobs match these filters." action={<TextLink href="/history">Clear filters</TextLink>} />
    ) : query.before ? (
      <EmptyState title="No older jobs." action={<TextLink href="/history">Back to the newest</TextLink>} />
    ) : (
      <EmptyState title="No jobs yet.">Deploys and rollbacks appear here once someone starts one.</EmptyState>
    );
  }
  // A new list for each set of filters: the appended pages belong to the old one.
  const key = JSON.stringify([query.project, query.state, query.by]);
  return <HistoryList key={key} initial={jobs.data.items} next={jobs.data.next} query={query} now={Date.now()} />;
}
