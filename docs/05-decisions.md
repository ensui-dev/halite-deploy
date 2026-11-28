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
| D4 | The control plane runs on its **own OVH VPS-1** (2 vCores, 4 GB; €4.69/month with VAT), separate from the Forgejo VPS and its CI runners | removes threat T6 (CI runners next to control-plane secrets) entirely |
| D6 | Repositories live as **private repositories on the owner's personal GitHub** until Halite Forge exists, then move | owner's choice |
| D8 | Agent ↔ control plane messages are **JSON** (serde, `deny_unknown_fields`) | readable in logs and captures; size and speed don't matter at a few tiny messages a minute; switching later is cheap (one crate, protocol version in `Hello`) |
| D3 | Agents reach the control plane on a public port with mutual TLS, allowlisted to the agents' addresses | works on any provider: the host firewall (nftables) is the baseline everywhere; provider firewalls (OVH Edge Network Firewall, Hetzner/DigitalOcean Cloud Firewalls, AWS Security Groups, Azure NSGs…) are an optional extra layer. Cover IPv6 too; Docker-published ports bypass ufw (not an issue: halite-cicd runs under systemd) |
| D5 | Licence: MIT | owner's choice |
| D7 | Name: **Halite**; crates/binaries `halite-cicd-proto`, `halite-agent`, `halite-cicd` (names free on crates.io on 2026-11-28) | owner's choice |

## Open — need the owner's answer

None at the moment.
