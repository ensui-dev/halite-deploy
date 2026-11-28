# Halite CI/CD

Part of the Halite suite. Starts as a self-hosted deployment manager for Docker Compose projects on VPSes (deploy a chosen version, roll back, see what's live everywhere, keep a record of who did what), with pipelines and runners to follow.

- **halite-agent** runs on each application server. It connects *out* to the control plane over mutual TLS and accepts only a fixed set of commands (deploy a version, roll back, status) for the projects in its local config.
- **halite-cicd** is the control plane: one Rust binary with the web dashboard (axum + Maud + htmx), the agent listener, an internal CA for agent certificates, and a SQLite database.

Status: early development.

**Documentation:** [docs-halite → cicd](https://github.com/ensui-dev/docs-halite/blob/main/cicd/README.md) (requirements, design, security model, stories, decisions, script-driver contract, benchmark) · [suite vision](https://github.com/ensui-dev/docs-halite/blob/main/suite/vision.md).

`prototypes/` holds the C/Rust/Go agent prototypes and benchmark harness behind the choice of Rust; the results are written up in docs-halite (`cicd/benchmark/language-comparison.md`).

## Development

Rust is pinned in `rust-toolchain.toml` (rustup installs it on first use in this folder). Checks CI runs on every pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny --locked check advisories bans licenses sources
```

The agent's footprint is checked against its budgets (`bench/footprint.py`, run by CI on every pull request): `cargo build --release -p halite-agent && python3 -I bench/footprint.py target/release/halite-agent`.

The protocol parsers are fuzzed (`fuzz/`, needs the pinned nightly and cargo-fuzz): `cd fuzz && cargo +nightly-2026-11-20 fuzz run -O <target>`, with targets `frame_stream`, `server_message`, `agent_message` and `version`. CI fuzzes each for 30 s per pull request and 10 min weekly.

The shared crates come from [halite-common](https://github.com/ensui-dev/halite-common) by git tag; while it is private, CI reads the `HALITE_COMMON_TOKEN` secret (a read-only token for it).

Licence: [MIT](LICENSE)
