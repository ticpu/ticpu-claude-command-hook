//! Runs the real gf: settings.json allows any gf call, so what gf agrees to run is
//! the permission boundary.

use std::io::Write;
use std::process::{Command, Stdio};

fn gf(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_gf"))
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("gf runs");
    (
        out.status
            .code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_program_that_is_not_a_search_never_runs() {
    let (code, stdout, stderr) = gf(&["--cmd", "sh", "--", "-c", "echo ran"]);
    assert_eq!(code, Some(2));
    assert!(!stdout.contains("ran"), "{stdout}");
    assert!(stderr.contains("refusing to run sh"), "{stderr}");
}

#[test]
fn gf_cmd_from_the_environment_is_held_to_the_same_rule() {
    let out = Command::new(env!("CARGO_BIN_EXE_gf"))
        .args(["-c", "echo ran"])
        .env("GF_CMD", "sh")
        .output()
        .expect("gf runs");
    assert_eq!(
        out.status
            .code(),
        Some(2)
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("ran"));
}

#[test]
fn a_search_runs_and_keeps_its_status() {
    let (code, stdout, _) = gf(&["--cmd", "grep", "--", "-n", "^name", "Cargo.toml"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("name = "), "{stdout}");
    let (code, _, _) = gf(&[
        "--cmd",
        "grep",
        "--",
        "-n",
        "zz-no-such-line-zz",
        "Cargo.toml",
    ]);
    assert_eq!(code, Some(1));
}

/// `git -C` prints paths relative to its directory, not to gf's.
#[test]
fn git_dash_c_paths_fold() {
    for (rev, base) in [(None, ""), (Some("HEAD"), "base: HEAD:\n")] {
        let mut args = vec!["--git", "--cmd", "git", "--"];
        args.extend(["-C", "src", "-C", "checks", "grep", "-n", "^use "]);
        args.extend(rev);
        args.extend(["--", "grep_fold.rs"]);
        let (code, stdout, stderr) = gf(&args);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(
            stdout.starts_with(&format!("{base}grep_fold.rs:")),
            "{stdout}"
        );
        assert_eq!(
            stdout
                .matches("grep_fold.rs")
                .count(),
            1,
            "{stdout}"
        );
    }
}

#[test]
fn piped_paths_resolve_from_dir() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_gf"))
        .args(["--git", "--dir", "src", "--dir", "checks"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("gf runs");
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(b"shell.rs:1:a\nshell.rs:2:b\n")
        .expect("gf reads stdin");
    let out = child
        .wait_with_output()
        .expect("gf exits");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "shell.rs:1:a\n:2:b\n");
}
