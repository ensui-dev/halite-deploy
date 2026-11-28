# 2. Design

Status: draft for review, 2026-11-28. Crate versions are the latest stable on that date and get re-checked when each story starts.

## 2.1 Overview

```
            browser (behind Cloudflare Access)
                   │ HTTPS, through the Cloudflare Tunnel
┌──────────────────▼───────────────────────────┐
│ halite-cicd (control plane) — one Rust binary  │
│  • web: axum + Maud + htmx (port A, local)   │
│  • agent listener: TLS 1.3 + mTLS (port B)   │
│  • SQLite: users, projects, jobs, audit      │
│  • internal CA for agent certificates        │
│  • registry client (OCI distribution API)    │
└──────────────────▲───────────────────────────┘
                   │ agents connect OUT, mutual TLS, long-lived
     ┌─────────────┴──────────────┐
┌────┴──────────────────┐   ┌─────┴─────────────────┐
│ halite-agent (prod VPS)   │   │ halite-agent (other VPS)  │
│  • fixed command set  │   │                       │
│  • compose driver     │   │                       │
│  • local config wins  │   │                       │
└───────────────────────┘   └───────────────────────┘
```

Principles:
1. **Agents connect out.** Production opens no inbound port, and nothing on the control plane holds a shell key to production.
2. **The agent decides what is allowed.** Its local, root-owned config lists the projects, compose directories, image repositories and hooks. The control plane can only *ask* for actions on those, by name.
3. **Fixed command set.** Deploy a version, roll back, report status, ping. No arbitrary commands, no shell.
4. **Running applications never depend on the control plane.**

## 2.2 Repository layout (Cargo workspace)

```
halite-cicd/                 (repository; shared crates come from halite-common)
  Cargo.toml                 workspace
  crates/
    halite-cicd-proto/       messages, framing, version parsing (no I/O) — shared, fuzzed
    halite-agent/            agent binary
    halite-cicd/             control plane binary (uses halite-ui, halite-auth, halite-audit, halite-core from halite-common)
  assets/                    css, htmx, hl-fill.js (embedded into halite-cicd at build time)
  migrations/                SQLite migrations
  fuzz/                      cargo-fuzz targets for halite-cicd-proto
  bench/                     footprint harness (from prototypes/), run in CI
  docs/
  prototypes/                the C/Rust/Go comparison (kept for reference)
```

## 2.3 Protocol (halite-cicd-proto)

- Transport: TLS 1.3 only, mutual authentication, over TCP. One long-lived connection per agent.
- Framing: 4-byte big-endian length (1..=65,536) + payload. Larger or zero-length frames close the connection (as in the prototypes).
- Encoding: JSON via serde with `deny_unknown_fields` and tagged enums. Messages are tiny, so readability wins over a binary format; revisit if profiling says otherwise.
- Protocol version in `Hello`; the server refuses incompatible agents with a readable reason.

Control plane → agent:
| Message | Meaning |
|---|---|
| `Deploy { job_id, project, version }` | deploy that version (`vMAJOR.MINOR.PATCH`, 1–4 digits each, validated on both sides) |
| `Rollback { job_id, project }` | deploy the previous version from the agent's local state |
| `Status { project }` | report live/previous versions and service health |
| `Ping` | liveness |

Agent → control plane:
| Message | Meaning |
|---|---|
| `Hello { agent_version, protocol, projects }` | after connecting |
| `Heartbeat { uptime, load }` | every 15 s |
| `JobLog { job_id, seq, stream, line }` | one line of deploy output |
| `JobResult { job_id, outcome, live, previous, duration_ms }` | end of a job |
| `StatusReport { project, live, previous, services }` | reply to `Status` |

Idempotency: the agent keeps the last 100 job IDs it finished; a repeated `job_id` (after a reconnect) returns the stored result instead of running again.

## 2.4 Agent (halite-agent)

- **Runtime:** tokio current-thread runtime + tokio-rustls (rustls 0.23, ring provider). Single thread keeps memory near the prototype's.
- **Config** `/etc/halite-agent/config.toml`, root-owned, read-only to the agent:
  ```toml
  server = "halite.example.net:7443"
  ca = "/etc/halite-agent/ca.pem"            # pins the control plane's CA
  [[project]]
  name = "vclubroom"
  compose_dir = "/home/deploy/vclubroom"
  compose_files = ["compose.yaml", "compose.prod.yaml"]
  images = ["ghcr.io/42-unix-club/vclubroom-backend", "ghcr.io/42-unix-club/vclubroom-proxy"]
  rolling = ["backend", "proxy"]          # restarted one at a time, in this order
  health = { backend = "http://127.0.0.1:8080/actuator/health" }
  pre_deploy = "/home/deploy/vclubroom/scripts/backup.sh"
  ```
- **Drivers.** Each project in the agent's config names a driver:
  - **`script`** (v0.1, first): the project ships its own deploy script and the agent calls it with a fixed argument list (`<script> <version> [--major] --by <login>`, `rollback --by <login>`, `status --json`), streams its output lines as `JobLog`, and maps exit codes to outcomes (0 succeeded, 1 failed, 2 rejected, 3 busy, 4 broken: failed and not restored, alert). The script owns pulling, rolling restarts, health checks, automatic revert and its own state; the agent reads state through `status --json`. Each project's config also lists the environment variables the script gets (e.g. `HOME`), since everything else is cleared. The contract is Halite's own, generic and remappable per project: [06-script-driver-contract.md](06-script-driver-contract.md); Virtual Clubroom's script is its first implementation ([integrations/vclubroom-deploy-script.md](integrations/vclubroom-deploy-script.md)).
  - **`compose`** (later, for projects without their own script): the built-in sequence below.
- **Compose driver** (the deploy sequence from F8, for the `compose` driver):
  1. pre-deploy hook (fails → abort, nothing changed);
  2. write `APP_VERSION=<version>` to the project's `.env.deploy`;
  3. `docker compose pull` for the listed services;
  4. for each service in `rolling`: `docker compose up -d --no-deps <service>`, wait for its health check (timeout, configurable). Caveat: Compose recreates *all* replicas of a service at once, so a service with several replicas (Virtual Clubroom's backend has two) needs the "scale up, wait healthy, retire old containers" technique: start new containers alongside the old ones with `--scale`, check health, then stop the old ones. E2-S3 proves this before relying on it;
  5. any failure → write the previous version back and repeat steps 3–4 (automatic revert), report `RolledBack`;
  6. success → update local state, post-deploy hook.
  Commands are spawned with argument arrays and a cleared environment; output lines stream as `JobLog`.
- **Local state** `/var/lib/halite-agent/state.json`: per project live and previous version, recent job IDs. Written atomically (write + rename).
- **Command line** (break glass, F17): `halite-agent deploy <project> <version>`, `halite-agent rollback <project>`, `halite-agent status`, `halite-agent enrol <server> <token>`. Same code path as remote commands.
- **Enrolment:** the agent generates its key pair locally (P-256), sends a CSR with the one-time token, receives its certificate; the private key never leaves the host. Certificates last 90 days and renew automatically at two-thirds of their life.
- **Packaging:** static musl binary + systemd unit (hardening in the security model).

## 2.5 Control plane (halite-cicd)

- **Stack:** axum 0.8, tokio, tower-http (compression, timeouts, security headers), Maud 0.27 for HTML, sqlx 0.9 with SQLite (compile-time-checked queries, offline mode in CI), tower-sessions with a SQLite store, argon2 (Argon2id), totp-rs, rcgen for the internal CA, oci-client for the registry, tracing for logs.
- **Two listeners:**
  - Web UI on 127.0.0.1 only, published through the Cloudflare Tunnel, behind Cloudflare Access.
  - Agent listener on a public port, TLS 1.3 with client certificates required, firewall-limited to the agents' addresses (see decision D3).
- **Agent hub:** one task per connected agent; commands go through a per-agent channel; job output fans out to dashboard viewers through a broadcast channel (backs the live log view).
- **Jobs:** a job row is created before the command is sent; state machine `queued → sent → running → succeeded | failed | rolled_back | lost` (`lost` = agent disconnected mid-job; resolved when it reconnects and reports). One active job per project, enforced by a unique partial index.
- **Registry:** tags listed via the OCI distribution API, filtered to `vX.Y.Z`, cached per project; refreshed by signed webhook (HMAC-SHA256) or the refresh button. Registry credentials stored encrypted at rest.
- **Database:** SQLite in WAL mode. Tables: users, sessions, totp, projects, project_images, agents, agent_certs, jobs, job_logs, versions_cache, audit_log (insert-only; enforced by triggers that reject UPDATE/DELETE).
- **Backups:** daily `VACUUM INTO` to a dated file + copy of the CA directory; retention configurable.

## 2.6 Frontend (axum + Maud + htmx)

- **Components** are Rust functions returning `Markup` with typed props (`fn deploy_row(d: &Deployment) -> Markup`), in `halite-cicd/src/ui/`. A small in-house set: layout, nav, button, badge, table, dialog, form fields, toast, skeleton, log viewer.
- **Navigation without reloads:** `hx-boost="true"` on the body. An `HxRequest` extractor tells handlers whether to return the whole page or only `#content`; `HX-Push-Url`/title handled centrally. The `preload` extension fetches on hover.
- **Streamed holes (PPR-style):** a `suspense(id, skeleton, future)` helper.
  - Full page load: the response streams the pre-rendered shell first (rendered once at startup and kept as bytes), then each hole's HTML as its future completes, in any order, wrapped in `<hl-fill for="id">`. A ≈ 20-line custom element (`assets/hl-fill.js`) moves it into place. No inline scripts.
  - htmx navigation: the hole renders as its skeleton with `hx-get="/fragments/<id>" hx-trigger="load"`.
  Used for registry versions and anything else that calls out over the network.
- **Live updates:** Server-Sent Events (htmx `sse` extension) push rendered HTML for job logs, job status and agent online/offline badges.
- **Assets:** htmx 2.0.11 + `sse` and `preload` extensions vendored into `assets/`, hand-written CSS with design tokens and dark mode, all embedded in the binary with long-cache hashed URLs. No Alpine.js unless a real need appears (it would need its CSP build).
- **htmx hardening:** `htmx-config` meta: `allowEval=false`, `allowScriptTags=false`, `selfRequestsOnly=true`, `historyCacheSize=0` (no sensitive pages in localStorage).

## 2.7 Deployment of the system itself

- halite-cicd runs on the Forgejo VPS as its own system user, data in `/var/lib/halite-cicd` (0700), as a systemd service with the hardening from the security model; separated from the CI runners (D4).
- halite-agent runs on each application VPS as its own system user.
- Releases of Halite itself: tagged binaries built in CI (x86-64 and arm64, musl). The agent can't update itself in v0.1.
