# 4. Roadmap and stories

Status: draft for review, 2026-11-28. Story IDs follow `E<epic>-S<story>`; branches `<type>/<ID>-<desc>` as in Virtual Clubroom.

## 4.1 Epics

| Epic | Goal | Done when |
|---|---|---|
| **E1 Foundations** | workspace, CI, protocol crate | CI green with fmt/clippy/tests/deny/audit/fuzz; `halite-cicd-proto` complete and fuzzed |
| **E2 Agent** | an agent that deploys and rolls back a compose project, remotely and by hand | Virtual Clubroom deploys and rolls back on a test stack via `halite-agent` CLI and via a test control plane |
| **E3 Control plane core** | server skeleton, agent hub, CA and enrolment, accounts, audit | agent enrols and stays connected; admin signs in with TOTP; audit records it all |
| **E4 Dashboard** | the web interface | deploy/rollback from the browser with live logs; history; PPR-style streamed pages |
| **E5 Hardening and first production use** | review, backups, runbook, Virtual Clubroom in production | security review passed; Virtual Clubroom production deployed through it |
| E6+ Later | CI tokens, notifications, signatures, stats, multi-env | as prioritised |

Dependency outside this repo: Virtual Clubroom needs versioned images in a registry and a compose file that reads `APP_VERSION` (its CI/CD epic E22). E2 can be built and tested against a demo compose project before that lands.

## 4.2 Stories

### E1 Foundations
- **E1-S1 Workspace and CI** — create `halite-common` (shared crates halite-core and halite-ui as skeletons, tagged `v0.1.0`) and this repo's Cargo workspace with its three crates depending on it by git tag; `rust-toolchain.toml` pinned; CI (GitHub Actions now, Forgejo Actions later) running `cargo fmt --check`, `clippy -D warnings`, tests, `cargo deny`, `cargo audit`; `#![forbid(unsafe_code)]`; licence file; README.
  *Acceptance:* a pull request with a clippy warning or a vulnerable dependency fails CI.
- **E1-S2 Protocol crate** — frame codec (limits as in the prototypes), message enums with serde, version grammar, protocol versioning; property tests (round-trip) and cargo-fuzz targets for the frame decoder, message decoding and version parser.
  *Acceptance:* every malformed input from the prototype suite is rejected; fuzzers run 10 minutes without a finding; 100 % of message variants round-trip.
- **E1-S3 Footprint harness** — port `prototypes/harness` to measure the real agent; CI fails if the agent exceeds the budgets in requirements §1.5.

### E2 Agent
- **E2-S1 Connect, heartbeat, reconnect** — tokio current-thread + rustls client with client certificate; `Hello`/`Heartbeat`/`Ping`; backoff with jitter; graceful shutdown.
  *Acceptance:* with a test server: connects in < 50 ms; reconnects after the server restarts; idle private memory ≤ 4 MB.
- **E2-S2 Local config and state** — TOML config (root-owned, validated at start with clear errors), atomic state file, job-ID idempotency.
- **E2-S3a Script driver** — run a project's own deploy script with a fixed argument list, stream its output, map exit codes (0 succeeded, 1 failed, 2 rejected, 3 busy, 4 broken → alert), read state with `status --json` (accepting `main@<sha>` versions), pass the dashboard user with `--by`, and `--major` only after the dashboard's "review of this major version is done" confirmation; per-project environment allowlist (e.g. `HOME`). Built against the generic contract (`docs/06-script-driver-contract.md`) with per-project remapping; tested against a reference script in the test suite and against Virtual Clubroom's script.
  *Acceptance:* drives Virtual Clubroom's `deploy/deploy.sh` on a test stack: deploy, failed deploy (reverted by the script), rollback and status all reported correctly; a concurrent request gets "busy".
- **E2-S3 Compose driver** (later; for projects without a script) — the deploy sequence (hooks, pull, rolling restart with health checks, automatic revert); prove multi-replica rolling restart; output streamed as `JobLog`.
  *Acceptance:* against a demo compose project with two replicas: a deploy keeps the site answering throughout; a deliberately broken version reverts automatically; the pre-deploy hook failing aborts with nothing changed.
- **E2-S4 Break-glass CLI** — `deploy`, `rollback`, `status` subcommands using the same driver.
- **E2-S5 Enrolment client** — key generation, CSR, token exchange, certificate storage and renewal.
- **E2-S6 Packaging** — static musl builds (x86-64, arm64), hardened systemd unit, install script, release workflow.

### E3 Control plane core
- **E3-S1 Server skeleton** — axum app, config, SQLite + migrations (sqlx offline), embedded assets, `/healthz`, structured logging, security headers.
- **E3-S2 Internal CA and agent listener** — CA creation on first run (rcgen), mutual-TLS listener, agent hub, enrolment endpoint with one-time tokens, revocation.
- **E3-S3 Jobs** — job table and state machine, one-active-job-per-project rule, `lost` handling on reconnect.
- **E3-S4 Accounts** — admin bootstrap CLI, Argon2id passwords, mandatory TOTP enrolment, sessions (tower-sessions + SQLite), CSRF, roles, rate limiting. Built as the `halite-auth` crate in halite-common, because Halite ID (phase 2) will reuse the same account code and add OpenID Connect on top; when ID ships, halite-cicd switches to signing in through it and keeps one local admin account for break-glass access.
- **E3-S5 Audit log** — insert-only table with triggers, recording from all of the above.

### E4 Dashboard
- **E4-S1 Layout and components** — Maud layout and component set, CSS tokens and dark mode, `hx-boost` navigation with the `HxRequest` extractor, htmx config hardening, CSP.
- **E4-S2 Streamed holes** — `suspense()` helper, pre-rendered shell, `hl-fill` custom element, lazy fragments during navigation.
  *Acceptance:* a page with a 300 ms hole sends its first byte in < 20 ms and fills the hole without inline scripts; the same page via navigation shows the skeleton then the content.
- **E4-S3 Servers and projects pages** — enrol/revoke agents (shows the enrolment command), define projects, live online badges over SSE.
- **E4-S4 Versions** — registry client, tag filtering, cache, signed webhook refresh, refresh button.
- **E4-S5 Deploy and rollback** — confirm dialog, job creation, live log viewer over SSE, result toast, concurrency message.
- **E4-S6 History and audit pages** — filters, job detail with full log.
- **E4-S7 Account pages** — password change, TOTP reset, session list and sign-out of other sessions, user management for admins.

### E5 Hardening and first production use
- **E5-S1 Security review** — walk the threat table, test each mitigation, fix findings.
- **E5-S2 Backups** — scheduled `VACUUM INTO` + CA copy, restore procedure tested.
- **E5-S3 Runbook** — install, enrol, upgrade, break-glass deploy, CA rotation, restore, and firewall setup for the agent port (host nftables rules for IPv4 and IPv6 as the baseline; provider firewalls such as OVH's Edge Network Firewall as an optional layer, after checking their current limits).
- **E5-S4 Virtual Clubroom in production** — agent on the production VPS, project defined, first real deploy and rollback.

## 4.3 First three stories in order
1. E1-S1 Workspace and CI.
2. E1-S2 Protocol crate.
3. E2-S1 Agent connect, heartbeat, reconnect (with a minimal test server in the test suite, before the real control plane exists).
