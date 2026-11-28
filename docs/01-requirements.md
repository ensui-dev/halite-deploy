# 1. Requirements

Status: draft for review, 2026-11-28.

## 1.1 Purpose

A self-hosted deployment manager for a handful of personal projects, each running as Docker Compose stacks on its own VPS. It replaces "SSH in and run a script" with a web dashboard that deploys a chosen version, rolls back, shows what is live everywhere, and keeps a record of who did what.

First user: Virtual Clubroom (production VPS). Then the other projects and the Forgejo instance.

## 1.1b Product principles

Virtual Clubroom is the first user, not the design centre: every feature must make sense for any project Halite will deploy, and project specifics live only in configuration and integration documents, never in Halite's code.

The CI/CD flow must be efficient, easy, fast and stable, with a good experience from first setup to daily use:

| Principle | Target |
|---|---|
| Fast to act | deploy or roll back in ≤ 3 clicks from the dashboard's home; first log line on screen < 1 s after confirming |
| Easy to start | add a server and a project in < 10 minutes following the dashboard alone (copy-paste enrolment command, config check with clear errors) |
| Clear at a glance | home page answers "what's live where, is it healthy, what happened last" without clicking |
| Clear when it fails | every failure says what happened, what state production is in now, and what to do next; no raw stack traces |
| Stable | the agent survives control-plane outages and network drops without intervention; upgrades of Halite never interrupt running apps; no deploy is ever started twice |
| Safe by default | destructive or major actions need explicit confirmation; nothing is deployed on a webhook unless a project opts in |
| Efficient | the footprint budgets in §1.5 |
| Consistent | the same components and wording across all Halite apps (halite-ui) |

## 1.2 Users and roles

| Role | Can |
|---|---|
| **Admin** | everything below, plus manage users, projects, servers (enrol, revoke agents), settings |
| **Deployer** | deploy and roll back projects they are assigned to; view everything |
| **Viewer** | view status, history and logs |

There will be very few users (the owner, maybe one or two collaborators). No self-registration.

## 1.3 Functional requirements (first release, "v0.1")

**Servers and agents**
- F1. An admin adds a server and gets a one-time enrolment command to run on it. The agent enrols, then appears online.
- F2. The dashboard shows each agent: online/offline, last heartbeat, agent version, projects it manages.
- F3. An admin can revoke an agent; it is disconnected at once and can't reconnect.

**Projects and versions**
- F4. An admin defines a project: name, the image repositories it uses, and which agent runs it.
- F5. The dashboard lists the project's available versions (semantic-version tags read from the container registry), newest first, with the live one marked.
- F6. The version list refreshes on a registry/forge webhook (signed) and on demand; it is cached otherwise.

**Deploying**
- F7. A deployer picks a version and confirms; the agent deploys it.
- F8. Deploys follow a fixed sequence on the agent: pre-deploy hook (database backup), pull images, restart services one at a time with a health check after each, post-deploy hook. If a health check fails, the agent reverts to the previous version automatically.
- F9. Rollback: one action returns to the previous version. Deploying any older version works the same as deploying a new one.
- F10. Deploy output streams live to the dashboard.
- F11. Only one deploy per project runs at a time; a second request is refused with a clear message.
- F12. If the agent is offline, the deploy is refused (not queued).

**Record**
- F13. Deploy history per project: version, who, when, duration, outcome, log.
- F14. An append-only audit log of every security-relevant action (sign-ins, failed sign-ins, deploys, rollbacks, enrolments, revocations, user and role changes, settings changes), with time, user, source address and outcome.

**Accounts**
- F15. Local accounts with password + mandatory TOTP two-factor authentication. Admin bootstrap from the command line on first run.
- F16. Sessions expire after inactivity (default 12 h) and can be revoked; users can see and end their own sessions.

**Break glass**
- F17. Every deploy action remains possible by hand on the server (the agent's own command line) if the control plane is down.

## 1.4 Later (not v0.1)

API tokens so CI can deploy on release · notifications (email, webhook) · approvals before production · container image signature verification · container stats and logs viewer · several environments per project (staging, production) · multiple agents per project (several machines) · Forgejo OAuth sign-in · hash-chained audit log export.

## 1.5 Non-functional requirements

Budgets come from the prototype benchmark (`prototypes/RESULTS.md`), with headroom for real features.

| Area | Requirement |
|---|---|
| Agent memory | ≤ 4 MB private memory idle; ≤ 10 MB during a deploy (child processes excluded) |
| Agent binary | ≤ 5 MB, statically linked (musl), no runtime dependencies |
| Agent startup | connected within 50 ms of start (network permitting) |
| Agent reconnect | exponential backoff 1 s → 60 s with jitter; resumes without operator action |
| Control plane memory | ≤ 30 MB RSS idle, ≤ 60 MB under normal use |
| Control plane footprint | one binary + one SQLite file + one data directory; all static assets embedded |
| Page speed | server render p95 < 10 ms for pages without remote calls; first byte of a streamed page < 20 ms |
| Frontend | no JavaScript build step; works with JavaScript disabled for read-only pages; no third-party CDNs |
| Availability | the control plane being down never affects running applications; agents keep running and reconnect |
| Backups | daily online backup of the SQLite database and the CA material |
| Portability | Linux x86-64 and arm64 |
| CI | fmt, clippy (warnings as errors), tests, dependency audit, licence check, fuzzing of every parser, footprint budget checks |

## 1.6 Out of scope

Kubernetes, building images (CI does that), managing the servers themselves (OS updates, firewalls), multi-tenant use, public sign-up.
