# Agent prototypes: C vs Rust vs Go

Measured on 2026-11-28 on the development machine (8 cores, 31 GB, Arch Linux, load average ≈ 5 from other work during the run, so figures are medians of 7 runs). Toolchains: GCC 16.2 (-O2), Go 1.27.4 (CGO off, -s -w), Rust 1.93 (opt-level 3, LTO, panic=abort, stripped). TLS: OpenSSL 4.1 (shared), mbedTLS 4.2 (static), rustls 0.23 + ring, Go crypto/tls.

## What each prototype does (identical behaviour)
Connects out over TLS to 127.0.0.1, verifies the server certificate against a test CA (hostname `localhost`), sends `hello <token>`, then serves length-prefixed commands: `ping`, `status`, `rollback`, `deploy vX.Y.Z`; anything else gets `err invalid`. Commands run `harness/deploy.sh` with a clean environment (the token never reaches the script); output capped at 60,000 bytes. One connection, blocking I/O, single loop.

## Workload per run
Start → hello (startup), 2 s idle (idle memory), 5,000 pings, 500 script commands, 380 invalid commands (19 malicious/malformed inputs × 20), then memory again. Measured from outside: /proc smaps_rollup, VmHWM, per-thread schedstat (agent's own CPU, children excluded).

## Results (medians of 7 runs)
| Metric | c-openssl | c-mbedtls-static | rust | go |
|---|---|---|---|---|
| Binary size | 14 KB | 1,863 KB | 1,510 KB | 4,692 KB |
| Startup to connected (ms) | 7.0 | 6.0 | 2.0 | 3.9 |
| Idle RSS (KB) | 9,368 | 1,904 | 3,580 | 8,692 |
| Idle private memory (KB) | 3,788 | 1,896 | 1,624 | 8,676 |
| Idle PSS (KB) | 4,766 | 1,896 | 1,637 | 8,676 |
| RSS after load (KB) | 9,440 | 1,988 | 3,624 | 10,932 |
| Private after load (KB) | 3,860 | 1,980 | 1,668 | 10,916 |
| Peak RSS (KB) | 9,464 | 1,988 | 3,704 | 10,932 |
| Threads | 1 | 1 | 1 | 5 |
| Ping round trip p50 (µs) | 55 | 52 | 44 | 59 |
| Ping round trip p99 (µs) | 108 | 146 | 110 | 122 |
| Script command p50 (µs) | 1648 | 1672 | 1712 | 1870 |
| Script command p99 (µs) | 2570 | 2722 | 2771 | 2853 |
| Agent CPU for whole workload (ms) | 191 | 194 | 145 | 316 |
| Errors / invalid rejected | 0 / 2660 | 0 / 2660 | 0 / 2660 | 0 / 2660 |

- **RSS** counts shared-library pages (glibc, libssl/libcrypto) in full; **private** is memory only this process uses; **PSS** splits shared pages among the processes using them. On a server, glibc is shared with everything else, while libssl/libcrypto may be used by the agent alone, so c-openssl's real cost sits between its PSS and RSS.
- c-openssl's 14 KB binary needs libssl + libcrypto (≈ 7 MB on disk) present on the machine or in its image. c-mbedtls-static and go need nothing; rust needs glibc (a static musl build wasn't tested).
- Ping round trips include the Python harness (≈ the same for all). Script commands are dominated by starting `/bin/sh` (≈ 1.6 ms), the same for all.

## Reading
- Rust: lowest private memory (≈ 1.6 MB), fastest startup, least CPU, second-smallest self-contained binary.
- C + mbedTLS (static): smallest total RSS (≈ 1.9 MB, all of it its own); slower startup (≈ 6 ms; certificate verification in mbedTLS is slower than ring's assembly).
- C + OpenSSL: tiny binary but ≈ 9.4 MB RSS from the shared OpenSSL libraries; most CPU of the C builds per command.
- Go: ≈ 8.7–10.9 MB, 5 threads (runtime), ≈ 2× Rust's CPU for the same work.
- In C, the TLS library decides most of the footprint, not the language.

## Not measured (possible further savings)
A trimmed mbedTLS build (only TLS 1.3, P-256, AES-GCM), musl instead of glibc for the static C and Rust builds, Rust opt-level "z", Go with GOGC/GOMEMLIMIT tuning. Control plane not prototyped.

## Reproduce
`./certs/gen.sh && ./build.sh && REPS=7 python3 -I harness/bench.py && python3 -I harness/summarize.py`
