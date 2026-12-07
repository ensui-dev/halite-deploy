# Halite Deploy's pages

The Next.js app that serves Halite Deploy's redesigned pages (D57). The Rust app beside it
(`crates/halite-deploy`) keeps the API, the session and sign-in; this app reads the API on the
person's behalf from the same machine. The plan is halite-common's `docs/nextjs-plan.md`.

- **Session:** the app forwards the person's session cookie with the shared secret in
  `Halite-Frontend-Secret` to `HALITE_API_URL` (127.0.0.1 only). The Rust app reads the same
  secret from `web.frontend_secret_file`.
- **CSP:** every page here is signed in, so each view renders per request with a fresh nonce
  (`proxy.ts`, `lib/csp.ts`; the plan's C.11, option B). No `'unsafe-inline'`. The end-to-end
  test loads every page in Chromium and fails on any violation.
- **Shared packages:** `@halite/*` from one halite-common commit or tag on GitHub, never a
  registry (`pnpm sources` checks the lockfile).

## Environment

| Variable | What |
| --- | --- |
| `HALITE_API_URL` | The Rust app, `http://127.0.0.1:<port>` |
| `HALITE_FRONTEND_SECRET` | The shared secret (32+ characters) |
| `HALITE_SESSION_COOKIE` | The Rust app's session cookie name (`__Host-halite` over https) |
| `HALITE_PUBLIC_URL` | The dashboard's public address, as `web.public_url` |

## Working on it

```sh
pnpm install --frozen-lockfile
pnpm check            # types, ESLint, stylelint (tokens only) and the Vitest unit tests
pnpm sources          # @halite packages come from halite-common on GitHub
pnpm build
CHROMIUM_PATH=/usr/bin/chromium pnpm e2e   # or let Playwright install its own Chromium
```

`pnpm e2e` starts a stand-in API (`e2e/mock-api.mjs`) and the built app; it needs no Rust
app or database. For every page listed in `e2e/pages.ts` it checks:

- the strict CSP, with no violation (`e2e/csp.spec.ts`);
- axe (WCAG 2.2 AA) in all four themes: light and dark, each with and without more contrast;
- the page's JavaScript budget (gzip bytes, set in `e2e/pages.ts`), at most two font files,
  and layout shift (CLS) under 0.1 (`e2e/quality.spec.ts`).

A new page goes into `e2e/pages.ts` with its budget. Raise a budget only on purpose, in the pull
request that needs it.
