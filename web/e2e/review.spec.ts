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
