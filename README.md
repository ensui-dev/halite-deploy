# Halite CI/CD

Halite CI/CD is part of the [Halite suite](../halite-common/docs/suite.md) (CI/CD, Forge, Projects, Docs, Watch, ID: separate Rust apps). It starts as a self-hosted deployment manager for Docker Compose projects on VPSes, with pipelines and runners (CI) to follow: a web dashboard to deploy a chosen version, roll back, see what's live everywhere, and keep a record of who did what.

- **halite-agent** runs on each application server. It connects *out* to the control plane over mutual TLS, accepts only a fixed set of commands (deploy a version, roll back, status) for the projects in its local config, and deploys with health checks and automatic revert.
- **halite-cicd** is the control plane: one Rust binary with the web dashboard (axum + Maud + htmx), the agent listener, an internal CA for agent certificates, and a SQLite database.

Status: **planning** — nothing is built yet.

## Development

Rust is pinned in `rust-toolchain.toml` (rustup installs it on first use in this folder). Checks CI runs on every pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny --locked check advisories bans licenses sources
```

The shared crates come from [halite-common](https://github.com/ensui-dev/halite-common) by git tag; while that repository is private, CI needs the `HALITE_COMMON_TOKEN` secret (a read-only token for it).

## Documents
0. [The Halite suite](../halite-common/docs/suite.md) — the apps, shared crates, integration, order of work
1. [Requirements](docs/01-requirements.md)
2. [Design](docs/02-design.md)
3. [Security model](docs/03-security-model.md)
4. [Roadmap and stories](docs/04-roadmap-and-stories.md)
5. [Decisions](docs/05-decisions.md) — made and still open
6. [Script driver contract](docs/06-script-driver-contract.md) — what a project's deploy script must do to be driven by Halite
- [Licence: MIT](LICENSE)
- [Language benchmark: C vs Rust vs Go](prototypes/RESULTS.md) — why it's written in Rust
