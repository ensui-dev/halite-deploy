# Halite Deploy

Part of the Halite suite. Starts as a self-hosted deployment manager for Docker Compose projects on VPSes (deploy a chosen version, roll back, see what's live everywhere, keep a record of who did what), with pipelines and runners to follow.

- **halite-host** runs on each application server. It connects *out* to the control plane over mutual TLS and accepts only a fixed set of commands (deploy a version, roll back, status) for the projects in its local config.
- **halite-deploy** is the control plane: one Rust binary with the web dashboard (axum + Maud + htmx), the host listener, an internal CA for host certificates, and a SQLite database.

Status: early development.

**Documentation:** [docs-halite → deploy](https://github.com/ensui-dev/docs-halite/blob/main/deploy/README.md) (requirements, design, security model, stories, decisions, script-driver contract, benchmark) · [suite vision](https://github.com/ensui-dev/docs-halite/blob/main/suite/vision.md).

`prototypes/` holds the C/Rust/Go host prototypes and benchmark harness behind the choice of Rust; the results are written up in docs-halite (`deploy/benchmark/language-comparison.md`).

## Installing the control plane

On the control plane's server (e.g. a small VPS), from the release's `halite-deploy-vX.Y.Z-linux-<arch>.tar.gz`:

```sh
tar -xzf halite-deploy-vX.Y.Z-linux-x86_64.tar.gz && cd halite-deploy-vX.Y.Z-linux-x86_64
sudo ./install-deploy.sh --no-start           # installs, writes /etc/halite-deploy/config.toml from the example
sudoedit /etc/halite-deploy/config.toml       # set public_url and hosts.address
sudo ./install-deploy.sh --admin <your-login> # starts the service, prints your one-time setup link
```

Admin commands run as the service user: `sudo -u halite-deploy halite-deploy servers add <server> --config /etc/halite-deploy/config.toml` (they refuse to run as root, which would leave root-owned files the service can't use). Open the host port in the firewall only to your hosts' addresses; publish the dashboard (loopback) through the Cloudflare Tunnel.

## Installing the host on a server

Each release (tag `vX.Y.Z`) has static Linux builds for x86-64 and arm64. On the server:

```sh
tar -xzf halite-host-vX.Y.Z-linux-x86_64.tar.gz && cd halite-host-vX.Y.Z-linux-x86_64
sha256sum -c ../SHA256SUMS --ignore-missing
sudo ./install.sh --user deploy        # the account that owns the projects' checkouts and scripts
sudo halite-host enrol --server … --token … --ca-sha256 …   # the command `halite-deploy servers add` printed
sudoedit /etc/halite-host/config.toml # add projects; then: halite-host check, systemctl restart halite-host
```

Running `install.sh` again upgrades in place: it keeps the configuration and restarts the service, which waits for a running deploy to finish. The release workflow can be run by hand for a dry run (build and package, no release).

## Development

Rust is pinned in `rust-toolchain.toml` (rustup installs it on first use in this folder). Checks CI runs on every pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny --locked check advisories bans licenses sources
```

The host's footprint is checked against its budgets (`bench/footprint.py`, run by CI on every pull request): `cargo build --release -p halite-host && python3 -I bench/footprint.py target/release/halite-host`.

The protocol parsers are fuzzed (`fuzz/`, needs the pinned nightly and cargo-fuzz): `cd fuzz && cargo +nightly-2026-11-20 fuzz run -O <target>`, with targets `frame_stream`, `server_message`, `host_message` and `version`. CI fuzzes each for 30 s per pull request and 10 min weekly.

The shared crates come from [halite-common](https://github.com/ensui-dev/halite-common) by git tag; while it is private, CI reads the `HALITE_COMMON_TOKEN` secret (a read-only token for it).

Licence: [MIT](LICENSE)

## AI usage

Halite is built with AI assistance, and every change is reviewed by a person before it is merged. See [AI_USAGE.md](AI_USAGE.md).
