import "server-only";
import { read, type Api } from "./api";
import { filterStates } from "./jobs";
import { problemOf, type HoleProblem } from "./overview";

/** History's filters, as the URL carries them; `before` is the cursor of the last page shown. */
export type HistoryQuery = { project?: string; state?: string; by?: string; before?: string };

export type HistoryPage = { items: Api["Job"][]; next: string | null };

/** At most this many pages are read again to come back to the same place (pattern 8's Back). */
const MAX_PAGES = 20;

const CURSOR = /^\d{1,18}$/;

function path(query: HistoryQuery, before?: string): string {
  const api = new URLSearchParams();
  if (query.project) api.set("project", query.project);
  const states = filterStates(query.state);
  if (states) api.set("state", states.join(","));
  if (query.by) api.set("requested_by", query.by);
  if (before) api.set("before", before);
  return `/api/v1/jobs${api.size ? `?${api}` : ""}`;
}

/** One page of jobs, older than `before` when given. */
export async function historyPage(query: HistoryQuery, before?: string): Promise<{ data: HistoryPage } | { problem: HoleProblem }> {
  if (before !== undefined && !CURSOR.test(before)) return { data: { items: [], next: null } };
  const r = await read<Api["JobPage"]>(path(query, before));
  return "problem" in r ? { problem: problemOf(r.problem) } : { data: { items: r.data.items, next: r.data.next ?? null } };
}

/**
 * The jobs from the newest down to the page `query.before` names (pattern 8: the position is in
 * the URL, so Back and a reload come back to the same list), or the newest page without it.
 */
export async function historyUpTo(query: HistoryQuery): Promise<{ data: HistoryPage } | { problem: HoleProblem }> {
  const until = query.before && CURSOR.test(query.before) ? Number(query.before) : undefined;
  const items: Api["Job"][] = [];
  let cursor: string | undefined;
  for (let i = 0; i < MAX_PAGES; i++) {
    const page = await historyPage(query, cursor);
    if ("problem" in page) return page;
    items.push(...page.data.items);
    const next = page.data.next;
    if (until === undefined || next === null || (cursor !== undefined && Number(cursor) <= until)) return { data: { items, next } };
    cursor = next;
  }
  return { data: { items, next: cursor ?? null } };
}
