import { THEME_SCRIPT_HASH } from "@halite/chrome";
import { buildCsp, newNonce } from "@halite/config/csp";
import { STYLE_ATTRIBUTES, STYLE_ELEMENTS } from "@halite/ui";

/**
 * The fixed inline scripts a page may carry besides the nonce'd ones: the theme script, and the
 * one React prerenders before a request exists (its timing script, the same text on every
 * page). The end-to-end test loads every page and fails on any CSP violation, so a Next.js or
 * React upgrade that adds another is caught.
 */
export const SCRIPT_HASHES = [THEME_SCRIPT_HASH, "sha256-7mu4H06fwDCjmnxxr/xNHyuQC6pLTHr4M2E4jXw5WZs="] as const;

/** The policy for one signed-in page view, with its nonce (option B: no 'unsafe-inline'). */
export function signedInCsp(https: boolean): { nonce: string; policy: string } {
  const nonce = newNonce();
  const development = process.env.NODE_ENV === "development";
  const policy = buildCsp({
    scriptHashes: SCRIPT_HASHES,
    nonce,
    styleAttributes: STYLE_ATTRIBUTES,
    styleElements: STYLE_ELEMENTS,
    https,
    development,
  });
  return { nonce, policy };
}
