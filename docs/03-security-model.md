# 3. Security model

Status: draft for review, 2026-11-28.

This system can change what runs in production, so it is designed so that no single compromised piece hands an attacker more than "redeploy a version that already exists".

## 3.1 Assets

| Asset | Why it matters |
|---|---|
| Ability to deploy/roll back | changes production |
| Internal CA private key | can mint agent certificates (impersonate agents) |
| Agent private keys | can impersonate that agent to the control plane |
| User credentials, TOTP secrets, sessions | dashboard access |
| Registry credentials | read (and possibly push) images |
| Audit log | accountability; must not be silently altered |

## 3.2 Actors and trust boundaries

- **Browser user** → Cloudflare Access → Tunnel → halite-cicd web listener (127.0.0.1).
- **Agent** → public agent port → halite-cicd agent listener (mutual TLS).
- **Forgejo CI runners** share the control plane's VPS and execute pull-request code: treated as **untrusted neighbours**.
- **Registry and forge webhooks** → halite-cicd (HMAC-signed).
- **Application VPS** trusts its local agent config, not the control plane.

## 3.3 Threats and mitigations

| # | Threat | Mitigation |
|---|---|---|
| T1 | Control plane fully compromised | Agents accept only the fixed command set, for projects and image repositories in their **local** config; versions validated on the agent; no shell, no arbitrary paths or arguments. Worst case: redeploying an existing version of an allowed image. Image signature verification (later) closes the "attacker pushed a malicious tag" gap. |
| T2 | Stolen enrolment token | One-time, 15-minute lifetime, stored hashed, bound to the server entry it was made for; use is audited; admins see "enrolled from <address>". |
| T3 | Stolen agent key | Certificates last 90 days; revocation disconnects at once and denies the serial; agent port limited to known agent addresses; key file 0600 owned by the agent user. |
| T4 | Impersonating the control plane to an agent | Agent pins the internal CA; TLS 1.3 only; server name checked. |
| T5 | Command injection on the agent | Typed messages (`deny_unknown_fields`), strict version grammar, processes spawned with argument arrays and a cleared environment, hooks are fixed paths from local config. Parsers fuzzed in CI. |
| T6 | CI runner on the same VPS reads control-plane secrets | halite-cicd runs as its own user; `/var/lib/halite-cicd` 0700; runners as another user with rootless Docker and no access to the host's Docker socket; systemd `ProtectHome`, `PrivateTmp`. CA key file 0600. Resolved by decision D4: halite-cicd runs on its own VPS, so no CI runner shares its machine; the isolation measures still apply if that ever changes. |
| T7 | Session theft / CSRF | Cookies `Secure; HttpOnly; SameSite=Strict`, `__Host-` prefix; CSRF token sent by htmx in a header (`hx-headers`) and checked on every state-changing request, plus an `Origin` check; sessions bound to the user agent, rotated at sign-in, 12 h idle expiry. |
| T8 | XSS | Maud escapes everything by default; `PreEscaped` banned for user data (lint/review rule); CSP `default-src 'self'; script-src 'self'; style-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'`; htmx eval and script-tag processing off; no inline scripts (the streaming helper uses a custom element). Job log lines are escaped text. |
| T9 | Brute-force sign-in | Argon2id; per-account and per-address rate limits with backoff; mandatory TOTP; TOTP codes single-use within their window; all failures audited. Cloudflare Access in front adds an identity check before the page loads. |
| T10 | Forged webhooks | HMAC-SHA256 with a per-project secret, constant-time compare, timestamp/replay window; a webhook can only trigger a version-list refresh, never a deploy (in v0.1). |
| T11 | Replay or duplicate commands | Commands only travel inside the mutual-TLS session; job IDs are unique and the agent ignores repeats (returns the stored result). |
| T12 | Denial of service on the agent port | Firewall allowlist; handshake timeout; frame size limit; one connection per certificate. Running applications are unaffected by a control-plane outage anyway. |
| T13 | Audit tampering | Insert-only table enforced by triggers; daily backups; later: hash chain and export. |
| T14 | Secrets leaking into logs | Tokens, passwords and keys never logged; structured logging with explicit fields; secret types implement redacting `Debug`. |
| T15 | Supply chain (crates) | `Cargo.lock` committed; `cargo deny` (licences, advisories, duplicate and banned crates); `cargo audit` in CI; minimal dependencies, reviewed when added. |
| T16 | Deploy breaks production | Automatic revert on failed health checks; database backup before every deploy; expand/contract migration rule in each application. |

## 3.4 Host hardening

**halite-agent systemd unit:** dedicated user `halite-agent` (member of the `docker` group, which is root-equivalent: accepted and documented, because deploying containers needs it), `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ReadWritePaths=` only `/var/lib/halite-agent` and the listed compose directories' `.env.deploy`, `ProtectHome=read-only` (compose dirs whitelisted), `PrivateTmp=yes`, `CapabilityBoundingSet=` (empty), `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`, `SystemCallFilter=@system-service`, `MemoryMax=64M`.

**halite-cicd systemd unit:** dedicated user `halite-cicd`, the same sandboxing, `ReadWritePaths=/var/lib/halite-cicd`, no Docker access at all.

## 3.5 Security practices in the project

- Every parser in `halite-cicd-proto` has a fuzz target; CI runs each for a fixed time per pull request and longer nightly.
- `#![forbid(unsafe_code)]` in all three crates (dependencies like ring contain audited unsafe/assembly; accepted).
- Security-relevant changes get a threat-model check against this table before merging.
- A security review before the first production use (story E5-S1).
