import { expect, test, type Page } from "@playwright/test";
import { signIn } from "./pages";

// The behaviours the design review of the web pages asked for, beyond what each page shows.

/** Marks the window, so a full page load (which makes a new one) can be told from a client-side move. */
async function mark(page: Page) {
  await page.evaluate(() => ((window as unknown as { kept: string }).kept = "kept"));
}
const kept = (page: Page) => page.evaluate(() => (window as unknown as { kept?: string }).kept);

test("moving between the overview, History and a job doesn't reload the page (F-5)", async ({ page }) => {
  await signIn(page);
  await page.goto("/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  await mark(page);
  await page.getByRole("navigation", { name: "Halite Deploy" }).getByRole("link", { name: "History" }).click();
  await expect(page).toHaveURL(/\/history$/);
  await expect(page.getByRole("navigation", { name: "Halite Deploy" }).getByRole("link", { name: "History" })).toHaveAttribute("aria-current", "page");
  await page.getByRole("table").getByRole("link", { name: "Deploy v1.4.2 to shop" }).click();
  await expect(page).toHaveURL(/\/jobs\/42$/);
  await expect(page.getByRole("heading", { level: 1, name: "Deploy v1.4.2 to shop" })).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL(/\/history$/);
  await page.getByRole("link", { name: "Halite Deploy" }).click();
  await expect(page).toHaveURL(/\/$/);
  expect(await kept(page)).toBe("kept");
});

test("links to the Rust app's pages load them in full (F-5)", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/42");
  const nav = page.getByRole("navigation", { name: "Halite Deploy" });
  for (const name of ["Projects", "Servers"]) {
    await expect(nav.getByRole("link", { name })).toHaveAttribute("href", `/${name.toLowerCase()}`);
  }
  await mark(page);
  await page.getByRole("link", { name: "shop", exact: true }).click();
  await expect(page).toHaveURL(/\/projects\/shop$/);
  await expect(page.getByRole("heading", { level: 1, name: "shop" })).toBeVisible();
  expect(await kept(page)).toBeUndefined();
});

test("the top bar shows Deploy's mark and the tab its favicon set (F-1, F-2)", async ({ page }) => {
  await signIn(page);
  await page.goto("/");
  const mark = page.getByRole("link", { name: "Halite Deploy" }).locator("svg");
  await expect(mark).toHaveAttribute("aria-hidden", "true");
  expect(await mark.boundingBox()).toMatchObject({ width: 24, height: 24 });
  const tile = await mark.locator("rect").evaluate((r) => getComputedStyle(r).fill);
  expect(tile).toBe("rgb(0, 122, 112)");
  // The theme menu's Dark turns it dark on a light system.
  await page.evaluate(() => document.documentElement.setAttribute("data-theme", "dark"));
  expect(await mark.locator("rect").evaluate((r) => getComputedStyle(r).fill)).toBe("rgb(0, 38, 34)");
  const icons = await page.locator('link[rel="icon"], link[rel="apple-touch-icon"]').evaluateAll((ls) => ls.map((l) => `${l.getAttribute("rel")} ${l.getAttribute("sizes") ?? ""} ${l.getAttribute("href")}`));
  expect(icons).toHaveLength(4);
  for (const icon of icons) {
    const href = icon.split(" ").pop() ?? "";
    expect(href).toMatch(/^\/_next\/static\/media\/deploy-/);
    expect((await page.request.get(href)).status()).toBe(200);
  }
});

const MOCK = "http://127.0.0.1:18080/__control";

test("the overview updates in place, and says when live updates pause (O-2)", async ({ page, request }) => {
  await signIn(page);
  await page.goto("/");
  const running = page.getByRole("region", { name: "Running now" });
  await expect(running.getByRole("link", { name: "Deploy v0.3.0 to blog" })).toBeVisible();
  await mark(page);
  try {
    await request.get(`${MOCK}/finished/on`);
    const attention = page.getByRole("region", { name: "Needs attention" });
    await expect(attention.getByRole("link", { name: "Deploy v0.3.0 to blog failed" })).toBeVisible({ timeout: 12_000 });
    await expect(running).toHaveCount(0);
    await expect(page.getByRole("status", { name: /^Loading/ })).toHaveCount(0);

    await request.get(`${MOCK}/down/on`);
    await expect(page.getByText("Live updates paused; reconnecting.")).toBeVisible({ timeout: 12_000 });
    // The data stays while paused.
    await expect(attention.getByRole("link", { name: "Deploy v0.3.0 to blog failed" })).toBeVisible();
    await request.get(`${MOCK}/down/off`);
    await expect(page.getByText("Live updates paused; reconnecting.")).toHaveCount(0, { timeout: 12_000 });
    expect(await kept(page)).toBe("kept");
  } finally {
    await request.get(`${MOCK}/down/off`);
    await request.get(`${MOCK}/finished/off`);
  }
});

test("the overview's rows, projects and servers read as CD-2 draws them (O-1, O-3, O-4)", async ({ page }) => {
  await signIn(page);
  await page.goto("/");
  const attention = page.getByRole("region", { name: "Needs attention" });
  const failed = attention.getByRole("link", { name: "Deploy v2.0.0 to shop failed" });
  await expect(failed).toHaveAccessibleDescription(/^Health check timed out\. v1\.4\.2 is still live\. · 2 h ago/);
  await expect(attention.getByRole("link", { name: "See the job" })).toHaveAttribute("href", "/jobs/45");
  await expect(attention.getByRole("link", { name: "edge is offline" })).toHaveAccessibleDescription("Never connected");
  await expect(page.getByRole("region", { name: "Running now" }).getByRole("link", { name: "Deploy v0.3.0 to blog" })).toHaveAccessibleDescription(/^Running for (\d+ min )?\d+ s · by dee$/);
  const projects = page.getByRole("region", { name: "Projects" }).getByRole("table");
  await expect(projects.getByRole("columnheader")).toHaveText(["Project", "Server", "Live", "Last job"]);
  await expect(projects.getByRole("row", { name: /shop prod v1\.4\.2 Succeeded/ })).toBeVisible();
  await expect(page.getByText("3 servers: 1 online, 1 offline, 1 revoked. See the servers")).toBeVisible();
});

test("History's columns stay on one line, and the long ones give way (H-1)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await signIn(page);
    await page.goto("/history");
    const rows = page.getByRole("table").getByRole("row");
    await expect(rows.nth(1)).toBeVisible();
    const cells = await page.getByRole("table").locator("tbody tr").first().locator("td").evaluateAll((tds) => tds.map((td) => getComputedStyle(td).whiteSpace));
    // What, Project (its name truncates), State, By, When, Took.
    expect(cells.slice(2)).toEqual(["nowrap", "nowrap", "nowrap", "nowrap"]);
    const project = page.getByRole("table").getByTitle("vclubroom-production-eu-west-1-blue");
    await expect(project).toHaveCSS("text-overflow", "ellipsis");
    // A one-line row is the compact control height plus its padding, not doubled.
    const height = await page.getByRole("row", { name: /Deploy v1\.5\.0 to vclubroom-prod Succeeded/ }).evaluate((tr) => tr.getBoundingClientRect().height);
    expect(height).toBeLessThan(50);
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("History's filter bar stays when the list fails to load (H-2)", async ({ page }) => {
  await signIn(page);
  await page.goto("/history?project=broken");
  await expect(page.getByRole("alert")).toContainText("Halite Deploy had a problem");
  await expect(page.getByLabel("Project")).toHaveValue("broken");
  await page.getByLabel("Project").selectOption("shop");
  await expect(page).toHaveURL(/\?project=shop$/);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("Show older jobs adds the next page below and keeps the place in the URL (H-5)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await signIn(page);
    await page.goto("/history");
    const links = page.getByRole("table").locator("tbody a");
    await expect(links).toHaveCount(6);
    const more = page.getByRole("button", { name: "Show older jobs" });
    await more.click();
    await expect(links).toHaveCount(11);
    await expect(page).toHaveURL(/before=55$/);
    await expect(page.getByRole("table").getByRole("link", { name: "Deploy v1.4.3 to vclubroom-prod" })).toBeVisible();
    // The button is gone (no more pages): focus moved to the first new row.
    await expect(page.getByRole("table").getByRole("link", { name: "Deploy v2.0.0 to vclubroom-prod" })).toBeFocused();
    // A reload comes back to the same list.
    await page.reload();
    await expect(links).toHaveCount(11);
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("By applies on Enter, not per keystroke (H-6)", async ({ page }) => {
  await signIn(page);
  await page.goto("/history");
  const by = page.getByLabel("By");
  await expect(by).toHaveAttribute("placeholder", "A login, for example lee-m");
  await by.pressSequentially("le");
  await page.waitForTimeout(600);
  await expect(page).toHaveURL(/\/history$/);
  await by.pressSequentially("e-m");
  await by.press("Enter");
  await expect(page).toHaveURL(/\?by=lee-m$/);
  await expect(page.getByRole("heading", { name: "No jobs match these filters." })).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(page).toHaveURL(/\/history$/);
});

test("on a phone the filters are one button and a sheet, with the values in words (H-7)", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await signIn(page);
  await page.goto("/history?state=failed&by=lee-m");
  await expect(page.getByText("State: Failed · By: lee-m")).toBeVisible();
  await page.getByRole("button", { name: "Filter (2)" }).click();
  const sheet = page.getByRole("dialog", { name: "Filters" });
  await expect(sheet).toBeVisible();
  await sheet.getByLabel("State").selectOption({ label: "Not started" });
  await expect(page).toHaveURL(/state=not-started/);
  await sheet.getByRole("button", { name: "Done" }).click();
  await expect(sheet).toHaveCount(0);
  await expect(page.getByText("State: Not started · By: lee-m")).toBeVisible();
});

test("at medium widths History keeps the table and puts Project, By and Took behind Columns (H-9)", async ({ page }) => {
  await page.setViewportSize({ width: 700, height: 800 });
  await signIn(page);
  await page.goto("/history");
  const table = page.getByRole("table");
  await expect(table).toBeVisible();
  await expect(table.getByRole("columnheader", { name: "What" })).toBeVisible();
  await expect(table.getByRole("columnheader", { name: "Project" })).toBeHidden();
  await page.getByText("Columns", { exact: true }).click();
  await page.getByRole("checkbox", { name: "Project" }).check();
  await expect(table.getByRole("columnheader", { name: "Project" })).toBeVisible();
  await expect(table.getByRole("columnheader", { name: "Took" })).toBeHidden();
});
