#!/usr/bin/env python3
"""Measures halite-agent's footprint against its budgets (requirements §1.5) and fails
if any budget is exceeded.

It plays the control plane itself: a mutual-TLS server written with Python's ssl
module (independent of the agent's Rust TLS stack), with a throwaway CA, server and
agent certificate made by the openssl command. For each run it starts the agent, and
measures from outside the process (/proc):

  hello_ms        process start → the agent's hello received (includes TLS handshake)
  idle_private    private memory after 2 s connected and idle
  pings_private   private memory after 2,000 ping/pong round trips
  deploy_private  peak private memory while a deploy runs (the script prints 500 lines)
  binary          size of the agent binary

Usage: footprint.py <path to halite-agent> [--runs N] [--summary FILE]
Exit status 1 if a budget is exceeded, 2 on harness errors.
"""
import argparse
import json
import os
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time

# Budgets. hello_ms is the production target (< 50 ms); CI machines are noisy, so the
# check allows 4x before failing, and the summary shows the real figure.
BUDGETS = {
    "idle_private_kb": 4 * 1024,
    "pings_private_kb": 10 * 1024,
    "deploy_private_kb": 10 * 1024,
    "binary_kb": 5 * 1024,
    "hello_ms": 200,
}
DEPLOY_SCRIPT = """#!/bin/sh
case "$1" in
  status) echo '{"live":"v1.0.0","previous":null,"healthy":true,"services":{"backend":"healthy"}}' ;;
  *) i=0; while [ $i -lt 500 ]; do echo "step $i of the deploy, with some text to make the line realistic"; i=$((i+1)); done; sleep 1 ;;
esac
"""


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, capture_output=True)


def make_pki(d):
    openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", f"{d}/ca.key")
    openssl("req", "-x509", "-new", "-key", f"{d}/ca.key", "-sha256", "-days", "2", "-subj", "/CN=bench-ca", "-out", f"{d}/ca.pem")
    for name, san, usage in [("server", "DNS:halite.test", "serverAuth"), ("agent", "DNS:agent-1", "clientAuth")]:
        openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", f"{d}/{name}.raw")
        openssl("pkcs8", "-topk8", "-nocrypt", "-in", f"{d}/{name}.raw", "-out", f"{d}/{name}.key")
        with open(f"{d}/{name}.ext", "w") as f:
            f.write(f"subjectAltName={san}\nextendedKeyUsage={usage}\nbasicConstraints=CA:FALSE\n")
        openssl("req", "-new", "-key", f"{d}/{name}.key", "-subj", f"/CN={name}", "-out", f"{d}/{name}.csr")
        openssl("x509", "-req", "-in", f"{d}/{name}.csr", "-CA", f"{d}/ca.pem", "-CAkey", f"{d}/ca.key",
                "-CAcreateserial", "-days", "2", "-sha256", "-extfile", f"{d}/{name}.ext", "-out", f"{d}/{name}.pem")
    with open(f"{d}/deploy.sh", "w") as f:
        f.write(DEPLOY_SCRIPT)
    os.chmod(f"{d}/deploy.sh", 0o755)


def recv_exact(s, n):
    b = b""
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c:
            raise EOFError("agent closed the connection")
        b += c
    return b


def recv(s):
    (n,) = struct.unpack(">I", recv_exact(s, 4))
    return json.loads(recv_exact(s, n))


def send(s, m):
    d = json.dumps(m).encode()
    s.sendall(struct.pack(">I", len(d)) + d)


def private_kb(pid):
    total = 0
    with open(f"/proc/{pid}/smaps_rollup") as f:
        for line in f:
            if line.startswith(("Private_Clean:", "Private_Dirty:")):
                total += int(line.split()[1])
    return total


def one_run(agent, d, ctx):
    # A fresh state each run: the agent would otherwise (rightly) answer job 1 from its record.
    shutil.rmtree(f"{d}/state", ignore_errors=True)
    lsock = socket.socket()
    lsock.bind(("127.0.0.1", 0))
    lsock.listen(1)
    lsock.settimeout(10)
    port = lsock.getsockname()[1]
    with open(f"{d}/config.toml", "w") as f:
        f.write(f'state_dir = "{d}/state"\n[server]\naddress = "127.0.0.1:{port}"\nname = "halite.test"\n'
                f'ca = "{d}/ca.pem"\ncert = "{d}/agent.pem"\nkey = "{d}/agent.key"\n'
                f'[[project]]\nname = "bench"\ndriver = "script"\nscript = "{d}/deploy.sh"\n')
    t0 = time.perf_counter()
    proc = subprocess.Popen([agent, "run", "--config", f"{d}/config.toml"], env={"HALITE_LOG": "warn", "PATH": "/usr/bin:/bin"})
    try:
        s = ctx.wrap_socket(lsock.accept()[0], server_side=True)
        hello = recv(s)
        hello_ms = (time.perf_counter() - t0) * 1000
        assert hello["type"] == "hello", hello
        send(s, {"type": "welcome", "protocol": hello["protocol"]})
        time.sleep(2)
        idle = private_kb(proc.pid)
        for _ in range(2000):
            send(s, {"type": "ping"})
            while (m := recv(s))["type"] == "heartbeat":
                pass
            assert m["type"] == "pong", m
        pings = private_kb(proc.pid)
        # Sample memory from another thread while this one reads the deploy's messages.
        peak, stop = [0], threading.Event()
        def sample():
            while not stop.is_set():
                peak[0] = max(peak[0], private_kb(proc.pid))
                stop.wait(0.01)
        sampler = threading.Thread(target=sample)
        sampler.start()
        send(s, {"type": "deploy", "job_id": 1, "project": "bench", "version": "v1.0.0", "by": "bench", "major": False})
        lines, result = 0, None
        s.settimeout(30)
        try:
            while result is None:
                m = recv(s)
                if m["type"] == "job_log":
                    lines += 1
                elif m["type"] == "job_result":
                    result = m
        finally:
            stop.set()
            sampler.join()
        assert result and result["outcome"] == "succeeded", result
        assert lines == 500, f"expected 500 log lines, got {lines}"
        return {"hello_ms": hello_ms, "idle_private_kb": idle, "pings_private_kb": pings, "deploy_private_kb": peak[0]}
    finally:
        proc.terminate()
        proc.wait(timeout=10)
        lsock.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("agent")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--summary", help="append a Markdown table to this file (e.g. $GITHUB_STEP_SUMMARY)")
    a = ap.parse_args()
    agent = os.path.abspath(a.agent)
    with tempfile.TemporaryDirectory() as d:
        try:
            make_pki(d)
        except (OSError, subprocess.CalledProcessError) as e:
            print(f"harness error: cannot make certificates with openssl: {e}", file=sys.stderr)
            return 2
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        ctx.load_cert_chain(f"{d}/server.pem", f"{d}/server.key")
        ctx.load_verify_locations(f"{d}/ca.pem")
        ctx.verify_mode = ssl.CERT_REQUIRED
        ctx.num_tickets = 0
        runs = [one_run(agent, d, ctx) for _ in range(a.runs)]
    median = {k: sorted(r[k] for r in runs)[len(runs) // 2] for k in runs[0]}
    median["binary_kb"] = os.path.getsize(agent) / 1024
    rows, failed = [], False
    for key, budget in BUDGETS.items():
        ok = median[key] <= budget
        failed |= not ok
        unit = "ms" if key.endswith("_ms") else "KB"
        rows.append(f"| {key} | {median[key]:,.1f} {unit} | {budget:,} {unit} | {'ok' if ok else 'OVER BUDGET'} |")
    table = "\n".join(["| Measure (median of %d) | Value | Budget | |" % len(runs), "|---|---|---|---|", *rows])
    print(table)
    if a.summary:
        with open(a.summary, "a") as f:
            f.write("### halite-agent footprint\n\n" + table + "\n")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
