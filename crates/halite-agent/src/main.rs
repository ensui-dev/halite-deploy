//! Agent that runs on each application server and deploys on the control plane's request.
//!
//! Skeleton from story E1-S1: answers `--version`; the real commands come in later stories.

use std::process::ExitCode;

use halite_core::About;

const ABOUT: About = About::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

/// Handles the command line; returns the text to print and the exit code.
fn run(args: &[String]) -> (String, u8) {
    match args {
        [flag] if flag == "--version" || flag == "-V" => {
            (format!("{ABOUT} protocol {}", halite_cicd_proto::PROTOCOL_VERSION), 0)
        }
        _ => (format!("usage: {} --version", ABOUT.name), 2),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (text, code) = run(&args);
    if code == 0 {
        println!("{text}");
    } else {
        eprintln!("{text}");
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn version_names_the_binary_core_and_protocol() {
        let (text, code) = run(&args(&["--version"]));
        assert_eq!(code, 0);
        assert!(text.starts_with(concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"))));
        assert!(text.contains("halite-core"));
        assert!(text.ends_with(&format!("protocol {}", halite_cicd_proto::PROTOCOL_VERSION)));
    }

    #[test]
    fn anything_else_prints_usage_and_exits_2() {
        for a in [&[][..], &["deploy"], &["--version", "extra"]] {
            let (text, code) = run(&args(a));
            assert_eq!(code, 2);
            assert!(text.starts_with("usage:"));
        }
    }
}
