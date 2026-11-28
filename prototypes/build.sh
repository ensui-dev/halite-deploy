#!/bin/sh
# Builds every prototype into bin/ with release settings.
set -eu
cd "$(dirname "$0")"
mkdir -p bin
gcc -O2 -s -Wall -Wextra -o bin/c-openssl c/agent.c -lssl -lcrypto
gcc -O2 -s -Wall -Wextra -static -DUSE_MBEDTLS -o bin/c-mbedtls-static c/agent.c -lmbedtls -lmbedx509 -ltfpsacrypto
[ -f go/go.mod ] || (cd go && go mod init agent >/dev/null 2>&1)
(cd go && CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o ../bin/go .)
(cd rust && cargo build --release --quiet && cp target/release/agent ../bin/rust)
ls -l bin
