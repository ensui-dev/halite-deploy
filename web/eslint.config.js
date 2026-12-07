import shared from "@halite/config/eslint";

export default [
  { ignores: ["node_modules/", ".next/", "next-env.d.ts", "playwright-report/", "test-results/", "lib/api/schema.d.ts"] },
  ...shared,
  // Node scripts and test tooling.
  {
    files: ["e2e/**/*.ts", "e2e/**/*.mjs", "e2e-real/**/*.ts", "scripts/**/*.mjs", "playwright.config.ts", "playwright.real.config.ts"],
    languageOptions: { globals: { process: "readonly", console: "readonly", URL: "readonly" } },
  },
];
