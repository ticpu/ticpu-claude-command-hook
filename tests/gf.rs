//! Runs the real gf: settings.json allows any gf call, so what gf agrees to run is
//! the permission boundary.

use std::process::Command;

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
