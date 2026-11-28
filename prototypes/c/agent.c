/*
 * Benchmark prototype of the deploy agent, C version.
 * Build with OpenSSL (default) or with -DUSE_MBEDTLS.
 *
 * Protocol (identical in the C, Go and Rust prototypes):
 *   frame   = 4-byte big-endian length (1..65536) + payload
 *   on connect the agent sends "hello <AGENT_TOKEN>"
 *   commands: "ping" -> "pong"
 *             "status" | "rollback" | "deploy vX.Y.Z" (1-4 digits each)
 *                 -> runs <script> <action> [version], replies "ok <exit>\n<stdout>"
 *             anything else -> "err invalid"
 *   EOF from the server -> exit 0
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define MAX_FRAME 65536
#define MAX_OUTPUT 60000

static int set_nodelay_cloexec(int fd) {
    int one = 1;
    if (setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one) != 0) return -1;
    return fcntl(fd, F_SETFD, FD_CLOEXEC);
}

#ifdef USE_MBEDTLS
#include <mbedtls/net_sockets.h>
#include <mbedtls/ssl.h>
#include <mbedtls/x509_crt.h>
#include <psa/crypto.h>

static mbedtls_ssl_context ssl;
static mbedtls_ssl_config conf;
static mbedtls_x509_crt ca;
static mbedtls_net_context net;

static int tls_connect(const char *cafile, const char *port) {
    if (psa_crypto_init() != PSA_SUCCESS) return -1;
    mbedtls_net_init(&net);
    mbedtls_ssl_init(&ssl);
    mbedtls_ssl_config_init(&conf);
    mbedtls_x509_crt_init(&ca);
    if (mbedtls_x509_crt_parse_file(&ca, cafile) != 0) return -1;
    if (mbedtls_net_connect(&net, "127.0.0.1", port, MBEDTLS_NET_PROTO_TCP) != 0) return -1;
    if (set_nodelay_cloexec(net.fd) != 0) return -1;
    if (mbedtls_ssl_config_defaults(&conf, MBEDTLS_SSL_IS_CLIENT, MBEDTLS_SSL_TRANSPORT_STREAM,
                                    MBEDTLS_SSL_PRESET_DEFAULT) != 0)
        return -1;
    mbedtls_ssl_conf_authmode(&conf, MBEDTLS_SSL_VERIFY_REQUIRED);
    mbedtls_ssl_conf_ca_chain(&conf, &ca, NULL);
    if (mbedtls_ssl_setup(&ssl, &conf) != 0) return -1;
    if (mbedtls_ssl_set_hostname(&ssl, "localhost") != 0) return -1;
    mbedtls_ssl_set_bio(&ssl, &net, mbedtls_net_send, mbedtls_net_recv, NULL);
    int r;
    while ((r = mbedtls_ssl_handshake(&ssl)) != 0)
        if (r != MBEDTLS_ERR_SSL_WANT_READ && r != MBEDTLS_ERR_SSL_WANT_WRITE) return -1;
    return 0;
}

static int tls_read_full(unsigned char *buf, size_t n) {
    size_t got = 0;
    while (got < n) {
        int r = mbedtls_ssl_read(&ssl, buf + got, n - got);
        if (r == MBEDTLS_ERR_SSL_WANT_READ || r == MBEDTLS_ERR_SSL_WANT_WRITE ||
            r == MBEDTLS_ERR_SSL_RECEIVED_NEW_SESSION_TICKET)
            continue;
        if (r <= 0) return -1;
        got += (size_t)r;
    }
    return 0;
}

static int tls_write_full(const unsigned char *buf, size_t n) {
    size_t put = 0;
    while (put < n) {
        int r = mbedtls_ssl_write(&ssl, buf + put, n - put);
        if (r == MBEDTLS_ERR_SSL_WANT_READ || r == MBEDTLS_ERR_SSL_WANT_WRITE) continue;
        if (r <= 0) return -1;
        put += (size_t)r;
    }
    return 0;
}
#else
#include <openssl/ssl.h>

static SSL *s;

static int tls_connect(const char *cafile, const char *port) {
    SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
    if (!ctx) return -1;
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    if (SSL_CTX_load_verify_locations(ctx, cafile, NULL) != 1) return -1;

    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return -1;
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_port = htons((uint16_t)atoi(port))};
    inet_pton(AF_INET, "127.0.0.1", &addr.sin_addr);
    if (connect(fd, (struct sockaddr *)&addr, sizeof addr) != 0) return -1;
    if (set_nodelay_cloexec(fd) != 0) return -1;

    s = SSL_new(ctx);
    if (!s || SSL_set_fd(s, fd) != 1) return -1;
    SSL_set_tlsext_host_name(s, "localhost");
    if (SSL_set1_dnsname(s, "localhost") != 1) return -1;
    return SSL_connect(s) == 1 ? 0 : -1;
}

static int tls_read_full(unsigned char *buf, size_t n) {
    size_t got = 0, r;
    while (got < n) {
        if (SSL_read_ex(s, buf + got, n - got, &r) != 1) return -1;
        got += r;
    }
    return 0;
}

static int tls_write_full(const unsigned char *buf, size_t n) {
    size_t put = 0, r;
    while (put < n) {
        if (SSL_write_ex(s, buf + put, n - put, &r) != 1) return -1;
        put += r;
    }
    return 0;
}
#endif

static unsigned char in[MAX_FRAME];
static unsigned char out[4 + MAX_FRAME];

static int read_frame(size_t *len) {
    unsigned char h[4];
    if (tls_read_full(h, 4) != 0) return -1;
    uint32_t n = ((uint32_t)h[0] << 24) | ((uint32_t)h[1] << 16) | ((uint32_t)h[2] << 8) | h[3];
    if (n == 0 || n > MAX_FRAME) return -1;
    if (tls_read_full(in, n) != 0) return -1;
    *len = n;
    return 0;
}

/* The payload must already be in out + 4. */
static int write_frame(size_t n) {
    out[0] = (unsigned char)(n >> 24);
    out[1] = (unsigned char)(n >> 16);
    out[2] = (unsigned char)(n >> 8);
    out[3] = (unsigned char)n;
    return tls_write_full(out, 4 + n);
}

static int reply(const char *msg) {
    size_t n = strlen(msg);
    memcpy(out + 4, msg, n);
    return write_frame(n);
}

/* "vX.Y.Z", each part 1-4 decimal digits. */
static int valid_version(const unsigned char *v, size_t n) {
    if (n < 6 || v[0] != 'v') return 0;
    int dots = 0, digits = 0;
    for (size_t i = 1; i < n; i++) {
        if (v[i] >= '0' && v[i] <= '9') {
            if (++digits > 4) return 0;
        } else if (v[i] == '.') {
            if (digits == 0 || dots == 2) return 0;
            dots++;
            digits = 0;
        } else {
            return 0;
        }
    }
    return dots == 2 && digits > 0;
}

static int run(const char *script, const char *action, const char *version) {
    int p[2];
    if (pipe2(p, O_CLOEXEC) != 0) return reply("err spawn");
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, p[1], 1);
    char *argv[] = {(char *)script, (char *)action, (char *)version, NULL};
    char *envp[] = {"PATH=/usr/bin:/bin", NULL}; /* never pass the token to the script */
    pid_t pid;
    int rc = posix_spawn(&pid, script, &fa, NULL, argv, envp);
    posix_spawn_file_actions_destroy(&fa);
    close(p[1]);
    if (rc != 0) {
        close(p[0]);
        return reply("err spawn");
    }

    char head[32];
    size_t used = 0;
    unsigned char *body = out + 4 + sizeof head; /* read output after room for the header */
    ssize_t r;
    while ((r = read(p[0], body + used, MAX_OUTPUT - used)) > 0) {
        used += (size_t)r;
        if (used == MAX_OUTPUT) { /* drain and discard the rest */
            char sink[4096];
            while (read(p[0], sink, sizeof sink) > 0) {}
            break;
        }
    }
    close(p[0]);
    int status = 0;
    waitpid(pid, &status, 0);
    int code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);

    int hl = snprintf(head, sizeof head, "ok %d\n", code);
    memmove(out + 4 + hl, body, used);
    memcpy(out + 4, head, (size_t)hl);
    return write_frame((size_t)hl + used);
}

static int handle(const char *script, size_t n) {
    if (n == 4 && memcmp(in, "ping", 4) == 0) return reply("pong");
    if (n == 6 && memcmp(in, "status", 6) == 0) return run(script, "status", NULL);
    if (n == 8 && memcmp(in, "rollback", 8) == 0) return run(script, "rollback", NULL);
    if (n > 7 && memcmp(in, "deploy ", 7) == 0 && valid_version(in + 7, n - 7)) {
        char version[16];
        memcpy(version, in + 7, n - 7);
        version[n - 7] = '\0';
        return run(script, "deploy", version);
    }
    return reply("err invalid");
}

int main(int argc, char **argv) {
    if (argc != 4) {
        fprintf(stderr, "usage: %s <ca.pem> <port> <script>\n", argv[0]);
        return 2;
    }
    const char *token = getenv("AGENT_TOKEN");
    if (!token || !*token || strlen(token) > 1024) return 2;
    if (tls_connect(argv[1], argv[2]) != 0) {
        fprintf(stderr, "tls connect failed\n");
        return 1;
    }
    int hn = snprintf((char *)out + 4, MAX_FRAME, "hello %s", token);
    if (write_frame((size_t)hn) != 0) return 1;

    size_t n;
    while (read_frame(&n) == 0)
        if (handle(argv[3], n) != 0) return 1;
    return 0;
}
