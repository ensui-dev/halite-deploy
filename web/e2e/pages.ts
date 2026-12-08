import type { Page } from "@playwright/test";
import { SESSION_COOKIE } from "../playwright.config";

/**
 * Every signed-in page, with its JavaScript budget: the gzip size of the script files the page
 * loads, in bytes (plan section 10). A new page is added here, which puts it under the CSP, axe
 * and budget tests. Raise a budget only on purpose, in the same pull request that needs it.
 */
export const PAGES: Record<string, { jsGzipBudget: number }> = {
  "/": { jsGzipBudget: 215_000 },
  "/servers": { jsGzipBudget: 215_000 },
  "/projects": { jsGzipBudget: 215_000 },
  "/history": { jsGzipBudget: 215_000 },
  "/projects/shop": { jsGzipBudget: 215_000 },
  // The job page's output keeps a 2,000-line window with earlier lines on request, follows,
  // copies and polls (the design review's L-1, L-2, L-5): about 2 KB more than the others.
  "/jobs/42": { jsGzipBudget: 220_000 },
};

export async function signIn(page: Page) {
  await page.context().addCookies([{ name: SESSION_COOKIE, value: "e2e-session", url: "http://127.0.0.1:13000" }]);
}
