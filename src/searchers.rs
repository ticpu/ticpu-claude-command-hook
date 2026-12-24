//! What counts as a search: the hook folds one, and gf runs one and nothing else.
//!
//! `install` allows every gf invocation in settings.json, so gf is its own gate:
//! `child_is_a_search` is what stands between that rule and `gf --cmd sh`. The
//! hook and gf read the same lists here, so what the hook folds is what gf runs.
//!
//! The child is named bare and found through `PATH`: a `./rg` or `/tmp/x/rg` is
//! whatever file sits there, not a searcher.
//!
//! Only argv is checked. rg also reads options from the file RIPGREP_CONFIG_PATH
//! names, where a `--pre` runs unchecked. That variable is the user's own: a
//! `RIPGREP_CONFIG_PATH=… gf …` written by Claude does not match the allow rule,
//! which matches past known-safe variables only, so it prompts.

/// Commands that read files and print `path:line:` — the ones worth folding.
pub const SEARCHERS: [&str; 7] = ["grep", "egrep", "fgrep", "rgrep", "ugrep", "ug", "rg"];

/// Search options that hand the searcher a program of its own — a preprocessor, a
/// pager, an external command. An allow in front of one is an allow in front of
/// whatever it names.
const RUNS_A_PROGRAM: [&str; 7] = [
    "--pre",
    "--hostname-bin",
    "--filter",
    "--open-files-in-pager",
    "--ext-cmd",
    "--pager",
    "--view",
];

fn runs_a_program(word: &str) -> bool {
    let name = word
        .split('=')
        .next()
        .unwrap_or(word);
    RUNS_A_PROGRAM.contains(&name) || word.starts_with("-O")
}

/// `Ok` when `program args…` is a search gf may run.
pub fn child_is_a_search(program: &str, args: &[&str]) -> Result<(), String> {
    if program.contains('/') {
        return Err("name the searcher bare, it is found through PATH".to_string());
    }
    let search_args = match program {
        "git" => git_grep_args(args)?,
        _ if SEARCHERS.contains(&program) => args,
        _ => return Err("not a searcher".to_string()),
    };
    match search_args
        .iter()
        .find(|arg| runs_a_program(arg) || is_git_open_cluster(program, arg))
    {
        Some(arg) => Err(format!("{arg} runs a program")),
        None => Ok(()),
    }
}

/// The arguments after `grep`. Any global option but `-C` and `--no-pager` is
/// refused: `-c core.fsmonitor=…` or `--exec-path` runs a program.
fn git_grep_args<'a, 'b>(args: &'b [&'a str]) -> Result<&'b [&'a str], String> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match *arg {
            "grep" => return Ok(&args[i + 1..]),
            "-C" => i += 2,
            "--no-pager" => i += 1,
            other => return Err(format!("git {other}: only git [-C dir] [--no-pager] grep")),
        }
    }
    Err("git without grep".to_string())
}

/// The `-C` values ahead of git's subcommand, each relative to the one before it.
pub fn git_dirs<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut dirs = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "-C" => dirs.extend(args.next()),
            global if global.starts_with('-') => {}
            _ => break,
        }
    }
    dirs
}

/// `git grep -nO` opens the matches in a pager as surely as `-O` does.
fn is_git_open_cluster(program: &str, arg: &str) -> bool {
    program == "git" && arg.starts_with('-') && !arg.starts_with("--") && arg.contains('O')
}

#[cfg(test)]
mod tests {
    use super::child_is_a_search;

    #[test]
    fn every_searcher_runs() {
        for program in super::SEARCHERS {
            assert_eq!(
                child_is_a_search(program, &["-n", "foo", "src"]),
                Ok(()),
                "{program}"
            );
        }
        assert_eq!(child_is_a_search("git", &["grep", "-n", "foo"]), Ok(()));
        assert_eq!(
            child_is_a_search("git", &["-C", "/x", "--no-pager", "grep", "-n", "foo"]),
            Ok(())
        );
    }

    #[test]
    fn anything_else_is_refused() {
        for (program, args) in [
            ("sh", &["-c", "true"][..]),
            ("/usr/bin/rg", &["foo"]),
            ("./rg", &["foo"]),
            ("rg", &["--pre", "/x/decrypt", "foo"]),
            ("rg", &["--pre=/x/decrypt", "foo"]),
            ("rg", &["--hostname-bin=/x/h", "foo"]),
            ("ugrep", &["--filter=pdf:pdftotext", "foo"]),
            ("ugrep", &["--pager=less", "foo"]),
            ("git", &["log"]),
            ("git", &[]),
            ("git", &["-c", "core.fsmonitor=/x/run", "grep", "foo"]),
            ("git", &["--exec-path=/x", "grep", "foo"]),
            ("git", &["grep", "-Orm", "foo"]),
            ("git", &["grep", "-nO", "foo"]),
            ("git", &["grep", "--open-files-in-pager=rm", "foo"]),
        ] {
            assert!(
                child_is_a_search(program, args).is_err(),
                "{program} {args:?}"
            );
        }
    }
}
