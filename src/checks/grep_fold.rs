//! Rewrites searches to fold through the sibling `gf`, per chain segment, so a
//! chained or `cd`-prefixed grep still folds.
//!
//! `gf` lands after the *last* search stage: a later `grep`/`rg` filters lines,
//! and its pattern can match the prefix gf strips. A `sort` or `uniq` moves it
//! too, since reordering folded output would part a line from the path above
//! it, while gf after them still sees whole lines. Everything past that point
//! must only display, a path-consuming `xargs` or `awk` getting truncated paths
//! otherwise.
//!
//! A search standing first runs under gf (`gf --cmd rg -- …`), which exits with
//! the search's status. Piped into a gf that ends the pipeline, that status
//! would be lost, and recovering it with `${PIPESTATUS[N]}` makes Claude Code
//! prompt despite the hook's allow ("A variable in braces in this command can't
//! be checked before it runs"). So a pipeline that would end on a piped gf,
//! one whose last search is not its first stage, is not folded.
//!
//! Not folded: a segment whose flags change the output shape gf parses, one that
//! runs a program of its own (`--pre`, `git grep -O`), one that redirects stdout.
//! A stderr-only redirect still folds, gf passing the error lines through.
//!
//! A rewrite is honoured only next to an allow, and that allow covers the whole
//! call. So the fold is emitted only when every other segment is one `vouch`
//! carries; a chain holding anything else keeps its prompt and forfeits the fold,
//! rather than the fold granting it permission.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::checks::location::dirs;
use crate::checks::shell;
use crate::checks::vouch::is_harmless_segment;
use crate::input::HookInput;
use crate::output::HookOutput;
use crate::searchers;

/// Sent on every rewritten grep, so it stays one line; `gf --help` has the rest.
const REASON: &str = "piped through gf: repeated paths folded, `base:` announces what was stripped";

pub fn check(input: &HookInput) -> Option<HookOutput> {
    let tool_input = input
        .tool_input
        .as_object()?;
    let gf = gf_path()?;
    let command = rewrite(input.command(), gf.to_str()?, &input.cwd)?;

    let mut updated = tool_input.clone();
    updated.insert("command".to_string(), Value::String(command));
    Some(HookOutput::rewrite(
        "PreToolUse",
        REASON,
        Value::Object(updated),
    ))
}

/// `gf` ships beside this binary in a checkout; the .deb keeps it out of `PATH`,
/// two letters being a name to leave to whoever claims it first.
pub(crate) fn gf_path() -> Option<PathBuf> {
    let exe = std::env::current_exe()
        .inspect_err(|e| eprintln!("hook: cannot locate own path, skipping gf rewrite: {e}"))
        .ok()?;
    let gf = gf_candidates(&exe)
        .into_iter()
        .find(|p| p.is_file())?;
    // Quoting a path with shell-special characters is not worth the risk.
    let printable = gf.to_str()?;
    printable
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+@".contains(c))
        .then_some(gf)
}

const PACKAGED_GF: &str = "libexec/ticpu-claude-command-hook/gf";

pub(crate) fn gf_candidates(exe: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = exe.parent() {
        candidates.push(dir.join("gf"));
    }
    if let Some(prefix) = exe
        .ancestors()
        .nth(2)
    {
        candidates.push(prefix.join(PACKAGED_GF));
    }
    candidates
}

/// Folds every segment that can be folded and leaves the rest verbatim, so one
/// unfoldable command in a chain costs only its own segment.
///
/// Claude Code only honours a rewrite next to an `allow`, and that allow covers
/// the *whole* call — so every segment has to be one this can vouch for: a
/// segment it folded, or one `vouch` carries. A chain holding anything else
/// forfeits the fold and keeps its prompt, rather than having the fold grant it
/// permission.
fn rewrite(command: &str, gf: &str, cwd: &str) -> Option<String> {
    let parts = shell::chain_parts(command)?;
    let segments: Vec<&str> = parts
        .iter()
        .map(|(segment, _)| *segment)
        .collect();
    let here = dirs(&segments, cwd);
    let folds: Vec<Option<String>> = segments
        .iter()
        .map(|segment| fold_segment(segment, gf))
        .collect();

    if !segments
        .iter()
        .zip(&here)
        .zip(&folds)
        .all(|((segment, here), fold)| fold.is_some() || is_harmless_segment(segment, here))
    {
        return None;
    }

    let mut out = String::with_capacity(command.len() + 64);
    let mut folded = false;
    for ((segment, operator), fold) in parts
        .iter()
        .zip(&folds)
    {
        match fold {
            Some(new) => {
                out.push_str(new);
                folded = true;
            }
            None => out.push_str(segment),
        }
        if !operator.is_empty() {
            out.push(' ');
            out.push_str(operator);
            out.push(' ');
        }
    }
    folded.then_some(out)
}

fn fold_segment(segment: &str, gf: &str) -> Option<String> {
    if !shell::is_search(segment) || shell::redirects_stdout(segment) {
        return None;
    }
    let stages = shell::pipeline_stages(segment)?;

    // gf goes after the last stage that still needs whole paths: a later search is
    // a line filter, and its pattern can match the prefix gf would strip.
    let mut at = 0;
    let mut git = false;
    let mut git_dirs = Vec::new();
    for (i, stage) in stages
        .iter()
        .enumerate()
    {
        if shell::is_line_filter(stage) {
            at = i + 1;
            continue;
        }
        if !shell::is_searcher(stage) {
            continue;
        }
        let program = shell::program(stage)?;
        let args = shell::program_args(stage)?;
        if args
            .iter()
            .any(|word| changes_output_shape(word))
            || searchers::child_is_a_search(program, &args).is_err()
        {
            return None;
        }
        if program == "git" {
            git = true;
            git_dirs = searchers::git_dirs(&args);
        }
        at = i + 1;
    }
    if !stages[at..]
        .iter()
        .all(|s| shell::is_display_only(s))
    {
        return None;
    }

    // A `git grep <rev>` path names no file on disk; `--git` lets gf check it in git.
    let flag = if git { " --git" } else { "" };
    let head = match (at == 1)
        .then(|| gf_runs(stages[0], gf, flag))
        .flatten()
    {
        Some(run) => run,
        // Piped, gf would hand back its own status instead of the search's.
        None if at == 0 || at == stages.len() => return None,
        None => {
            let dirs: String = git_dirs
                .iter()
                .map(|dir| format!(" --dir {dir}"))
                .collect();
            format!("{} | {gf}{flag}{dirs}", stages[..at].join(" | "))
        }
    };
    if at < stages.len() {
        return Some(format!("{head} | {}", stages[at..].join(" | ")));
    }
    Some(head)
}

/// `grep -rn foo src` as `gf --cmd grep -- -rn foo src`: gf runs the search and
/// exits with its status. `None` when the stage does not open on the searcher.
fn gf_runs(stage: &str, gf: &str, flag: &str) -> Option<String> {
    let stage = stage.trim();
    let mut from = 0;
    for word in stage.split_whitespace() {
        let start = from + stage[from..].find(word)?;
        from = start + word.len();
        if word.contains('=') && !word.starts_with('-') {
            continue;
        }
        let plain = word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c));
        let args = stage[from..].trim_start();
        let argv: Vec<&str> = args
            .split_whitespace()
            .collect();
        if !plain
            || shell::program(stage) != Some(word)
            || argv.is_empty()
            || searchers::child_is_a_search(word, &argv).is_err()
        {
            return None;
        }
        return Some(format!(
            "{}{gf}{flag} --cmd {word} -- {args}",
            &stage[..start]
        ));
    }
    None
}

/// `-q` prints nothing and `-Z`/`-z` swap the line and field separators gf keys
/// on, so folding either changes the result or cannot parse it.
fn changes_output_shape(word: &str) -> bool {
    if let Some(long) = word.strip_prefix("--") {
        let long = long
            .split('=')
            .next()
            .unwrap_or(long);
        return matches!(long, "quiet" | "silent" | "null" | "null-data");
    }
    word.starts_with('-') && word.contains(['q', 'Z', 'z'])
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    const GF: &str = "/opt/hook/gf";

    #[test]
    fn a_packaged_hook_looks_outside_its_own_directory() {
        let candidates = super::gf_candidates(Path::new("/usr/bin/ticpu-claude-command-hook"));
        assert_eq!(candidates[0], PathBuf::from("/usr/bin/gf"));
        assert_eq!(
            candidates[1],
            PathBuf::from("/usr/libexec/ticpu-claude-command-hook/gf")
        );
    }

    /// The directory only decides a `git add`, and no fold covers one.
    fn rewrite(command: &str, gf: &str) -> Option<String> {
        super::rewrite(command, gf, "/")
    }

    #[test]
    fn sole_grep_runs_under_gf() {
        assert_eq!(
            rewrite("grep -rn foo src", GF).unwrap(),
            "/opt/hook/gf --cmd grep -- -rn foo src"
        );
        assert_eq!(
            rewrite("rg -n 'a b' src", GF).unwrap(),
            "/opt/hook/gf --cmd rg -- -n 'a b' src"
        );
    }

    /// gf runs only what it would accept itself: a bare searcher, no git global.
    #[test]
    fn a_search_gf_would_refuse_is_not_handed_to_it() {
        for cmd in [
            "/usr/bin/rg -n foo src",
            "./rg -n foo src",
            "git -c core.pager=x grep -n foo",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
        assert_eq!(
            rewrite("/usr/bin/rg -n foo src | head", GF).unwrap(),
            "/usr/bin/rg -n foo src | /opt/hook/gf | head"
        );
    }

    #[test]
    fn gf_runs_the_search_ahead_of_the_pager() {
        assert_eq!(
            rewrite("grep -rn foo src | head -20", GF).unwrap(),
            "/opt/hook/gf --cmd grep -- -rn foo src | head -20"
        );
    }

    /// gf can only run a stage that opens on the searcher; behind a wrapper it is
    /// piped, and where it would then end the pipeline nothing is folded.
    #[test]
    fn a_wrapped_search_is_piped_or_left_alone() {
        assert_eq!(
            rewrite("nice rg -n foo src | head", GF).unwrap(),
            "nice rg -n foo src | /opt/hook/gf | head"
        );
        assert_eq!(rewrite("nice rg -n foo src", GF), None);
    }

    /// Claude Code prompts on a braced variable even next to the hook's allow.
    #[test]
    fn no_rewrite_needs_pipestatus() {
        for cmd in [
            "grep -rn foo src",
            "cd /x && grep -rn foo .",
            "grep -rn a x; grep -rn b y",
            "rg -n foo src | rg -v test",
            "rg -n foo src | head -100 | grep -v bar",
            "grep -rn foo . | sort | uniq -d",
            "git grep -n foo",
        ] {
            if let Some(out) = rewrite(cmd, GF) {
                assert!(!out.contains("PIPESTATUS"), "{cmd} -> {out}");
            }
        }
    }

    /// A later search filters lines, and its pattern can match the path prefix gf
    /// strips — so gf lands after it, not before.
    #[test]
    fn gf_goes_after_a_filtering_search() {
        assert_eq!(rewrite("rg -n foo src | rg -v test", GF), None);
        assert_eq!(
            rewrite("rg -n foo src | rg -v 'a.xml|b.xml' | head", GF).unwrap(),
            "rg -n foo src | rg -v 'a.xml|b.xml' | /opt/hook/gf | head"
        );
        assert_eq!(rewrite("rg -n foo src | head -100 | grep -v bar", GF), None);
    }

    #[test]
    fn a_shape_flag_on_any_search_stage_stops_the_fold() {
        assert_eq!(rewrite("rg -n foo src | grep -q bar", GF), None);
    }

    /// The fold's allow must not cover a search that runs a program of its own.
    #[test]
    fn a_search_that_executes_something_is_not_folded() {
        for cmd in [
            "git grep --open-files-in-pager=rm -n foo",
            "git grep -Orm -n foo",
            "git grep -nOrm foo | head",
            "git -c core.fsmonitor=/x/run grep -n foo | head",
            "ugrep --pager=less -n foo src | head",
            "rg --pre /x/decrypt -n foo src",
            "rg --pre=/x/decrypt -n foo src",
            "ugrep --filter='pdf:pdftotext' -n foo src",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }

    #[test]
    fn rewrites_the_other_searchers() {
        for cmd in ["rg -n foo src", "ugrep -rn foo src"] {
            assert!(rewrite(cmd, GF).is_some(), "{cmd}");
        }
    }

    /// Its paths may carry a `<rev>:` prefix only git can check.
    #[test]
    fn git_grep_asks_gf_for_git_mode() {
        assert_eq!(
            rewrite("git grep -n foo FETCH_HEAD -- src | head", GF).unwrap(),
            "/opt/hook/gf --git --cmd git -- grep -n foo FETCH_HEAD -- src | head"
        );
        assert_eq!(
            rewrite("git -C /x grep -n foo | head", GF).unwrap(),
            "/opt/hook/gf --git --cmd git -- -C /x grep -n foo | head"
        );
    }

    /// Piped, gf never sees the `-C` its paths are relative to.
    #[test]
    fn a_piped_git_grep_hands_gf_its_directory() {
        assert_eq!(
            rewrite("git -C /x -C y grep -n foo | sort | head", GF).unwrap(),
            "git -C /x -C y grep -n foo | sort | /opt/hook/gf --git --dir /x --dir y | head"
        );
        assert_eq!(rewrite("git -C '/a b' grep -n foo | sort | head", GF), None);
    }

    #[test]
    fn env_prefix_is_stepped_over() {
        assert_eq!(
            rewrite("LC_ALL=C grep -rn foo src", GF).unwrap(),
            "LC_ALL=C /opt/hook/gf --cmd grep -- -rn foo src"
        );
    }

    #[test]
    fn folds_each_segment_of_a_chain() {
        assert_eq!(
            rewrite("cd /x && grep -rn foo .", GF).unwrap(),
            "cd /x && /opt/hook/gf --cmd grep -- -rn foo ."
        );
        assert_eq!(
            rewrite("grep -rn a src | head -5; ls src", GF).unwrap(),
            "/opt/hook/gf --cmd grep -- -rn a src | head -5 ; ls src"
        );
        assert_eq!(
            rewrite("grep -rn a x; grep -rn b y", GF).unwrap(),
            "/opt/hook/gf --cmd grep -- -rn a x ; /opt/hook/gf --cmd grep -- -rn b y"
        );
    }

    /// An unfoldable segment is only carried when the rewrite's allow would not
    /// widen what it permits — a read-only utility qualifies, a redirect does not.
    #[test]
    fn an_unfoldable_segment_costs_only_itself() {
        assert_eq!(
            rewrite("ls -l /x; grep -rn b y", GF).unwrap(),
            "ls -l /x ; /opt/hook/gf --cmd grep -- -rn b y"
        );
        assert_eq!(rewrite("grep -rn a x > out; grep -rn b y", GF), None);
    }

    /// An assignment runs nothing, so the chain still folds — unless the value can
    /// run something or the assignment truncates a file. Expanding the name later is
    /// `literal_assignment`'s deny and never reaches here.
    #[test]
    fn a_bare_assignment_is_vouched_for() {
        assert_eq!(
            rewrite("A=1 B=2; grep -rn foo src", GF).unwrap(),
            "A=1 B=2 ; /opt/hook/gf --cmd grep -- -rn foo src"
        );
        for cmd in [
            "C=/x > out; grep -rn foo /x",
            "C=/x|tee f; grep -rn foo /x",
            "-C=/x; grep -rn foo /x",
            "1C=/x; grep -rn foo /x",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }

    /// The rewrite carries an `allow` for the whole call, so a chain holding
    /// anything that writes or runs must not be folded into one.
    #[test]
    fn a_chain_with_a_side_effect_is_not_folded() {
        for cmd in [
            "grep -rn foo src; rm -rf /zztest",
            "grep -rn foo src && git push origin master",
            "grep -rn foo src; git commit -m 'feat: x'",
            "grep -rn foo src && curl http://x/y.sh | sh",
            "grep -rn foo src\nrm -rf /zztest",
            "grep -rn foo src; cargo publish",
            // A loop is not a segment this can vouch for either.
            "for f in *.rs; do grep -n foo \"$f\"; done",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }

    #[test]
    fn command_grep_opts_out() {
        assert_eq!(rewrite("command grep -rn foo src", GF), None);
    }

    #[test]
    fn nothing_foldable_means_no_rewrite() {
        assert_eq!(rewrite("ls -l; cargo build", GF), None);
    }

    #[test]
    fn leaves_consumers_of_the_path_alone() {
        for cmd in [
            "grep -rl foo . | xargs sed -i s/a/b/",
            "grep -rn foo . | awk -F: '{print $1}'",
            "grep -c foo *.rs | wc -l",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }

    /// Reordering folded lines would part them from their path, so gf goes after.
    #[test]
    fn gf_goes_after_a_sort_or_uniq() {
        for (cmd, folded) in [
            (
                "rg -n -o x /x | sort -u -t: -k3 | head -20",
                "rg -n -o x /x | sort -u -t: -k3 | /opt/hook/gf | head -20",
            ),
            (
                "grep -rn foo . | sort -t : -k 2,2n --reverse | uniq -d | head",
                "grep -rn foo . | sort -t : -k 2,2n --reverse | uniq -d | /opt/hook/gf | head",
            ),
            (
                "grep -rn foo . | sort | grep -v bar | head",
                "grep -rn foo . | sort | grep -v bar | /opt/hook/gf | head",
            ),
        ] {
            assert!(
                rewrite(cmd, GF).is_some_and(|r| r.starts_with(folded)),
                "{cmd}"
            );
        }
        for cmd in [
            // Writes a file, runs a program, or reads a file instead of the pipe.
            "grep -rn foo . | sort -o out",
            "grep -rn foo . | sort --output=out",
            "grep -rn foo . | sort --compress-program=sh",
            "grep -rn foo . | sort other.txt",
            "grep -rn foo . | uniq - out",
            // Changes the lines gf parses.
            "grep -rn foo . | uniq -c",
            "grep -rn foo . | sort -z",
            "grep -rn foo . | sort -k",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }

    /// A stderr redirect neither writes stdout to a file nor hides anything; under
    /// gf it applies to gf, which reports the search's errors on its own stderr.
    #[test]
    fn a_stderr_redirect_still_folds() {
        assert_eq!(
            rewrite("grep -rn foo . 2>&1 | head", GF).unwrap(),
            "/opt/hook/gf --cmd grep -- -rn foo . 2>&1 | head"
        );
        assert_eq!(
            rewrite("rg -n foo src 2>&1", GF).unwrap(),
            "/opt/hook/gf --cmd rg -- -n foo src 2>&1"
        );
        assert_eq!(
            rewrite("grep -rn foo . 2>errs.log | head", GF).unwrap(),
            "/opt/hook/gf --cmd grep -- -rn foo . 2>errs.log | head"
        );
    }

    #[test]
    fn leaves_redirects_and_non_searches_alone() {
        for cmd in [
            "grep -rn foo . > out",
            "grep -rn foo . >out 2>&1",
            "echo $(grep -rn foo .)",
            "cat x | grep foo",
            "ls -l",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }

    #[test]
    fn leaves_output_shaping_flags_alone() {
        for cmd in [
            "grep -q foo file",
            "grep -rq foo .",
            "grep --quiet foo file",
            "grep -rZ foo .",
            "grep --null -r foo .",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }

    /// Any consumer that is not display-only stops the fold; an existing `gf` is
    /// just one instance, which is what keeps the rewrite from stacking. There is
    /// no gf-specific guard and the general rule is what to rely on.
    #[test]
    fn an_unknown_consumer_stops_the_fold() {
        for cmd in [
            "grep -rn foo src | /opt/hook/gf",
            "grep -rn foo src | gf",
            "grep -rn foo src | some-filter",
        ] {
            assert_eq!(rewrite(cmd, GF), None, "{cmd}");
        }
    }
}
