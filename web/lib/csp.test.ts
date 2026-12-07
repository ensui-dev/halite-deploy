import { THEME_SCRIPT_HASH } from "@halite/chrome";
import { describe, expect, it } from "vitest";
import { SCRIPT_HASHES, signedInCsp } from "./csp";

describe("the signed-in CSP (option B)", () => {
  it("allows the app's files, this view's nonce and the listed fixed scripts, nothing inline", () => {
    const { nonce, policy } = signedInCsp(true);
    const scripts = policy.split("; ").find((d) => d.startsWith("script-src "));
    expect(scripts).toBe(`script-src 'self' 'nonce-${nonce}' ${SCRIPT_HASHES.map((h) => `'${h}'`).join(" ")}`);
    expect(policy).not.toMatch(/unsafe-inline|strict-dynamic|unsafe-eval/);
    expect(policy).toContain("upgrade-insecure-requests");
    expect(SCRIPT_HASHES).toContain(THEME_SCRIPT_HASH);
  });

  it("makes a fresh nonce for every view", () => {
    expect(signedInCsp(true).nonce).not.toBe(signedInCsp(true).nonce);
  });

  it("allows React Aria's style element by hash, and nothing else inline for styles", () => {
    const styles = signedInCsp(false).policy.split("; ").find((d) => d.startsWith("style-src "));
    expect(styles).toMatch(/^style-src 'self'( 'sha256-[A-Za-z0-9+/]+=*')+$/);
    expect(signedInCsp(false).policy).not.toContain("upgrade-insecure-requests");
  });
});
