"use server";

import { loadOverview, type OverviewResult } from "./overview";

/**
 * The overview's live refresh (pattern 4b): a Server Function, so it's asked at the page's own
 * path, which the tunnel sends here. Read-only; it asks the API as the person viewing.
 */
export async function refreshOverview(): Promise<OverviewResult> {
  return loadOverview();
}
