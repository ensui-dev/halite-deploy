//! The break-glass command line, run as the real binary: deploy, rollback and status
//! through the project's script, exit codes, the default login, and the project lock
//! shared with the agent.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use halite_agent::lock::ProjectLock;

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

struct Setup {
    dir: tempfile::TempDir,
    config: PathBuf,
}

fn setup(body: &str) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("deploy.sh");
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "state_dir = \"{d}/state\"\n[server]\naddress = \"x:1\"\nname = \"x\"\nca = \"/x\"\ncert = \"/x\"\nkey = \"/x\"\n\
             [[project]]\nname = \"vclubroom\"\ndriver = \"script\"\nscript = \"{s}\"\nenv = {{ HOME = \"{d}\" }}\n",
            d = dir.path().display(),
            s = script.display()
        ),
    )
    .unwrap();
    Setup { dir, config }
}

fn agent(setup: &Setup, args: &[&str], user: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_halite-agent"))
        .args(args)
        .arg("--config")
        .arg(&setup.config)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("USER", user)
        .output()
        .unwrap()
}

fn text(out: &Output) -> (String, String) {
    (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap_or_default().trim().to_owned()
}

#[test]
fn deploy_rollback_and_status_from_the_command_line() {
    let s = setup(REFERENCE);
    let out = agent(&s, &["deploy", "vclubroom", "v1.0.0"], "mario");
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("✓ pulled images for v1.0.0"), "{stdout}");
    assert!(stdout.contains("vclubroom succeeded; live: v1.0.0"), "{stdout}");

    assert_eq!(agent(&s, &["deploy", "vclubroom", "v1.1.0"], "mario").status.code(), Some(0));
    let out = agent(&s, &["rollback", "vclubroom"], "mario");
    assert_eq!(out.status.code(), Some(0), "{:?}", text(&out));
    assert_eq!(read(s.dir.path(), "live"), "v1.0.0");

    let (stdout, _) = text(&agent(&s, &["status"], "mario"));
    assert_eq!(
        stdout.trim(),
        "vclubroom: live v1.0.0, previous v1.1.0, healthy (backend healthy, proxy running)"
    );
    let (json, _) = text(&agent(&s, &["status", "vclubroom", "--json"], "mario"));
    let v: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
    assert_eq!(v["live"], "v1.0.0");
    assert_eq!(v["services"]["proxy"], "running");
}

#[test]
fn exit_codes_and_the_final_line_pass_through() {
    let s = setup(
        "#!/bin/sh\n[ \"$1\" = status ] && exit 1\necho '✖ the backends never got healthy' >&2\nexit 4\n",
    );
    let out = agent(&s, &["deploy", "vclubroom", "v1.0.0"], "mario");
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(4));
    assert!(stderr.contains("vclubroom broken (✖ the backends never got healthy)"), "{stderr}");
}

#[test]
fn the_invoking_user_is_recorded_unless_by_is_given() {
    let s = setup("#!/bin/sh\n[ \"$1\" = status ] && exit 1\necho \"$*\" > \"$HOME/args\"\n");
    agent(&s, &["deploy", "vclubroom", "v1.0.0"], "Mario.F");
    assert_eq!(read(s.dir.path(), "args"), "v1.0.0 --by mario-f");
    agent(&s, &["deploy", "vclubroom", "v2.0.0", "--major", "--by", "ops"], "Mario.F");
    assert_eq!(read(s.dir.path(), "args"), "v2.0.0 --by ops", "no major flag configured, so none passed");
}

#[test]
fn a_deploy_already_running_on_the_server_makes_it_busy() {
    let s = setup(REFERENCE);
    let _held = ProjectLock::try_acquire(&s.dir.path().join("state"), &"vclubroom".parse().unwrap()).unwrap();
    let out = agent(&s, &["deploy", "vclubroom", "v1.0.0"], "mario");
    assert_eq!(out.status.code(), Some(3));
    assert!(text(&out).1.contains("a deploy of vclubroom is already running on this server"));
    assert_eq!(read(s.dir.path(), "live"), "", "the script never ran");
}

#[test]
fn unknown_projects_and_bad_arguments_are_refused() {
    let s = setup(REFERENCE);
    let out = agent(&s, &["deploy", "other", "v1.0.0"], "mario");
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).1.contains("project other isn't configured"));
    let out = agent(&s, &["deploy", "vclubroom", "latest"], "mario");
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).1.contains("invalid version"));
}
