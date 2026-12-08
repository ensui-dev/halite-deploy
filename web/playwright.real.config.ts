import { randomBytes } from "node:crypto";
import { join } from "node:path";
import { defineConfig } from "@playwright/test";

// The pages against the real Rust API (crates/halite-deploy/examples/e2e-server.rs) on a
// throwaway PostgreSQL database, instead of the stand-in: `pnpm e2e:real`, after
// `cargo build --example e2e-server`.
const API_PORT = 18081;
const WEB_PORT = 13001;
export const SESSION_COOKIE = "halite";
export const COOKIE_FILE = join(import.meta.dirname, "test-results", "e2e-session");
/** A second signed-in person's cookie (a viewer), for the test that signs out. */
export const SIGN_OUT_COOKIE_FILE = `${COOKIE_FILE}-sign-out`;
process.env.E2E_FRONTEND_SECRET ??= randomBytes(24).toString("base64url");
const env = {
  HALITE_API_URL: `http://127.0.0.1:${API_PORT}`,
  HALITE_FRONTEND_SECRET: process.env.E2E_FRONTEND_SECRET,
  HALITE_SESSION_COOKIE: SESSION_COOKIE,
  HALITE_PUBLIC_URL: `http://127.0.0.1:${WEB_PORT}`,
  NEXT_TELEMETRY_DISABLED: "1",
};

export default defineConfig({
  testDir: "e2e-real",
  outputDir: "test-results/real",
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  use: {
    baseURL: `http://127.0.0.1:${WEB_PORT}`,
    ...(process.env.CHROMIUM_PATH ? { launchOptions: { executablePath: process.env.CHROMIUM_PATH } } : {}),
  },
  webServer: [
    {
      command: "../target/debug/examples/e2e-server",
      port: API_PORT,
      env: { ...env, E2E_API_PORT: String(API_PORT), E2E_COOKIE_FILE: COOKIE_FILE },
      timeout: 60_000,
    },
    { command: `pnpm exec next start --hostname 127.0.0.1 --port ${WEB_PORT}`, port: WEB_PORT, env, timeout: 60_000 },
  ],
});
