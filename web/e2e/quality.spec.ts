import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import { gzipSync } from "node:zlib";
import { PAGES, signIn } from "./pages";

// The four themes (C.12): light and dark, each also with the system asking for more contrast.
const THEMES = [
  { name: "light", colorScheme: "light", contrast: "no-preference" },
  { name: "dark", colorScheme: "dark", contrast: "no-preference" },
  { name: "light, more contrast", colorScheme: "light", contrast: "more" },
  { name: "dark, more contrast", colorScheme: "dark", contrast: "more" },
] as const;

for (const [path, { jsGzipBudget }] of Object.entries(PAGES)) {
  for (const theme of THEMES) {
    test(`${path} passes axe in the ${theme.name} theme`, async ({ page }) => {
      await signIn(page);
      await page.emulateMedia({ colorScheme: theme.colorScheme, contrast: theme.contrast });
      await page.goto(path);
      await page.waitForLoadState("networkidle");
      const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"]).analyze();
      expect(results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
    });
  }

  test(`${path} stays within its budgets`, async ({ page }) => {
    await signIn(page);
    const scripts: Promise<number>[] = [];
    const fonts: string[] = [];
    page.on("response", (r) => {
      const url = new URL(r.url());
      if (url.pathname.endsWith(".js")) scripts.push(r.body().then((b) => gzipSync(b).length));
      if (/\.(woff2?|ttf|otf)$/.test(url.pathname)) fonts.push(url.pathname);
    });
    await page.addInitScript(() => {
      (window as unknown as { cls: number }).cls = 0;
      new PerformanceObserver((list) => {
        for (const e of list.getEntries() as unknown as { value: number; hadRecentInput: boolean }[]) {
          if (!e.hadRecentInput) (window as unknown as { cls: number }).cls += e.value;
        }
      }).observe({ type: "layout-shift", buffered: true });
    });
    await page.goto(path);
    await page.waitForLoadState("networkidle");
    const js = (await Promise.all(scripts)).reduce((a, b) => a + b, 0);
    expect(js, `JavaScript, gzip bytes (budget ${jsGzipBudget})`).toBeLessThanOrEqual(jsGzipBudget);
    expect(fonts.length, `font files: ${fonts.join(", ")}`).toBeLessThanOrEqual(2);
    expect(await page.evaluate(() => (window as unknown as { cls: number }).cls)).toBeLessThan(0.1);
  });
}

for (const theme of THEMES) {
  test(`the confirmation dialog passes axe in the ${theme.name} theme`, async ({ page }) => {
    await signIn(page);
    await page.emulateMedia({ colorScheme: theme.colorScheme, contrast: theme.contrast });
    await page.goto("/projects/shop");
    await page.getByRole("row", { name: /v2\.0\.0/ }).getByRole("button", { name: "Deploy…" }).click();
    await expect(page.getByRole("alertdialog")).toBeVisible();
    const results = await new AxeBuilder({ page }).include("[role=alertdialog]").withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"]).analyze();
    expect(results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
  });
}
