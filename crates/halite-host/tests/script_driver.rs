//! The script driver against real scripts: a reference implementation of the
//! script-driver contract, every exit code, the cleared environment, timeouts that
//! must stop the whole process tree, and status parsing.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use halite_deploy_proto::{HostMessage, Outcome, Stream, VersionLabel};
use halite_host::config::{Config, ProjectConfig};
use halite_host::script::{self, Action};
use tokio::sync::mpsc;

/// A script that follows Halite's script-driver contract (like Virtual Clubroom's).
const REFERENCE: &str = r#"#!/bin/sh
dir=$(dirname "$0")
case "$1" in
  status)
    [ "$2" = "--json" ] || exit 2
    live=$(cat "$dir/live" 2>/dev/null)
    previous=$(cat "$dir/previous" 2>/dev/null)
    q() { if [ -n "$1" ]; then printf '"%s"' "$1"; else printf null; fi; }
    printf '{"live":%s,"previous":%s,"healthy":true,"services":{"backend":"healthy","proxy":"running"},"last":null}\n' "$(q "$live")" "$(q "$previous")"
    ;;
  rollback)
    [ -s "$dir/previous" ] || { echo "✖ no previous version" >&2; exit 2; }
    echo "✓ putting $(cat "$dir/previous") back"
    mv "$dir/previous" "$dir/live.new"; [ -s "$dir/live" ] && mv "$dir/live" "$dir/previous"; mv "$dir/live.new" "$dir/live"
    ;;
  v*)
    [ "$2" = "--by" ] && [ -n "$3" ] || { echo "✖ --by missing" >&2; exit 2; }
    echo "✓ pulled images for $1"
    echo "✓ backend healthy"
    [ -s "$dir/live" ] && cp "$dir/live" "$dir/previous"
    echo "$1" > "$dir/live"
    ;;
  *) echo "✖ unknown command" >&2; exit 2 ;;
esac
"#;

fn write_script(dir: &Path, body: &str) -> std::path::PathBuf {
    let path = dir.join("deploy.sh");
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn project(dir: &Path, body: &str, extra: &str) -> ProjectConfig {
    let script = write_script(dir, body);
    let text = format!(
        "[server]\naddress = \"x:1\"\nname = \"x\"\nca = \"/x\"\ncert = \"/x\"\nkey = \"/x\"\n\
         [[project]]\nname = \"vclubroom\"\ndriver = \"script\"\nscript = \"{}\"\nenv = {{ HOME = \"{}\" }}\n{extra}",
        script.display(),
        dir.display()
    );
    let config = Config::parse(&text).unwrap();
    assert_eq!(config.validate(), Vec::<String>::new());
    config.projects.into_iter().next().unwrap()
}

fn deploy(version: &str) -> Action {
    Action::Deploy { version: version.parse().unwrap(), by: "lee-m".parse().unwrap(), major: false }
}

fn logs(rx: &mut mpsc::Receiver<HostMessage>) -> Vec<(u32, Stream, String)> {
    let mut out = Vec::new();
    while let Ok(m) = rx.try_recv() {
        if let HostMessage::JobLog { seq, stream, line, .. } = m {
            out.push((seq, stream, line.to_string()));
        }
    }
    out
}

#[tokio::test]
async fn deploys_stream_their_output_and_report_what_is_live() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), REFERENCE, "");
    let (tx, mut rx) = mpsc::channel(64);

    let first = script::run_job(1, p.clone(), deploy("v1.0.0"), tx.clone()).await;
    assert_eq!(first.outcome, Outcome::Succeeded);
    assert_eq!(first.live, Some(VersionLabel::Release("v1.0.0".parse().unwrap())));
    assert_eq!(first.previous, None);
    assert_eq!(
        logs(&mut rx),
        [
            (0, Stream::Stdout, "✓ pulled images for v1.0.0".to_owned()),
            (1, Stream::Stdout, "✓ backend healthy".to_owned())
        ]
    );

    let second = script::run_job(2, p.clone(), deploy("v1.1.0"), tx.clone()).await;
    assert_eq!(second.live.unwrap().to_string(), "v1.1.0");
    assert_eq!(second.previous.unwrap().to_string(), "v1.0.0");

    let back = script::run_job(3, p.clone(), Action::Rollback { by: "lee-m".parse().unwrap() }, tx).await;
    assert_eq!(back.outcome, Outcome::Succeeded);
    assert_eq!(back.live.unwrap().to_string(), "v1.0.0");

    let status = script::status(&p).await.unwrap();
    assert!(status.healthy);
    assert_eq!(status.services.len(), 2);
}

#[tokio::test]
async fn exit_codes_become_outcomes_with_the_final_error_line() {
    let body = "#!/bin/sh\n[ \"$1\" = status ] && { echo '{\"live\":null,\"previous\":null,\"healthy\":false}'; exit 0; }\n\
                echo working\necho \"✖ failed with $(cat \"$HOME/code\")\" >&2\nexit $(cat \"$HOME/code\")\n";
    for (code, expected) in [
        (1, Outcome::Failed),
        (2, Outcome::Rejected),
        (3, Outcome::Busy),
        (4, Outcome::Broken),
        (7, Outcome::Failed),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("code"), code.to_string()).unwrap();
        let p = project(dir.path(), body, "");
        let (tx, mut rx) = mpsc::channel(64);
        let f = script::run_job(1, p, deploy("v1.0.0"), tx).await;
        assert_eq!(f.outcome, expected, "exit {code}");
        let message = f.message.unwrap().to_string();
        assert!(message.contains(&format!("✖ failed with {code}")), "{message}");
        if code == 7 {
            assert!(message.starts_with("unexpected exit code 7"), "{message}");
        }
        let streams: Vec<Stream> = logs(&mut rx).into_iter().map(|(_, s, _)| s).collect();
        // One line from each stream. Their order isn't fixed: stdout and stderr are separate
        // pipes, read concurrently.
        let count = |want: &Stream| streams.iter().filter(|s| *s == want).count();
        assert_eq!((streams.len(), count(&Stream::Stdout), count(&Stream::Stderr)), (2, 1, 1), "{streams:?}");
    }
}

#[tokio::test]
async fn scripts_get_only_their_configured_environment() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "#!/bin/sh\nenv\n", "");
    let (tx, mut rx) = mpsc::channel(64);
    script::run_job(1, p, deploy("v1.0.0"), tx).await;
    let env: Vec<String> = logs(&mut rx).into_iter().map(|(_, _, l)| l).collect();
    assert!(env.iter().any(|l| l == &format!("HOME={}", dir.path().display())), "{env:?}");
    assert!(env.iter().any(|l| l.starts_with("PATH=")), "{env:?}");
    // Variables of the host's own environment (cargo sets these for tests) must not leak.
    assert!(!env.iter().any(|l| l.starts_with("CARGO") || l.starts_with("RUST")), "{env:?}");
}

#[tokio::test]
async fn a_script_past_its_limit_is_stopped_with_everything_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let body = "#!/bin/sh\n[ \"$1\" = status ] && exit 1\nsleep 60 &\necho $! > \"$HOME/child\"\necho started\nwait\n";
    // 3 s, not 1 s: on a loaded machine the script could be stopped before it had written the
    // child's PID, and then there was nothing to check.
    let p = project(dir.path(), body, "timeout = \"3s\"");
    let (tx, _rx) = mpsc::channel(64);
    let started = std::time::Instant::now();
    let f = script::run_job(1, p, deploy("v1.0.0"), tx).await;
    assert!(started.elapsed() < Duration::from_secs(12), "{:?}", started.elapsed());
    assert_eq!(f.outcome, Outcome::Broken);
    assert!(f.message.unwrap().as_str().contains("timed out after 3 s"));
    let child = std::fs::read_to_string(dir.path().join("child")).unwrap().trim().to_owned();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!alive(&child), "the background child {child} was stopped too");
}

/// Whether a process is still running (a zombie doesn't count). Linux reads /proc; elsewhere
/// (macOS has no /proc) `ps` gives its state, where a leading `Z` is a zombie, the same rule.
fn alive(pid: &str) -> bool {
    if cfg!(target_os = "linux") {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
    } else {
        std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .stderr(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().starts_with('Z'))
    }
}

#[tokio::test]
async fn status_output_is_parsed_strictly_but_labels_are_cleaned() {
    let dir = tempfile::tempdir().unwrap();
    let ok = "#!/bin/sh\necho '{\"live\":\"main@abc1234\",\"previous\":\"v1.0.0\",\"healthy\":false,\"services\":{\"backend\":\"reverted ok\"},\"extra\":1}'\n";
    let s = script::status(&project(dir.path(), ok, "")).await.unwrap();
    assert!(matches!(s.live, Some(VersionLabel::Other(_))));
    assert_eq!(s.services.values().next().unwrap().as_str(), "reverted-ok");

    for (body, expected) in [
        ("#!/bin/sh\necho not json\n", "invalid JSON"),
        (
            "#!/bin/sh\necho '{\"live\":\"bad version!\",\"previous\":null,\"healthy\":true}'\n",
            "status --json",
        ),
        ("#!/bin/sh\necho '✖ docker is down' >&2\nexit 1\n", "docker is down"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let err = script::status(&project(dir.path(), body, "")).await.unwrap_err();
        assert!(err.contains(expected), "{err}");
    }
}

#[tokio::test]
async fn a_script_that_cannot_start_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "#!/bin/sh\n", "");
    std::fs::remove_file(&p.script).unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let f = script::run_job(1, p, deploy("v1.0.0"), tx).await;
    assert_eq!(f.outcome, Outcome::Rejected);
    assert!(f.message.unwrap().as_str().starts_with("cannot start the script"));
}
