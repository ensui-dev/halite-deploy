# 5. Decisions

## Made (2026-11-28)

| # | Decision | Why |
|---|---|---|
| D1 | Build our own deployment manager (control plane + agent) instead of Coolify/Dokploy/Komodo | wanted as a project; agent-connects-out design avoids SSH keys to production |
| D2 | Everything in Rust; frontend axum + Maud + htmx, PPR-style streamed holes via our own `suspense()` helper | benchmark (`prototypes/RESULTS.md`): Rust had the lowest private memory (≈ 1.6 MB), fastest startup and least CPU of C/Rust/Go; htmx keeps one binary and no JS build |
| D3a | Personal project | owner's choice |
| D9 | Halite is a **suite** of separate Rust apps: CI/CD (this repo), Forge, Projects, Docs, plus Halite ID; see `../halite-common/docs/suite.md` | one coherent replacement for Forgejo, project tools and docs, with lower resource use and tight integration |
| D10 | **One repository per app plus `halite-common`** for the shared crates (ui, auth, audit, events, core) and suite documents; apps depend on halite-common by git tag. Local layout `~/halite/<repo>`; this repo is `halite-cicd`, its control-plane binary `halite-cicd`, its protocol crate `halite-cicd-proto`, the agent stays `halite-agent` | owner's choice (clean boundaries; shared changes are released from halite-common and picked up per app) |
| D11 | Sign-in across the suite through **Halite ID**, an OpenID Connect provider built in phase 2, before the second app | one sign-in and 2FA for everything; apps stay independent |
| D12 | Order: CI/CD deploys → Halite ID → Projects → CI/CD pipelines → Forge → Docs; Forgejo runs meanwhile and the old repos are rescued first | owner's choice |
| D3 | Agents reach the control plane on a public port with mutual TLS, allowlisted to the agents' addresses | works on any provider: the host firewall (nftables) is the baseline everywhere; provider firewalls (OVH Edge Network Firewall, Hetzner/DigitalOcean Cloud Firewalls, AWS Security Groups, Azure NSGs…) are an optional extra layer. Cover IPv6 too; Docker-published ports bypass ufw (not an issue: halite-cicd runs under systemd) |
| D5 | Licence: MIT | owner's choice |
| D7 | Name: **Halite**; crates/binaries `halite-cicd-proto`, `halite-agent`, `halite-cicd` (names free on crates.io on 2026-11-28) | owner's choice |

## Open — need the owner's answer

| # | Question | Recommendation |
|---|---|---|
| D4 | Where the control plane runs: on the Forgejo VPS (isolated from CI runners by user, rootless Docker, sandboxing) or on its own small VPS (OVH VPS-1, €4.69/month with VAT) | **its own VPS-1** if €4.69 is acceptable: removes the CI-runner risk (T6) completely; otherwise the Forgejo VPS with the isolation listed |
| D6 | Where the repository lives now: personal GitHub (public or private) until Forgejo is up, or local only for now | **private personal GitHub** until Forgejo runs, then move |
| D8 | Message encoding JSON vs a binary format (postcard) | **JSON** for v0.1; measure and switch only if it shows up in the budgets |
