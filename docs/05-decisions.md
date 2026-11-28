# 5. Decisions

## Made (2026-11-28)

| # | Decision | Why |
|---|---|---|
| D1 | Build our own deployment manager (control plane + agent) instead of Coolify/Dokploy/Komodo | wanted as a project; agent-connects-out design avoids SSH keys to production |
| D2 | Everything in Rust; frontend axum + Maud + htmx, PPR-style streamed holes via our own `suspense()` helper | benchmark (`prototypes/RESULTS.md`): Rust had the lowest private memory (≈ 1.6 MB), fastest startup and least CPU of C/Rust/Go; htmx keeps one binary and no JS build |
| D3a | Personal project, repository `deploy-manager`, local clone `~/deploy-manager` | owner's choice |

## Open — need the owner's answer

| # | Question | Recommendation |
|---|---|---|
| D3 | How agents reach the control plane: a public port with mutual TLS + firewall allowlist of the agents' addresses, or through the Cloudflare Tunnel (needs `cloudflared` on every agent host, or switching to WebSocket with app-level message signing) | **public port + mutual TLS + allowlist**: simplest, end-to-end mutual TLS, the agents' addresses are fixed VPS IPs |
| D4 | Where the control plane runs: on the Forgejo VPS (isolated from CI runners by user, rootless Docker, sandboxing) or on its own small VPS (OVH VPS-1, €4.69/month with VAT) | **its own VPS-1** if €4.69 is acceptable: removes the CI-runner risk (T6) completely; otherwise the Forgejo VPS with the isolation listed |
| D5 | Licence | personal project: **MIT OR Apache-2.0** (Rust convention) if public; none if kept private |
| D6 | Where the repository lives now: personal GitHub (public or private) until Forgejo is up, or local only for now | **private personal GitHub** until Forgejo runs, then move |
| D7 | Project name ("deploy-manager" is a working name; binaries `dm-agent`/`dm-server`) | keep for now; rename is cheap before v0.1 |
| D8 | Message encoding JSON vs a binary format (postcard) | **JSON** for v0.1; measure and switch only if it shows up in the budgets |
