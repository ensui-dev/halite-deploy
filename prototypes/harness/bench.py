#!/usr/bin/env python3
"""Benchmarks the agent prototypes against a stub control plane.

For each agent and repetition it measures, from outside the process:
  startup     time from process start to the agent's "hello" (includes the TLS handshake)
  memory      RSS / PSS / private memory from /proc/<pid>/smaps_rollup, idle and after load,
              plus the peak (VmHWM)
  latency     round trip of "ping" (agent overhead only) and of commands that run the script
  cpu         CPU time used by the agent's own threads during the workload (children excluded)
and checks that every agent answers valid commands correctly and rejects every invalid one.
"""
import json
import os
import socket
import ssl
import statistics
import struct
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CA = os.path.join(ROOT, "certs", "ca.pem")
SCRIPT = os.path.join(ROOT, "harness", "deploy.sh")
TOKEN = "bench-token"

AGENTS = ["c-openssl", "c-mbedtls-static", "rust", "go"]
REPS = int(os.environ.get("REPS", "5"))
PINGS = int(os.environ.get("PINGS", "5000"))
EXECS = int(os.environ.get("EXECS", "500"))

VALID = ["deploy v1.2.3", "status", "rollback", "deploy v10.0.1234"]
INVALID = [
    "deploy 1.2.3", "deploy v1.2", "deploy v1.2.3.4", "deploy v12345.0.0", "deploy v1.2.3; rm -rf /",
    "deploy  v1.2.3", "Deploy v1.2.3", "ping ", "status\n", "rollback\x00", "deploy v1.2.3\x00x",
    "deploy v.1.2", "deploy v1..2", "deploy v1.2.", "deploy v1.2.-3", "deploy $(id)", "deploy v1.2.3 v4",
    "../../bin/sh", "x" * 65536,
]


def send(s, text):
    data = text.encode() if isinstance(text, str) else text
    s.sendall(struct.pack(">I", len(data)) + data)


def recv_exact(s, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise EOFError("agent closed the connection")
        buf += chunk
    return bytes(buf)


def recv(s):
    (n,) = struct.unpack(">I", recv_exact(s, 4))
    return recv_exact(s, n).decode(errors="replace")


def memory(pid):
    fields = {}
    with open(f"/proc/{pid}/smaps_rollup") as f:
        for line in f:
            parts = line.split()
            if len(parts) >= 2 and parts[0].endswith(":") and parts[1].isdigit():
                fields[parts[0][:-1]] = int(parts[1])
    with open(f"/proc/{pid}/status") as f:
        status = {l.split(":")[0]: l.split(":")[1].strip() for l in f if ":" in l}
    return {
        "rss_kb": fields["Rss"],
        "pss_kb": fields["Pss"],
        "private_kb": fields["Private_Clean"] + fields["Private_Dirty"],
        "peak_rss_kb": int(status["VmHWM"].split()[0]),
        "threads": int(status["Threads"]),
    }


def cpu_ns(pid):
    total = 0
    for tid in os.listdir(f"/proc/{pid}/task"):
        with open(f"/proc/{pid}/task/{tid}/schedstat") as f:
            total += int(f.read().split()[0])
    return total


def pct(values, p):
    values = sorted(values)
    return values[min(len(values) - 1, int(round(p / 100 * (len(values) - 1))))]


def one_run(binary, server_ctx):
    lsock = socket.socket()
    lsock.bind(("127.0.0.1", 0))
    lsock.listen(1)
    lsock.settimeout(10)
    port = lsock.getsockname()[1]

    t0 = time.perf_counter()
    proc = subprocess.Popen([binary, CA, str(port), SCRIPT],
                            env={"AGENT_TOKEN": TOKEN, "PATH": "/usr/bin:/bin"})
    raw, _ = lsock.accept()
    raw.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    s = server_ctx.wrap_socket(raw, server_side=True)
    hello = recv(s)
    startup_ms = (time.perf_counter() - t0) * 1000
    assert hello == f"hello {TOKEN}", hello

    time.sleep(2)
    idle = memory(proc.pid)
    cpu0 = cpu_ns(proc.pid)

    errors = 0
    ping_us = []
    for _ in range(PINGS):
        t = time.perf_counter()
        send(s, "ping")
        r = recv(s)
        ping_us.append((time.perf_counter() - t) * 1e6)
        errors += r != "pong"

    exec_us = []
    for i in range(EXECS):
        cmd = VALID[i % len(VALID)]
        t = time.perf_counter()
        send(s, cmd)
        r = recv(s)
        exec_us.append((time.perf_counter() - t) * 1e6)
        errors += r != f"ok 0\ndone {cmd}\n"

    rejected = 0
    for _ in range(20):
        for bad in INVALID:
            send(s, bad)
            r = recv(s)
            rejected += r == "err invalid"
            errors += r != "err invalid"

    cpu_ms = (cpu_ns(proc.pid) - cpu0) / 1e6
    loaded = memory(proc.pid)
    s.close()
    lsock.close()
    exit_code = proc.wait(timeout=10)

    return {
        "startup_ms": startup_ms,
        "idle": idle,
        "loaded": loaded,
        "ping_p50_us": statistics.median(ping_us),
        "ping_p99_us": pct(ping_us, 99),
        "exec_p50_us": statistics.median(exec_us),
        "exec_p99_us": pct(exec_us, 99),
        "cpu_ms": cpu_ms,
        "errors": errors,
        "rejected": rejected,
        "exit_code": exit_code,
    }


def main():
    server_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server_ctx.load_cert_chain(os.path.join(ROOT, "certs", "server.pem"), os.path.join(ROOT, "certs", "server.key"))
    server_ctx.num_tickets = 0  # no session tickets, so no agent is penalised for handling them

    results = {}
    for name in AGENTS:
        binary = os.path.join(ROOT, "bin", name)
        runs = []
        for rep in range(REPS):
            runs.append(one_run(binary, server_ctx))
            print(f"{name} run {rep + 1}/{REPS}: errors={runs[-1]['errors']}", file=sys.stderr)
        results[name] = {"size_bytes": os.path.getsize(binary), "runs": runs}

    with open(os.path.join(ROOT, "results.json"), "w") as f:
        json.dump({"reps": REPS, "pings": PINGS, "execs": EXECS, "results": results}, f, indent=2)
    print(os.path.join(ROOT, "results.json"))


if __name__ == "__main__":
    main()
