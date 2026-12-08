import { randomBytes } from "node:crypto";
import { defineConfig } from "@playwright/test";

// The stand-in API's port; E2E_API_PORT moves it when another program holds 18080.
const API_PORT = Number(process.env.E2E_API_PORT ?? 18080);
/** Where a test flips the stand-in API's switches (/__control/<name>/<on|off>). */
export const MOCK_CONTROL = `http://127.0.0.1:${API_PORT}/__control`;
const WEB_PORT = 13000;
export const SESSION_COOKIE = "halite";
// Workers load this file again; the secret must stay the same as the servers', so it's passed
// on through the environment.
process.env.E2E_FRONTEND_SECRET ??= randomBytes(24).toString("base64url");
const env = {
  HALITE_API_URL: `http://127.0.0.1:${API_PORT}`,
  // Made fresh for each run and shared by the stand-in API and the app.
  HALITE_FRONTEND_SECRET: process.env.E2E_FRONTEND_SECRET,
  HALITE_SESSION_COOKIE: SESSION_COOKIE,
  HALITE_PUBLIC_URL: `http://127.0.0.1:${WEB_PORT}`,
  NEXT_TELEMETRY_DISABLED: "1",
};

export default defineConfig({
  testDir: "e2e",
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  use: {
    baseURL: `http://127.0.0.1:${WEB_PORT}`,
    // Locally, the system's Chromium (CHROMIUM_PATH); CI installs Playwright's own.
    ...(process.env.CHROMIUM_PATH ? { launchOptions: { executablePath: process.env.CHROMIUM_PATH } } : {}),
  },
  webServer: [
    { command: "node e2e/mock-api.mjs", port: API_PORT, env: { ...env, MOCK_API_PORT: String(API_PORT) } },
    { command: `pnpm exec next start --hostname 127.0.0.1 --port ${WEB_PORT}`, port: WEB_PORT, env, timeout: 60_000 },
  ],
});
