# 5. Decisions

## Made (2026-11-28)

| # | Decision | Why |
|---|---|---|
| D1 | Build our own deployment manager (control plane + agent) instead of Coolify/Dokploy/Komodo | wanted as a project; agent-connects-out design avoids SSH keys to production |
| D2 | Everything in Rust; frontend axum + Maud + htmx, PPR-style streamed holes via our own `suspense()` helper | benchmark (`prototypes/RESULTS.md`): Rust had the lowest private memory (≈ 1.6 MB), fastest startup and least CPU of C/Rust/Go; htmx keeps one binary and no JS build |
| D3a | Personal project, repository `halite`, local clone `~/halite` | owner's choice |
| D3 | Agents reach the control plane on a public port with mutual TLS, allowlisted to the agents' addresses | works on any provider: the host firewall (nftables) is the baseline everywhere; provider firewalls (OVH Edge Network Firewall, Hetzner/DigitalOcean Cloud Firewalls, AWS Security Groups, Azure NSGs…) are an optional extra layer. Cover IPv6 too; Docker-published ports bypass ufw (not an issue: halite-server runs under systemd) |
| D5 | Licence: MIT | owner's choice |
| D7 | Name: **Halite**; crates/binaries `halite-proto`, `halite-agent`, `halite-server` (names free on crates.io on 2026-11-28) | owner's choice |

## Open — need the owner's answer

| # | Question | Recommendation |
|---|---|---|
| D4 | Where the control plane runs: on the Forgejo VPS (isolated from CI runners by user, rootless Docker, sandboxing) or on its own small VPS (OVH VPS-1, €4.69/month with VAT) | **its own VPS-1** if €4.69 is acceptable: removes the CI-runner risk (T6) completely; otherwise the Forgejo VPS with the isolation listed |
| D6 | Where the repository lives now: personal GitHub (public or private) until Forgejo is up, or local only for now | **private personal GitHub** until Forgejo runs, then move |
| D8 | Message encoding JSON vs a binary format (postcard) | **JSON** for v0.1; measure and switch only if it shows up in the budgets |
