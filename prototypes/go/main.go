// Benchmark prototype of the deploy agent, Go version.
// Same protocol as the C and Rust prototypes (see ../c/agent.c).
package main

import (
	"crypto/tls"
	"crypto/x509"
	"encoding/binary"
	"fmt"
	"io"
	"os"
	"os/exec"
	"syscall"
)

const (
	maxFrame  = 65536
	maxOutput = 60000
)

func validVersion(v []byte) bool {
	if len(v) < 6 || v[0] != 'v' {
		return false
	}
	dots, digits := 0, 0
	for _, c := range v[1:] {
		switch {
		case c >= '0' && c <= '9':
			digits++
			if digits > 4 {
				return false
			}
		case c == '.':
			if digits == 0 || dots == 2 {
				return false
			}
			dots++
			digits = 0
		default:
			return false
		}
	}
	return dots == 2 && digits > 0
}

type agent struct {
	conn   *tls.Conn
	script string
	in     []byte
	out    []byte
}

func (a *agent) readFrame() ([]byte, error) {
	var h [4]byte
	if _, err := io.ReadFull(a.conn, h[:]); err != nil {
		return nil, err
	}
	n := binary.BigEndian.Uint32(h[:])
	if n == 0 || n > maxFrame {
		return nil, fmt.Errorf("bad frame length %d", n)
	}
	if _, err := io.ReadFull(a.conn, a.in[:n]); err != nil {
		return nil, err
	}
	return a.in[:n], nil
}

func (a *agent) writeFrame(payload []byte) error {
	a.out = a.out[:4]
	binary.BigEndian.PutUint32(a.out, uint32(len(payload)))
	a.out = append(a.out, payload...)
	_, err := a.conn.Write(a.out)
	return err
}

func (a *agent) run(args ...string) error {
	cmd := exec.Command(a.script, args...)
	cmd.Env = []string{"PATH=/usr/bin:/bin"} // never pass the token to the script
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return a.writeFrame([]byte("err spawn"))
	}
	if err := cmd.Start(); err != nil {
		return a.writeFrame([]byte("err spawn"))
	}
	body, _ := io.ReadAll(io.LimitReader(stdout, maxOutput))
	_, _ = io.Copy(io.Discard, stdout)
	code := 0
	if err := cmd.Wait(); err != nil {
		if ee, ok := err.(*exec.ExitError); ok {
			if ws, ok := ee.Sys().(syscall.WaitStatus); ok && ws.Signaled() {
				code = 128 + int(ws.Signal())
			} else {
				code = ee.ExitCode()
			}
		} else {
			code = 1
		}
	}
	return a.writeFrame(append([]byte(fmt.Sprintf("ok %d\n", code)), body...))
}

func (a *agent) handle(c []byte) error {
	switch {
	case string(c) == "ping":
		return a.writeFrame([]byte("pong"))
	case string(c) == "status":
		return a.run("status")
	case string(c) == "rollback":
		return a.run("rollback")
	case len(c) > 7 && string(c[:7]) == "deploy " && validVersion(c[7:]):
		return a.run("deploy", string(c[7:]))
	}
	return a.writeFrame([]byte("err invalid"))
}

func main() {
	if len(os.Args) != 4 {
		fmt.Fprintf(os.Stderr, "usage: %s <ca.pem> <port> <script>\n", os.Args[0])
		os.Exit(2)
	}
	token := os.Getenv("AGENT_TOKEN")
	if token == "" || len(token) > 1024 {
		os.Exit(2)
	}
	pem, err := os.ReadFile(os.Args[1])
	if err != nil {
		os.Exit(1)
	}
	roots := x509.NewCertPool()
	if !roots.AppendCertsFromPEM(pem) {
		os.Exit(1)
	}
	conn, err := tls.Dial("tcp", "127.0.0.1:"+os.Args[2], &tls.Config{RootCAs: roots, ServerName: "localhost"})
	if err != nil {
		fmt.Fprintln(os.Stderr, "tls connect failed:", err)
		os.Exit(1)
	}
	a := &agent{conn: conn, script: os.Args[3], in: make([]byte, maxFrame), out: make([]byte, 4, 4+maxFrame)}
	if err := a.writeFrame([]byte("hello " + token)); err != nil {
		os.Exit(1)
	}
	for {
		c, err := a.readFrame()
		if err != nil {
			if err == io.EOF {
				os.Exit(0)
			}
			os.Exit(1)
		}
		if err := a.handle(c); err != nil {
			os.Exit(1)
		}
	}
}
