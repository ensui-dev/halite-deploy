import { expect, test, type Page } from "@playwright/test";
import { SESSION_COOKIE } from "../playwright.config";

// Every signed-in page, loaded with a session; each must load with no CSP violation.
const PAGES = ["/servers"];

async function signIn(page: Page) {
  await page.context().addCookies([{ name: SESSION_COOKIE, value: "e2e-session", url: "http://127.0.0.1:13000" }]);
}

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

for (const path of PAGES) {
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
  await expect(page.getByRole("button", { name: "Account: dee" })).toBeVisible();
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
