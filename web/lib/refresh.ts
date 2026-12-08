"use server";

import { historyPage, type HistoryPage, type HistoryQuery } from "./history";
import { loadOverview, type HoleProblem, type OverviewResult } from "./overview";

/**
 * The overview's live refresh (pattern 4b): a Server Function, so it's asked at the page's own
 * path, which the tunnel sends here. Read-only; it asks the API as the person viewing.
 */
export async function refreshOverview(): Promise<OverviewResult> {
  return loadOverview();
}

/** History's "Show older jobs" (pattern 8): the next page, appended below by the page. */
export async function olderJobs(query: HistoryQuery, before: string): Promise<{ data: HistoryPage } | { problem: HoleProblem }> {
  const clean: HistoryQuery = {};
  for (const k of ["project", "state", "by"] as const) {
    const v = query[k];
    if (typeof v === "string" && v.length <= 100) clean[k] = v;
  }
  return historyPage(clean, String(before));
}
