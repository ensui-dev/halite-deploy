// Benchmark prototype of the deploy agent, Rust version.
// Same protocol as the C and Go prototypes (see ../c/agent.c).
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::process::ExitStatusExt;
use std::process::{exit, Command, Stdio};
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

const MAX_FRAME: usize = 65536;
const MAX_OUTPUT: u64 = 60000;

type Tls = StreamOwned<ClientConnection, TcpStream>;

fn valid_version(v: &[u8]) -> bool {
    if v.len() < 6 || v[0] != b'v' {
        return false;
    }
    let (mut dots, mut digits) = (0, 0);
    for &c in &v[1..] {
        match c {
            b'0'..=b'9' => {
                digits += 1;
                if digits > 4 {
                    return false;
                }
            }
            b'.' => {
                if digits == 0 || dots == 2 {
                    return false;
                }
                dots += 1;
                digits = 0;
            }
            _ => return false,
        }
    }
    dots == 2 && digits > 0
}

fn write_frame(tls: &mut Tls, out: &mut Vec<u8>, payload: &[u8]) -> io::Result<()> {
    out.clear();
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    tls.write_all(out)?;
    tls.flush()
}

fn run(script: &str, args: &[&str]) -> Vec<u8> {
    let child = Command::new(script)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin") // never pass the token to the script
        .stdout(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(_) => return b"err spawn".to_vec(),
    };
    let mut body = Vec::new();
    let mut stdout = child.stdout.take().expect("piped");
    let _ = (&mut stdout).take(MAX_OUTPUT).read_to_end(&mut body);
    let _ = io::copy(&mut stdout, &mut io::sink());
    drop(stdout);
    let code = match child.wait() {
        Ok(s) => s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)),
        Err(_) => 1,
    };
    let mut reply = format!("ok {code}\n").into_bytes();
    reply.extend_from_slice(&body);
    reply
}

fn handle(script: &str, c: &[u8]) -> Vec<u8> {
    match c {
        b"ping" => b"pong".to_vec(),
        b"status" => run(script, &["status"]),
        b"rollback" => run(script, &["rollback"]),
        _ if c.len() > 7 && &c[..7] == b"deploy " && valid_version(&c[7..]) => {
            // valid_version guarantees ASCII
            run(script, &["deploy", std::str::from_utf8(&c[7..]).expect("ascii")])
        }
        _ => b"err invalid".to_vec(),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: {} <ca.pem> <port> <script>", args[0]);
        exit(2);
    }
    let token = match std::env::var("AGENT_TOKEN") {
        Ok(t) if !t.is_empty() && t.len() <= 1024 => t,
        _ => exit(2),
    };

    let mut roots = RootCertStore::empty();
    let certs = CertificateDer::pem_file_iter(&args[1]).unwrap_or_else(|_| exit(1));
    for cert in certs {
        roots.add(cert.unwrap_or_else(|_| exit(1))).unwrap_or_else(|_| exit(1));
    }
    let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap_or_else(|_| exit(1))
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from("localhost").expect("valid name");
    let conn = ClientConnection::new(Arc::new(config), name).unwrap_or_else(|_| exit(1));
    let sock = TcpStream::connect(("127.0.0.1", args[2].parse::<u16>().unwrap_or_else(|_| exit(2))))
        .unwrap_or_else(|_| exit(1));
    sock.set_nodelay(true).unwrap_or_else(|_| exit(1));
    let mut tls = StreamOwned::new(conn, sock);

    let mut out = Vec::with_capacity(4 + MAX_FRAME);
    let mut buf = vec![0u8; MAX_FRAME];
    if write_frame(&mut tls, &mut out, format!("hello {token}").as_bytes()).is_err() {
        eprintln!("tls connect failed");
        exit(1);
    }
    loop {
        let mut h = [0u8; 4];
        match tls.read_exact(&mut h) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => exit(0),
            Err(_) => exit(1),
        }
        let n = u32::from_be_bytes(h) as usize;
        if n == 0 || n > MAX_FRAME {
            exit(1);
        }
        if tls.read_exact(&mut buf[..n]).is_err() {
            exit(1);
        }
        let reply = handle(&args[3], &buf[..n]);
        if write_frame(&mut tls, &mut out, &reply).is_err() {
            exit(1);
        }
    }
}
