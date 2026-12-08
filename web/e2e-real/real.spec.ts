import { readFileSync } from "node:fs";
import { expect, test, type Page } from "@playwright/test";
import { COOKIE_FILE, SESSION_COOKIE, SIGN_OUT_COOKIE_FILE } from "../playwright.real.config";

// The seeded data (e2e-server.rs): server prod, not connected; shop went v1.4.1 (job 1),
// v1.4.2 (job 2), then v2.0.0 failed and left v1.4.2 live (job 3); blog's v0.3.0 is running
// (job 4). Signed in as dee, an admin; ana-r, a viewer, is signed in to sign out.

async function signIn(page: Page) {
  const value = readFileSync(COOKIE_FILE, "utf8").trim();
  await page.context().addCookies([{ name: SESSION_COOKIE, value, url: "http://127.0.0.1:13001" }]);
}

/** Script errors, CSP violations and failed requests while the page loads. */
function watch(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") problems.push(`console: ${m.text()}`);
  });
  page.on("response", (r) => {
    if (r.status() >= 400) problems.push(`${r.status()}: ${r.url()}`);
  });
  page.on("pageerror", (e) => problems.push(`error: ${e.message}`));
  return problems;
}

for (const path of ["/", "/projects", "/projects/shop", "/history", "/jobs/3", "/jobs/4", "/servers"]) {
  test(`${path} loads from the real API with no error`, async ({ page }) => {
    const problems = watch(page);
    await signIn(page);
    await page.goto(path);
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    await expect(page.getByRole("status", { name: /^Loading/ })).toHaveCount(0);
    expect(problems).toEqual([]);
  });
}

test("the pages say what the real API holds", async ({ page }) => {
  await signIn(page);
  await page.goto("/");
  await expect(page.getByRole("region", { name: "Needs attention" }).getByRole("link", { name: "Deploy v2.0.0 to shop failed" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Needs attention" }).getByRole("link", { name: "prod is offline" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Running now" }).getByRole("link", { name: "Deploy v0.3.0 to blog" })).toBeVisible();

  await page.goto("/projects/shop");
  await expect(page.getByText("Live: v1.4.2 on prod")).toBeVisible();
  await expect(page.getByRole("region", { name: "Recent jobs" }).locator('a[href^="/jobs/"]')).toHaveCount(3);

  // prod isn't connected: Roll back… says why it's off (pattern 5).
  await expect(page.getByRole("button", { name: "Roll back to v1.4.1…" })).toBeDisabled();
  await expect(page.getByText("prod is offline.")).toBeVisible();

  await page.goto("/jobs/3");
  await expect(page).toHaveTitle("Deploy v2.0.0 to shop · Halite Deploy");
  await expect(page.getByRole("button", { name: "Deploy again…" })).toBeEnabled();
  await expect(page.getByText("Job 3 · Live before: v1.4.2 · Live after: v1.4.2")).toBeVisible();
  await expect(page.getByText("Health check timed out after 60 s.")).toBeVisible();
  await expect(page.getByText("v1.4.2 is still live.")).toBeVisible();
  await expect(page.getByRole("log", { name: "Output" })).toContainText("health check timed out");
  // The whole output, as the API names it.
  const download = page.waitForEvent("download");
  await page.getByRole("link", { name: "Download output" }).first().click();
  expect((await download).suggestedFilename()).toBe("deploy-v2.0.0-shop-3.log");

  await page.goto("/jobs/999");
  await expect(page.getByRole("heading", { level: 1, name: "There's no job 999." })).toBeVisible();

  await page.goto("/history?state=not-started");
  await expect(page.getByRole("heading", { name: "No jobs match these filters." })).toBeVisible();
  await page.goto("/history?project=blog");
  await expect(page.getByRole("table").getByRole("link")).toHaveCount(1);
});

test("a running job's live updates come from the real API", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/4");
  const update = await page.request.get("/jobs/4/live?after_seq=0");
  expect(update.status()).toBe(200);
  const body = (await update.json()) as { job: { state: string }; output: { lines: unknown[]; done: boolean } };
  expect(body.job.state).toBe("running");
  expect(body.output).toMatchObject({ lines: [], done: false });
  expect((await page.request.get("/jobs/999/live")).status()).toBe(404);
});

/** Presses Tab until the control named `name` has the focus, as a keyboard user would, and checks it shows. */
async function tabTo(page: Page, name: string, role: "link" | "button" = "link") {
  const target = page.getByRole(role, { name, exact: true });
  // The page's content streams in after the URL changes; tab only once it's there, from the
  // top of the page.
  await expect(target.first()).toBeVisible();
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  for (let i = 0; i < 80; i++) {
    await page.keyboard.press("Tab");
    const shown = await target.evaluateAll((els) => {
      const el = els.find((e) => e === document.activeElement);
      if (!el) return null;
      // A row's link rings the whole row (the design review's H-4), so the ring may be the row's.
      const shows = (e: Element) => {
        const style = getComputedStyle(e);
        return style.outlineStyle !== "none" || style.boxShadow !== "none";
      };
      const row = el.closest("tr, li");
      return shows(el) || (row !== null && shows(row));
    });
    if (shown !== null) {
      expect(shown, `focus is visible on "${name}"`).toBe(true);
      return;
    }
  }
  throw new Error(`Tab never reached "${name}"`);
}

test("the deploy loop works with the keyboard alone", async ({ page }) => {
  await signIn(page);
  await page.goto("/");
  await tabTo(page, "Projects");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/projects$/);
  await tabTo(page, "shop");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/projects\/shop$/);
  await tabTo(page, "Deploy v2.0.0 to shop");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/jobs\/3$/);
  await tabTo(page, "Jump to first error", "button");
  await page.keyboard.press("Enter");
  await expect(page.getByRole("log", { name: "Output" })).toBeFocused();
  await page.keyboard.press("Home");
});

test("Sign out ends the session in the real API, clears the cookie and goes to sign-in (F-4)", async ({ page }) => {
  const value = readFileSync(SIGN_OUT_COOKIE_FILE, "utf8").trim();
  const cookie = { name: SESSION_COOKIE, value, url: "http://127.0.0.1:13001" };
  await page.context().addCookies([cookie]);
  // Sign-in is the Rust app's page; here it's a stand-in.
  await page.route("**/login", (route) => route.fulfill({ status: 200, contentType: "text/html", body: "<!doctype html><title>Sign in</title><h1>Sign in</h1>" }));
  await page.goto("/");
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await page.waitForLoadState("networkidle");
  await page.getByRole("button", { name: "ana-r Your role: viewer" }).click();
  await page.getByRole("menu").getByRole("menuitem", { name: "Sign out" }).click();
  await expect(page).toHaveURL(/\/login$/);
  expect((await page.context().cookies()).filter((c) => c.name === SESSION_COOKIE)).toEqual([]);

  // The session is gone in the Rust app: the old cookie only gets sign-in.
  await page.context().addCookies([cookie]);
  await page.goto("/history");
  await expect(page).toHaveURL(/\/login$/);
  // The other person's session is untouched.
  await signIn(page);
  await page.goto("/history");
  await expect(page.getByRole("heading", { level: 1, name: "History" })).toBeVisible();
});
