import { expect, test, type Page } from "@playwright/test";
import { MOCK_CONTROL } from "../playwright.config";
import { signIn } from "./pages";

// The behaviours the design review of the web pages asked for, beyond what each page shows.

/** Waits until the page is hydrated and its lazy parts have loaded, before pressing anything. */
async function ready(page: Page) {
  await page.waitForLoadState("networkidle");
  // networkidle can have fired before React hydrated what the server sent; a button pressed then
  // does nothing. React sets its props on an element when it hydrates it.
  await page.waitForFunction(() => [...document.querySelectorAll("button")].every((b) => Object.keys(b).some((k) => k.startsWith("__reactProps$"))));
}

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

// The design's web/proposals/marks/working/web/deploy-mark.svg: the hexagon with the up arrow cut out.
const DEPLOY_MARK_PATH = "M54.000 28.200L76.343 41.100L76.343 66.900L54.000 79.800L31.657 66.900L31.657 41.100ZM54.000 41.000L66.480 54.000H59.200V67.000H48.800V54.000H41.520Z";

test("the top bar shows Deploy's mark and the tab its favicon set (F-1, F-2)", async ({ page }) => {
  await signIn(page);
  await page.goto("/");
  const mark = page.getByRole("link", { name: "Halite Deploy" }).locator("svg");
  await expect(mark).toHaveAttribute("aria-hidden", "true");
  expect(await mark.boundingBox()).toMatchObject({ width: 24, height: 24 });
  // The working mark's small drawing: one path, no tile, edge or letters, in --halite-mark-ink.
  await expect(mark.locator("*")).toHaveCount(1);
  const path = mark.locator("path");
  expect(await mark.getAttribute("viewBox")).toBe("27 27 54 54");
  expect(await path.getAttribute("d")).toBe(DEPLOY_MARK_PATH);
  expect(await path.evaluate((p) => getComputedStyle(p).fill)).toBe("rgb(0, 122, 112)");
  // The theme menu's Dark turns it dark on a light system.
  await page.evaluate(() => document.documentElement.setAttribute("data-theme", "dark"));
  expect(await path.evaluate((p) => getComputedStyle(p).fill)).toBe("rgb(4, 197, 181)");
  const icons = await page.locator('link[rel="icon"], link[rel="apple-touch-icon"]').evaluateAll((ls) => ls.map((l) => `${l.getAttribute("rel")} ${l.getAttribute("sizes") ?? ""} ${l.getAttribute("href")}`));
  expect(icons).toHaveLength(4);
  for (const icon of icons) {
    const href = icon.split(" ").pop() ?? "";
    expect(href).toMatch(/^\/_next\/static\/media\/deploy-/);
    const res = await page.request.get(href);
    expect(res.status()).toBe(200);
    // The SVG favicon is the same drawing, light and dark by the system's choice.
    if (href.endsWith(".svg")) {
      const svg = await res.text();
      expect(svg.match(/<path /g)).toHaveLength(1);
      expect(svg).toContain(`d="${DEPLOY_MARK_PATH}"`);
      expect(svg).toContain("path{fill:#007a70}@media (prefers-color-scheme:dark){path{fill:#04c5b5}}");
    }
  }
});

const MOCK = MOCK_CONTROL;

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
  await expect(page.getByRole("region", { name: "Running now" }).getByRole("link", { name: "Deploy v0.3.0 to blog" })).toHaveAccessibleDescription(/^Running for (\d+ min )?\d+ s · by ana-r$/);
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
    const height = await page.getByRole("row", { name: /^Deploy v1\.5\.0 to vclubroom-prod vclubroom-prod Succeeded/ }).evaluate((tr) => tr.getBoundingClientRect().height);
    expect(height).toBeLessThan(50);
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("History's filter bar stays when the list fails to load (H-2)", async ({ page }) => {
  await signIn(page);
  await page.goto("/history?project=broken");
  const failed = page.getByRole("alert").filter({ hasText: "Halite Deploy had a problem" });
  await expect(failed).toContainText("Halite Deploy is restarting. Try again in a moment.");
  await expect(failed.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(page.getByLabel("Project")).toHaveValue("broken");
  await page.getByLabel("Project").selectOption("shop");
  await expect(page).toHaveURL(/\?project=shop$/);
  await expect(failed).toHaveCount(0);
});

test("Show older jobs adds the next page below and keeps the place in the URL (H-5)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await signIn(page);
    await page.goto("/history");
    await ready(page);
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
  await ready(page);
  const by = page.getByRole("searchbox", { name: "By" });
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
  await expect(page.getByRole("main").getByText("State: Failed · By: lee-m")).toBeVisible();
  await page.getByRole("button", { name: "Filter (2)" }).click();
  const sheet = page.getByRole("dialog", { name: "Filters" });
  await expect(sheet).toBeVisible();
  await sheet.getByLabel("State").selectOption({ label: "Not started" });
  await expect(page).toHaveURL(/state=not-started/);
  await sheet.getByRole("button", { name: "Done" }).click();
  await expect(sheet).toHaveCount(0);
  await expect(page.getByRole("main").getByText("State: Not started · By: lee-m")).toBeVisible();
});

test("at medium widths History keeps the table and puts Project, By and Took behind Columns (H-9)", async ({ page }) => {
  await page.setViewportSize({ width: 700, height: 800 });
  await signIn(page);
  await page.goto("/history");
  await ready(page);
  const table = page.getByRole("table");
  await expect(table).toBeVisible();
  await expect(table.getByRole("columnheader", { name: "What" })).toBeVisible();
  await expect(table.getByRole("columnheader", { name: "Project" })).toBeHidden();
  await page.getByText("Columns", { exact: true }).click();
  await page.getByRole("checkbox", { name: "Project" }).check();
  await expect(table.getByRole("columnheader", { name: "Project" })).toBeVisible();
  await expect(table.getByRole("columnheader", { name: "Took" })).toBeHidden();
});

test("the job page is laid out as CD-5: status row, result panel, actions in a row (J-1 to J-4, J-10)", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/54");
  await expect(page).toHaveTitle("Deploy v2.0.0 to vclubroom-prod · Halite Deploy");
  const header = page.locator("main header");
  await expect(header.getByText(/^by lee-m · started \d\d:\d\d · took 1 min 4 s$/)).toBeVisible();
  await expect(header.getByText("Job 54 · Live before: v1.4.2 · Live after: v2.0.0")).toBeVisible();
  // One panel, no "Result" heading.
  await expect(page.getByRole("heading", { name: "Result" })).toHaveCount(0);
  await expect(page.getByText("Health check timed out after 60 s. vclubroom-prod is now running v2.0.0.")).toBeVisible();
  // The main action is primary and doesn't stretch.
  const rollBack = page.getByRole("button", { name: "Roll back to v1.4.2…" });
  const width = (await rollBack.boundingBox())?.width ?? 0;
  expect(width).toBeLessThan(300);
  await expect(page.getByRole("link", { name: "Download output" }).first()).toBeVisible();

  await page.goto("/jobs/55");
  await expect(page.locator("main header").getByText(/^by lee-m · 2 h ago$/)).toBeVisible();
  await expect(page.locator("main header").getByText("Job 55 · Live: v1.5.0")).toBeVisible();
});

test("busy: Deploy again is off while the other job runs, with a link to it (J-7)", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/55");
  const again = page.getByRole("button", { name: "Deploy again…" });
  await expect(again).toBeDisabled();
  await expect(again).toHaveAccessibleDescription("Deploy is off while job 61 is running.");
  await expect(page.getByRole("link", { name: "job 61" })).toHaveAttribute("href", "/jobs/61");
});

test("a rejected job names the server and the program; a rollback names its version (J-5, J-6)", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/53");
  // The server refuses, not the project (pattern 6).
  // The starter's panel: the bold lead "<title> didn't start.", then the refusal and its check line.
  await expect(page.locator("main p strong", { hasText: "Deploy v1.5.0 didn't start." })).toBeVisible();
  await expect(page.locator("main p", { hasText: "edge-1 refused: its halite-host doesn't manage this project." })).toBeVisible();
  await expect(page.getByText("Check halite-host's config file on edge-1.")).toBeVisible();
  await expect(page.locator("code", { hasText: "halite-host" }).first()).toHaveCSS("font-family", /mono/i);
  // halite-host's other setup refusals, in pattern 6's words (round 2 decisions), with the same lead.
  for (const [id, lead, words] of [
    [62, "Deploy v1.6.0-rc.1 didn't start.", "vclubroom-prod-1 refused: vclubroom-prod doesn't take release candidates such as v1.6.0-rc.1. Set release_candidates for it in halite-host's config file on vclubroom-prod-1."],
    [63, "Deploy v1.5.0 didn't start.", "vclubroom-prod-1 couldn't start vclubroom-prod's deploy script. Check its path and permissions in halite-host's config file on vclubroom-prod-1."],
    [64, "Deploy v1.5.0 didn't start.", "vclubroom-prod-1 couldn't record the job, so it didn't run it. Check the disk and halite-host's state folder on vclubroom-prod-1."],
  ] as const) {
    await page.goto(`/jobs/${id}`);
    const panel = page.locator("main p", { hasText: words });
    await expect(panel).toHaveText(`${lead} ${words}`);
    await expect(panel.locator("strong")).toHaveText(lead);
  }
  // The host's own error is in the output, not the panel.
  await page.goto("/jobs/63");
  await expect(page.getByRole("log", { name: "Output" })).toContainText("Permission denied (os error 13)");
  await expect(page.locator("main p", { hasText: "os error" })).toHaveCount(0);
  await page.goto("/jobs/57");
  await expect(page.getByRole("heading", { level: 1, name: "Roll back vclubroom-prod to v1.4.1" })).toBeVisible();
  await expect(page.getByText("Rolled back to v1.4.1. vclubroom-prod is running v1.4.1.")).toBeVisible();
});

test("a long output shows its last 2,000 lines, loads earlier ones, and downloads in full (L-1)", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/54");
  await ready(page);
  const output = page.getByRole("log", { name: "Output" });
  await expect(output.locator("[data-seq]")).toHaveCount(2000);
  await expect(page.getByText("Showing the last 2,000 lines.")).toBeVisible();
  await expect(output.locator("[data-seq]").first()).toHaveAttribute("data-seq", "1501");
  await page.getByRole("button", { name: "Show earlier lines" }).click();
  await expect(output.locator("[data-seq]")).toHaveCount(3500);
  await expect(page.getByText("Showing the last")).toHaveCount(0);
  const download = page.waitForEvent("download");
  await page.getByRole("link", { name: "Download output" }).first().click();
  const file = await download;
  expect(file.suggestedFilename()).toBe("deploy-v2.0.0-vclubroom-prod-54.log");
  const text = await (await file.createReadStream()).toArray();
  expect(Buffer.concat(text).toString().split("\n").filter(Boolean)).toHaveLength(3500);
});

test("Copy says how many lines it copied, or that it couldn't (L-5)", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await signIn(page);
  await page.goto("/jobs/42");
  await ready(page);
  await page.getByRole("button", { name: "Copy" }).click();
  await expect(page.getByRole("button", { name: "Copied 3 lines" })).toBeVisible();
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { value: { writeText: () => Promise.reject(new Error("refused")) } }));
  await page.getByRole("button", { name: "Copy" }).click({ timeout: 5_000 });
  await expect(page.getByRole("button", { name: "Couldn't copy. Select the text instead." })).toBeVisible();
});

test("Follow is a toggle in the output's header while the job runs (L-2)", async ({ page }) => {
  await signIn(page);
  await page.goto("/jobs/61");
  await ready(page);
  const follow = page.getByRole("button", { name: "Follow" });
  await expect(follow).toHaveAttribute("aria-pressed", "true");
  // On is selected (the accent tint), not an outlined "press me"; off is quiet.
  const subtle = await page.evaluate(() => {
    const probe = document.createElement("span");
    probe.style.color = "var(--halite-color-accent-subtle)";
    document.body.append(probe);
    const colour = getComputedStyle(probe).color;
    probe.remove();
    return colour;
  });
  await expect(follow).toHaveCSS("background-color", subtle);
  await expect(follow).toHaveCSS("border-top-color", "rgba(0, 0, 0, 0)");
  await follow.click();
  await expect(follow).toHaveAttribute("aria-pressed", "false");
  await page.mouse.move(0, 0);
  await expect(follow).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
  await page.goto("/jobs/58");
  await expect(page.getByRole("button", { name: "Follow" })).toHaveCount(0);
});

test("the confirmation's role and focus follow pattern 2 (C-2, C-6, C-7)", async ({ page, request }) => {
  await request.get(`${MOCK}/confirmed/off`);
  await signIn(page);
  // A deploy is a plain dialog: focus on its first field (the acknowledgement here).
  await page.goto("/projects/shop");
  await ready(page);
  await page.getByRole("row", { name: /v2\.0\.0/ }).getByRole("button", { name: "Deploy…" }).click();
  const deploy = page.getByRole("dialog", { name: "Deploy v2.0.0 to shop?" });
  await expect(deploy).toBeVisible();
  await expect(deploy.getByRole("checkbox")).toBeFocused();
  // The disabled reason sits on its own line above the buttons.
  const reason = deploy.getByText("Tick the box above first.");
  const reasonBox = await reason.boundingBox();
  const cancelBox = await deploy.getByRole("button", { name: "Cancel" }).boundingBox();
  expect((reasonBox?.y ?? 0) + (reasonBox?.height ?? 0)).toBeLessThanOrEqual(cancelBox?.y ?? 0);
  await page.keyboard.press("Escape");
  // Without a field, the confirm button.
  await page.getByRole("row", { name: /v1\.5\.0/ }).getByRole("button", { name: "Deploy…" }).click();
  await expect(page.getByRole("dialog", { name: "Deploy v1.5.0 to shop?" }).getByRole("button", { name: "Deploy v1.5.0" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("row", { name: /v1\.5\.0/ }).getByRole("button", { name: "Deploy…" })).toBeFocused();
  // Abandon is danger: an alertdialog with focus on its question.
  await page.goto("/jobs/56");
  await ready(page);
  await page.getByRole("button", { name: "Abandon job…" }).click();
  const abandon = page.getByRole("alertdialog", { name: "Abandon job 56 on vclubroom-staging?" });
  await expect(abandon).toBeVisible();
  await expect(abandon.getByRole("heading", { name: "Abandon job 56 on vclubroom-staging?" })).toBeFocused();
});

test("a conflict links the job that holds the project (C-4)", async ({ page, request }) => {
  await request.get(`${MOCK}/confirmed/on`);
  try {
    await signIn(page);
    await page.goto("/jobs/50");
    await ready(page);
    await page.getByRole("button", { name: "Deploy again…" }).click();
    const dialog = page.getByRole("dialog", { name: "Deploy v1.4.3 to vclubroom-prod again?" });
    await dialog.getByRole("button", { name: "Deploy v1.4.3" }).click();
    await expect(dialog.getByRole("alert")).toContainText("Another job for vclubroom-prod hasn't finished yet. See job 61");
    await expect(dialog.getByRole("link", { name: "See job 61" })).toHaveAttribute("href", "/jobs/61");
    // Sending again can't work until job 61 ends: the confirm button is off, saying what to do; the
    // conflict itself is said once, in the red line.
    const confirm = dialog.getByRole("button", { name: "Deploy v1.4.3" });
    await expect(confirm).toBeDisabled();
    await expect(confirm).toHaveAccessibleDescription("Close this and try again once job 61 finishes.");
    await expect(dialog.getByText("Close this and try again once job 61 finishes.")).toBeVisible();
    await expect(dialog.getByText(/busy|hasn.t finished/)).toHaveCount(1);
  } finally {
    await request.get(`${MOCK}/confirmed/off`);
  }
});

test("a moved rollback target is refetched and offered (C-4)", async ({ page, request }) => {
  await request.get(`${MOCK}/confirmed/on`);
  try {
    await signIn(page);
    await page.goto("/jobs/54");
    await ready(page);
    await page.getByRole("button", { name: "Roll back to v1.4.2…" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Roll back to v1.4.2" }).click();
    const moved = page.getByRole("dialog", { name: "The version before the live one is now v1.4.0. Roll back to v1.4.0?" });
    await expect(moved).toBeVisible();
    // The body names the new target too.
    await expect(moved.getByText("The server restarts vclubroom-prod with v1.4.0. You can deploy v2.0.0 again afterwards.")).toBeVisible();
    await expect(moved.getByText(/with v1\.4\.2/)).toHaveCount(0);
    await moved.getByRole("button", { name: "Roll back to v1.4.0" }).click();
    await expect(page).toHaveURL(/\/jobs\/58$/);
  } finally {
    await request.get(`${MOCK}/confirmed/off`);
  }
});

test("a Halite ID account confirms there and comes back to the same confirmation (C-8)", async ({ page, request }) => {
  await request.get(`${MOCK}/confirmed/off`);
  await request.get(`${MOCK}/idAccount/on`);
  try {
    await signIn(page);
    // The Rust app's /auth/again sends the person back to `next` once Halite ID confirms.
    let next = "";
    await page.route("**/auth/again?*", (route) => {
      next = new URL(route.request().url()).searchParams.get("next") ?? "";
      return route.fulfill({ status: 303, headers: { location: next } });
    });
    await page.goto("/projects/shop?from=test");
    await ready(page);
    await page.getByRole("row", { name: /v2\.0\.0/ }).getByRole("button", { name: "Deploy…" }).click();
    const dialog = page.getByRole("dialog", { name: "Deploy v2.0.0 to shop?" });
    await dialog.getByRole("checkbox").check();
    await dialog.getByRole("button", { name: "Deploy v2.0.0" }).click();
    await dialog.getByLabel("The 6-digit code from your authenticator app").fill("123456");
    await dialog.getByRole("button", { name: "Deploy v2.0.0" }).click();
    await expect(dialog.getByText("Your account signs in with Halite ID, so you confirm it's you there. You come back to this confirmation afterwards.")).toBeVisible();
    const viaId = dialog.getByRole("button", { name: "Confirm with Halite ID" });
    await expect(viaId).toBeFocused();
    await expect(dialog.getByRole("button", { name: "Deploy v2.0.0" })).toHaveCount(0);
    await viaId.click();
    await expect(page).toHaveURL(/\/projects\/shop\?from=test$/);
    expect(next).toMatch(/^\/projects\/shop\?from=test#resume-[0-9a-f-]{36}$/);
    const back = page.getByRole("dialog", { name: "Deploy v2.0.0 to shop?" });
    await expect(back).toBeVisible();
    await expect(back.getByRole("checkbox")).toBeChecked();
    await expect(back.getByRole("button", { name: "Deploy v2.0.0" })).toBeFocused();
    expect(await page.evaluate(() => Object.keys(sessionStorage).filter((k) => k.startsWith("halite-deploy-resume-")))).toEqual([]);
  } finally {
    await request.get(`${MOCK}/idAccount/off`);
  }
});

test("a failed hole says what happened and tries again, by itself and on request (E-1)", async ({ page, request }) => {
  await request.get(`${MOCK}/down/on`);
  try {
    await signIn(page);
    await page.goto("/");
    const failed = page.getByRole("alert").filter({ hasText: "Halite Deploy had a problem" });
    await expect(failed).toContainText("Halite Deploy is restarting. Try again in a moment.");
    await request.get(`${MOCK}/down/off`);
    await failed.getByRole("button", { name: "Try again" }).click();
    await expect(failed).toHaveCount(0);
    await expect(page.getByRole("region", { name: "Projects" })).toBeVisible();

    // By itself, 5 s after it failed.
    await request.get(`${MOCK}/down/on`);
    await page.reload();
    await expect(failed).toBeVisible();
    await request.get(`${MOCK}/down/off`);
    await expect(failed).toHaveCount(0, { timeout: 9_000 });
  } finally {
    await request.get(`${MOCK}/down/off`);
  }
  // Can't reach is calm, with a warning glyph.
  await page.goto("/history?project=unreachable");
  const away = page.getByRole("alert").filter({ hasText: "Couldn't reach Halite Deploy" });
  await expect(away).toContainText("It didn't answer in 20 s. Check that it's running, then try again.");
  await expect(away.getByRole("button", { name: "Try again" })).toBeVisible();
});

test("offline, a failed hole says so and has no button (E-1)", async ({ page, context }) => {
  await signIn(page);
  await page.goto("/history?project=unreachable");
  await expect(page.getByRole("alert").filter({ hasText: "Couldn't reach Halite Deploy" })).toBeVisible();
  await context.setOffline(true);
  const offline = page.getByRole("alert").filter({ hasText: "You're offline" });
  await expect(offline).toContainText("Halite Deploy needs a connection to load this. It loads as soon as you're back online.");
  await expect(offline.getByRole("button")).toHaveCount(0);
  await context.setOffline(false);
});

test("relative times keep up without a reload (T-1)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await page.clock.install();
    await signIn(page);
    await page.goto("/history");
    const time = page.getByRole("table").getByRole("row", { name: /Deploy v1\.5\.0 to vclubroom-prod/ }).locator("time");
    await expect(time).toHaveText(/^\d+ min ago$/);
    const before = Number((await time.textContent())?.split(" ")[0]);
    await page.clock.runFor(2 * 60_000);
    await expect(time).toHaveText(`${before + 2} min ago`);
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("Sign out posting: it ends the session, clears the cookie and goes to sign-in (F-4)", async ({ page, request }) => {
  const before = ((await (await request.get(`${MOCK.replace("/__control", "")}/__ended`)).json()) as { ended: number }).ended;
  await signIn(page);
  // Sign-in is the Rust app's page.
  await page.route("**/login", (route) => route.fulfill({ status: 200, contentType: "text/html", body: "<!doctype html><title>Sign in</title><h1>Sign in</h1>" }));
  await page.goto("/");
  await ready(page);
  await page.getByRole("button", { name: "lee-m Your role: admin" }).click();
  const menu = page.getByRole("menu");
  await expect(menu.getByRole("menuitem", { name: "Your account" })).toHaveAttribute("href", "/account");
  // Not a link any more: an action that posts.
  await expect(menu.getByRole("menuitem", { name: "Sign out" })).not.toHaveAttribute("href", /./);
  await menu.getByRole("menuitem", { name: "Sign out" }).click();
  await expect(page).toHaveURL(/\/login$/);
  await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
  expect((await page.context().cookies()).filter((c) => c.name === "halite")).toEqual([]);
  const after = ((await (await request.get(`${MOCK.replace("/__control", "")}/__ended`)).json()) as { ended: number }).ended;
  expect(after).toBe(before + 1);
});

test("when the account can't load, the slot keeps its place and its menu; Admin waits for the role (R-2)", async ({ page, request }) => {
  await request.get(`${MOCK}/down/on`);
  try {
    await signIn(page);
    await page.goto("/");
    await expect(page.getByRole("alert").filter({ hasText: "Halite Deploy had a problem" })).toBeVisible();
    const slot = page.getByRole("button", { name: "Your account didn't load" });
    await expect(slot).toBeVisible();
    await slot.click();
    const menu = page.getByRole("menu");
    await expect(menu.getByRole("menuitem", { name: "Your account" })).toBeVisible();
    await expect(menu.getByRole("menuitem", { name: "Sign out" })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("link", { name: "Users" })).toHaveCount(0);
  } finally {
    await request.get(`${MOCK}/down/off`);
  }
});

test("the loading shell's rail already has the Admin section (R-3)", async ({ page, request }) => {
  await request.get(`${MOCK}/slow/on`);
  try {
    await signIn(page);
    await page.goto("/", { waitUntil: "commit" });
    await expect(page.getByRole("status", { name: /^Loading/ }).first()).toBeVisible();
    await expect(page.getByRole("link", { name: "Users" }).first()).toBeAttached();
    await expect(page.getByRole("button", { name: "lee-m Your role: admin" })).toBeVisible();
  } finally {
    await request.get(`${MOCK}/slow/off`);
  }
});

test("a lost project's last job has its time; waiting and running don't (O-4)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await signIn(page);
    await page.goto("/");
    const projects = page.getByRole("region", { name: "Projects" }).getByRole("table");
    const lastJob = (project: string) => projects.locator("tbody tr").filter({ has: page.getByRole("link", { name: project, exact: true }) }).locator("td").last();
    await expect(lastJob("vclubroom-staging")).toHaveText(/^Lost 1\d min ago$/);
    await expect(lastJob("vclubroom-qa")).toHaveText("Running");
    await expect(lastJob("vclubroom-production-eu-west-1-blue")).toHaveText("Waiting");
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("History's What takes the spare width: a long title takes two lines at most (H-1, H-5)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await page.setViewportSize({ width: 1280, height: 900 });
    await signIn(page);
    await page.goto("/history");
    const lines = (name: string) =>
      page.getByRole("table").getByRole("link", { name }).evaluate((a) => {
        // Lines: the link's fragments, a new one wherever a fragment starts lower down.
        const tops = [...a.querySelectorAll("span"), a].flatMap((e) => [...e.getClientRects()].map((r) => r.top)).sort((x, y) => x - y);
        return tops.filter((t, i) => i === 0 || t - (tops[i - 1] ?? t) > 8).length;
      });
    const long = "Deploy v12.40.3-rc.17+build.2026.12.08 to vclubroom-production-eu-west-1-blue";
    expect(await lines(long)).toBeLessThanOrEqual(2);
    await expect(page.getByRole("table").getByTitle("vclubroom-production-eu-west-1-blue")).toHaveCSS("max-width", "192px");
    await page.getByRole("button", { name: "Show older jobs" }).click();
    await expect(page.getByRole("table").locator("tbody a")).toHaveCount(11);
    expect(await lines(long)).toBeLessThanOrEqual(2);
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("a hovered title underlines its version and project too (R-1)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await signIn(page);
    await page.goto("/history");
    const link = page.getByRole("table").getByRole("link", { name: "Deploy v1.5.0 to vclubroom-prod" }).first();
    await link.hover();
    const decorations = await link.evaluate((a) => {
      const line = getComputedStyle(a).textDecorationLine;
      const parts = [...a.querySelectorAll("span")].filter((s) => getComputedStyle(s).display === "inline-block");
      return { link: line, parts: parts.map((s) => getComputedStyle(s).textDecorationLine) };
    });
    expect(decorations.link).toContain("underline");
    expect(decorations.parts.length).toBeGreaterThan(0);
    for (const part of decorations.parts) expect(part).toContain("underline");
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("every state's glyph keeps the same gap to its word, Running included (R-4, S-2)", async ({ page, request }) => {
  await request.get(`${MOCK}/rich/on`);
  try {
    await signIn(page);
    await page.goto("/history");
    await expect(page.getByRole("table").getByText("Running", { exact: true })).toBeVisible();
    // The glyph's box holds all of it now (the running arc is drawn inside), so the gap is from the box to the word.
    const gaps = await page.getByRole("table").locator("tbody td:nth-child(3)").evaluateAll((tds) =>
      tds.map((td) => {
        const word = [...td.querySelectorAll("span")].find((s) => s.children.length === 0 && s.textContent);
        const glyph = word?.previousElementSibling;
        const box = glyph?.getBoundingClientRect();
        const svg = glyph?.querySelector("svg")?.getBoundingClientRect();
        const overshoot = getComputedStyle(glyph as Element, "::after").content !== "none";
        return { word: word?.textContent, gap: Math.round((word?.getBoundingClientRect().left ?? 0) - (box?.right ?? 0)), inside: !!svg && !!box && svg.left >= box.left - 0.5 && svg.right <= box.right + 0.5, overshoot };
      }),
    );
    expect(new Set(gaps.map((g) => g.word))).toContain("Running");
    for (const g of gaps) expect(g, g.word ?? "").toMatchObject({ gap: gaps[0]?.gap, inside: true, overshoot: false });
  } finally {
    await request.get(`${MOCK}/rich/off`);
  }
});

test("a /me slower than 2 s gives the frame with the failed slot, and the sections still load (R-3)", async ({ page, request }) => {
  await request.get(`${MOCK}/slowMe/on`);
  try {
    await signIn(page);
    await page.goto("/");
    // /me answers after 3 s; with the shared 20 s the slot would have waited and shown lee-m.
    await expect(page.getByRole("button", { name: "Account menu. Your account didn't load." })).toBeVisible();
    await expect(page.getByRole("link", { name: "Users" })).toHaveCount(0);
    await expect(page.getByRole("region", { name: "Projects" }).getByRole("link", { name: "shop" }).first()).toBeVisible();
    await expect(page.getByRole("region", { name: "Running now" })).toBeVisible();
    // No failed hole (Next.js's own route announcer is an empty alert).
    await expect(page.getByRole("alert").filter({ hasText: /\S/ })).toHaveCount(0);
  } finally {
    await request.get(`${MOCK}/slowMe/off`);
  }
});
