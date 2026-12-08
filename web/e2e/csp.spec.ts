import { expect, test, type Page } from "@playwright/test";
import { SESSION_COOKIE } from "../playwright.config";
import { PAGES, signIn } from "./pages";

/** Records CSP violations and script errors from the moment the page starts. */
async function watch(page: Page): Promise<string[]> {
  const problems: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") problems.push(`console: ${m.text()}`);
  });
  page.on("response", (r) => {
    if (r.status() >= 400) problems.push(`${r.status()}: ${r.url()}`);
  });
  page.on("pageerror", (e) => problems.push(`error: ${e.message}`));
  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (e) => {
      console.error(`CSP violation: ${e.violatedDirective} ${e.blockedURI} ${e.sample}`);
    });
  });
  return problems;
}

for (const path of Object.keys(PAGES)) {
  test(`${path} loads under the strict CSP with no violation`, async ({ page }) => {
    await signIn(page);
    const problems = await watch(page);
    const response = await page.goto(path);
    expect(response?.status()).toBe(200);
    const csp = response?.headers()["content-security-policy"] ?? "";
    expect(csp).toMatch(/script-src 'self' 'nonce-[A-Za-z0-9+/]{22,}={0,2}'/);
    expect(csp).not.toMatch(/unsafe-inline|strict-dynamic|unsafe-eval/);
    expect(response?.headers()["cache-control"]).toContain("no-store");
    await page.waitForLoadState("networkidle");
    // Every inline script carries the nonce or is one of the listed fixed scripts.
    const nonce = /'nonce-([^']+)'/.exec(csp)?.[1];
    const unmarked = await page.locator("script:not([src])").evaluateAll(
      (scripts, n) => scripts.filter((s) => (s as HTMLScriptElement).nonce !== n).map((s) => s.textContent?.slice(0, 80)),
      nonce,
    );
    expect(unmarked.length).toBeLessThanOrEqual(2);
    expect(problems).toEqual([]);
  });
}

test("each view gets a fresh nonce", async ({ page }) => {
  await signIn(page);
  const first = (await page.goto("/servers"))?.headers()["content-security-policy"];
  const second = (await page.goto("/servers"))?.headers()["content-security-policy"];
  expect(first).toBeTruthy();
  expect(first).not.toBe(second);
});

test("the servers page shows what the API answers", async ({ page }) => {
  await signIn(page);
  await page.goto("/servers");
  await expect(page.getByRole("heading", { level: 1, name: "Servers" })).toBeVisible();
  await expect(page.getByRole("link", { name: "prod" })).toBeVisible();
  await expect(page.getByText("Never connected")).toBeVisible();
  await expect(page.getByRole("button", { name: "dee Your role: admin" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Halite Deploy" }).getByRole("link", { name: "Servers" })).toHaveAttribute("aria-current", "page");
  // An admin sees the Admin group.
  await expect(page.getByRole("link", { name: "Users" }).first()).toBeAttached();
});

test("without a session cookie, the page sends you to sign in", async ({ request }) => {
  const response = await request.get("/servers", { maxRedirects: 0 });
  expect(response.status()).toBe(303);
  expect(new URL(response.headers()["location"] ?? "", "http://127.0.0.1:13000").href).toBe("http://127.0.0.1:13000/login");
});

test("an expired session sends you to sign in", async ({ page }) => {
  await page.context().addCookies([{ name: SESSION_COOKIE, value: "expired", url: "http://127.0.0.1:13000" }]);
  const response = await page.request.get("/servers", { maxRedirects: 0 });
  // The frame streams first, so the redirect arrives in the page rather than as a status.
  expect([200, 303, 307]).toContain(response.status());
  await page.goto("/servers").catch(() => undefined);
  await expect(page).toHaveURL(/\/login$/);
});

test("the projects page lists projects and filters them in the URL", async ({ page }) => {
  await signIn(page);
  await page.goto("/projects");
  const table = page.getByRole("table");
  await expect(table.getByRole("link", { name: "shop" })).toBeVisible();
  await expect(table.getByText("Succeeded")).toBeVisible();
  await expect(table.getByText("No jobs yet")).toBeVisible();
  await page.getByLabel("Server").selectOption("edge");
  await expect(page).toHaveURL(/\?server=edge$/);
  await expect(table.getByRole("link", { name: "shop" })).toHaveCount(0);
  await page.getByLabel("Search projects").fill("nothing-like-this");
  await expect(page.getByRole("heading", { name: "No projects match these filters." })).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(page).toHaveURL(/\/projects$/);
});

test("the history page names jobs by their action and pages back", async ({ page }) => {
  await signIn(page);
  await page.goto("/history");
  const table = page.getByRole("table");
  await expect(table.getByRole("link", { name: "Deploy v1.4.2 to shop" })).toBeVisible();
  await expect(table.getByRole("link", { name: "Roll back shop" })).toBeVisible();
  await expect(table.getByText("Not started")).toBeVisible();
  await expect(table.getByText("42 s")).toBeVisible();
  await page.getByRole("button", { name: "Show older jobs" }).click();
  await expect(page).toHaveURL(/before=41/);
  await expect(page.getByText("No older jobs.")).toBeVisible();
  await expect(page.getByText("No older jobs.")).toBeFocused();
  await page.getByLabel("State").selectOption({ label: "Not started" });
  await expect(page).toHaveURL(/state=not-started/);
  await expect(page.getByRole("table").getByRole("link", { name: "Roll back shop" })).toBeVisible();
  await expect(page.getByRole("table").getByRole("link", { name: "Deploy v1.4.2 to shop" })).toHaveCount(0);
  await page.goto("/history?state=failed");
  await expect(page.getByRole("heading", { name: "No jobs match these filters." })).toBeVisible();
});

test("the job page says the result and shows the output", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/42");
  await expect(page.getByRole("heading", { level: 1, name: "Deploy v1.4.2 to shop" })).toBeVisible();
  await expect(page.getByText("Job 42 · Live before: v1.4.1 · Live after: v1.4.2")).toBeVisible();
  await expect(page.getByText("Deployed v1.4.2. shop is running it.")).toBeVisible();
  const output = page.getByRole("log", { name: "Output" });
  await expect(output).toContainText("started v1.4.2");
  await expect(output.getByText("error:", { exact: false })).toHaveCount(1);
  const download = page.waitForEvent("download");
  await page.getByRole("link", { name: "Download output" }).click();
  expect((await download).suggestedFilename()).toBe("deploy-v1.4.2-shop-42.log");
});

test("a running job updates in place and announces only its new state", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/44");
  await expect(page.getByRole("log", { name: "Output" })).toContainText("pulling images");
  await expect(page.getByRole("status")).toHaveText("", { timeout: 1_000 });
  await expect(page.getByRole("status")).toHaveText("Deploy v2.0.0 to shop failed: Health check timed out after 60 s", { timeout: 15_000 });
  await expect(page.getByText("v1.4.2 is still live.")).toBeVisible();
  await expect(page.getByRole("log", { name: "Output" })).toContainText("health check timed out");
  await expect(page.getByRole("button", { name: "Jump to first error" })).toBeVisible();
});

test("a job that doesn't exist is not found", async ({ page }) => {
  await signIn(page);
  // The page has started streaming by then, so the status stays 200; the content says it.
  await page.goto("/jobs/999");
  await expect(page.getByRole("heading", { level: 1, name: "There's no job 999." })).toBeVisible();
  await expect(page.getByRole("link", { name: "See the history" })).toHaveAttribute("href", "/history");
});

test("the project page shows what's live, the versions and the recent jobs", async ({ page }) => {
  await signIn(page);
  await page.goto("/projects/shop");
  await expect(page.getByRole("heading", { level: 1, name: "shop" })).toBeVisible();
  await expect(page.getByText("Live: v1.4.2 on prod")).toBeVisible();
  await expect(page.getByText("Last stage of its chain, after shop-qa")).toBeVisible();
  await expect(page.getByText("prod names other registry repositories.")).toBeVisible();
  const versions = page.getByRole("table");
  await expect(versions.getByRole("row", { name: /v2\.0\.0.*Major version/ })).toBeVisible();
  await expect(versions.getByRole("row", { name: /v1\.4\.2.*Live/ })).toBeVisible();
  await expect(versions.getByRole("row", { name: /v1\.4\.1.*Previous/ })).toBeVisible();
  await page.getByRole("link", { name: "Deploy v1.4.2 to shop" }).click();
  await expect(page).toHaveURL(/\/jobs\/42$/);
  await page.getByRole("link", { name: "shop", exact: true }).click();
  await expect(page).toHaveURL(/\/projects\/shop$/);
  await page.goto("/projects/nothing");
  await expect(page.getByText("This page could not be found.")).toBeVisible();
});

test("the overview says what needs attention first", async ({ page }) => {
  await signIn(page);
  await page.goto("/");
  const attention = page.getByRole("region", { name: "Needs attention" });
  await expect(attention.getByRole("link", { name: "Deploy v2.0.0 to shop failed" })).toBeVisible();
  await expect(attention.getByRole("link", { name: "Deploy v1.0.0 to shop failed" })).toHaveCount(0);
  await expect(attention.getByRole("link", { name: "edge is offline" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Running now" }).getByRole("link", { name: "Deploy v0.3.0 to blog" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Projects" }).getByRole("row", { name: /shop prod v1\.4\.2/ })).toBeVisible();
  await expect(page.getByText("3 servers: 1 online, 1 offline, 1 revoked.")).toBeVisible();
});

test("deploying asks once, then for the second factor inline, then opens the job", async ({ page, request }) => {
  const problems: string[] = [];
  page.on("pageerror", (e) => problems.push(e.message));
  await request.get("http://127.0.0.1:18080/__control/confirmed/off");
  await signIn(page);
  await page.goto("/projects/shop");
  await page.getByRole("row", { name: /v1\.5\.0/ }).getByRole("button", { name: "Deploy…" }).click();
  const dialog = page.getByRole("dialog", { name: "Deploy v1.5.0 to shop?" });
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText("shop restarts with v1.5.0. Requests may fail for a few seconds. You can roll back to v1.4.2 afterwards.");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await page.getByRole("row", { name: /v1\.5\.0/ }).getByRole("button", { name: "Deploy…" }).click();
  await dialog.getByRole("button", { name: "Deploy v1.5.0" }).click();
  await expect(dialog.getByText("Confirm it's you")).toBeVisible();
  const field = dialog.getByLabel("The 6-digit code from your authenticator app");
  // One primary button, no second Confirm (C-1); focus moves to the field (C-2).
  await expect(dialog.getByRole("button", { name: "Confirm", exact: true })).toHaveCount(0);
  await expect(field).toBeFocused();
  await field.fill("000000");
  await dialog.getByRole("button", { name: "Deploy v1.5.0" }).click();
  // The error is under the field and describes it; the code stays, selected (C-3).
  await expect(field).toHaveAccessibleDescription("That code didn't work. Enter the current one from your authenticator app.");
  await expect(field).toHaveValue("000000");
  await field.fill("123456");
  await field.press("Enter");
  await expect(page).toHaveURL(/\/jobs\/42$/);
  expect(problems).toEqual([]);
});

test("a major version needs its acknowledgement before it can be deployed", async ({ page }) => {
  await signIn(page);
  await page.goto("/projects/shop");
  await page.getByRole("row", { name: /v2\.0\.0/ }).getByRole("button", { name: "Deploy…" }).click();
  const dialog = page.getByRole("dialog", { name: "Deploy v2.0.0 to shop?" });
  const deploy = dialog.getByRole("button", { name: "Deploy v2.0.0" });
  await expect(deploy).toBeDisabled();
  await expect(dialog.getByText("Tick the box above first.")).toBeVisible();
  await dialog.getByLabel("v2.0.0 is a new major version. I've checked its release notes and the review is done.").check();
  await expect(deploy).toBeEnabled();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Roll back to v1.4.1…" })).toBeVisible();
});

test("a boosted link from the Rust app's pages gets a full page load, not a pasted page", async ({ request }) => {
  for (const path of ["/", "/history?state=failed"]) {
    const response = await request.get(path, { headers: { "HX-Request": "true", "HX-Boosted": "true" }, maxRedirects: 0 });
    expect(response.status()).toBe(200);
    expect(response.headers()["hx-redirect"]).toBe(path);
    expect(response.headers()["cache-control"]).toContain("no-store");
    expect(await response.text()).toBe("");
  }
});
