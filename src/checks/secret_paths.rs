//! Credential files: refused where the shell would print one, left to the normal
//! prompt where the value is captured instead. A transcript outlives its session,
//! so a value printed into one is spent.
//!
//! It runs first in `dispatch`: later checks emit allows, and a `grep` of a
//! secrets file must never reach one. Having no allow to withhold, it judges a
//! command `shell` cannot split whole — being wrong costs a prompt.
//!
//! Not a print:
//! - A path inside a `$( )`: a refusal that also blocks the credential's
//!   legitimate use leaves nothing to retry with. Substitutions are lifted out
//!   and the outer text decides, so a printer among the outer tokens is refused.
//! - The value of a key flag (`--sslkey`, and `-i` of the ssh family only),
//!   and a path named by a command that opens nothing: a mode change, a
//!   rename, a `stat`, a `test`, a `git log` with no patch flag.
//! - A search's pattern and a `jq`-family filter, each the one argument a
//!   command names and does not open. The filter is located by walking the
//!   flags; an unknown long option reads as a switch, and `-f` moves the filter
//!   into a file, leaving every positional a path.
//! - The body of a quoted, terminated heredoc, and a printer's own words:
//!   literal text nothing opens.
//! - Any path in a stage whose stdout ends in a file: what it read lands
//!   there. The last stdout redirect decides; its target, symlinks followed,
//!   is a regular file, `/dev/null` or a new name, never `>&N`, a device, a
//!   fifo, a variable or a hop through `/proc`, whose links are the hook's own
//!   and not the shell's. stderr is not weighed.
//! - A path read by `wc`, `install` or `sed -i`, which print none of it.
//!
//! A name is a credential by its basename — a word saying what it holds, a known
//! dotfile, an `id_` key without `.pub`, a key or keystore extension — or by a
//! directory component whose contents are credentials whatever the file is
//! called. The name rules give way, the directory rule never:
//! - A source or prose extension exempts the wording alone: a module about
//!   credentials is not one.
//! - A template word in the name, or a ciphertext extension: the values are
//!   removed or encrypted before either file is committed.
//! - A name that resolves and does not exist is a word, not a path. A glob or a
//!   variable has nothing to stat and is judged on its wording.
//! - A file git tracks: a committed credential was spent the day it landed, and
//!   the ones this watches for live outside any repo.
//!
//! `Read` and `Grep` are matched on the path they name; `Edit` and `Write` are
//! not, a write printing nothing. A name that reads like a credential and is not
//! one is answered by a waiver, named with none of the words above so that
//! creating it is not itself refused.
//!
//! Not caught: a recursive search rooted at a directory that merely contains
//! one, a `Grep` `glob` (a repo-wide `*password*` is ordinary), a value captured
//! and later echoed, a path printed into a consumer that then reads it, and a
//! quoted argument holding a space.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::checks::location::resolve;
use crate::checks::{marker, search_flags, shell};
use crate::input::HookInput;
use crate::output::HookOutput;

/// Words that make a file name say what it holds.
const SECRET_WORDS: &[&str] = &["credential", "passwd", "password"];

/// Names that carry no such word and hold credentials anyway.
const SECRET_NAMES: &[&str] = &[
    ".pgpass",
    ".netrc",
    "_netrc",
    ".my.cnf",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "authinfo",
    "kubeconfig",
    "shadow",
];

/// Extensions that identify a key, a certificate bundle or a password store.
const KEY_EXTENSIONS: &[&str] = &[
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    ".kdbx",
    ".ovpn",
];

/// Directories whose contents are credentials whatever the file inside is called.
const SECRET_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".password-store",
];

/// A name matched on wording alone is exempt here: a module or a page about
/// credentials is not one.
const PROSE_EXTENSIONS: &[&str] = &[
    ".rs", ".py", ".go", ".ts", ".tsx", ".js", ".jsx", ".c", ".h", ".cc", ".cpp", ".hpp", ".java",
    ".rb", ".php", ".pl", ".sh", ".nix", ".md", ".rst", ".adoc", ".txt",
];

/// A dot-separated word marking the file as a stand-in shipped with the values
/// taken out, wherever it sits in the name: `secrets.yaml.sample`, `.env.example`.
const TEMPLATE_WORDS: &[&str] = &["example", "sample", "template", "dist"];

/// Extensions saying the values inside are ciphertext, so reading one spends
/// nothing.
const CIPHERTEXT_EXTENSIONS: &[&str] = &[".eyaml", ".gpg", ".age", ".enc"];

/// Programs that put an argument on screen. Everything else is assumed to use the
/// value it was handed — what it then does with it is beyond this check.
const PRINTERS: &[&str] = &["echo", "printf", "print"];

/// Programs that name a file without opening it: they report or change what the
/// filesystem says about it, and cannot put a byte of its contents anywhere.
const OPENS_NOTHING: &[&str] = &[
    "ls", "stat", "test", "[", "chmod", "chown", "chgrp", "touch", "rm", "mkdir", "realpath",
    "dirname", "basename", "mv", "ln",
];

/// Programs that open a file and print none of its contents: a count, or a copy
/// written elsewhere.
const PRINTS_NONE_OF_IT: &[&str] = &["wc", "install"];

/// What turns `git log` into a printer of the file it names.
const PATCH_FLAGS: &[&str] = &[
    "-p",
    "-u",
    "--patch",
    "-c",
    "--cc",
    "--patch-with-stat",
    "--patch-with-raw",
];

/// Programs whose `-i` names an identity file. Anywhere else `-i` is a switch
/// (`grep -i`), and the path after it is read and printed.
const IDENTITY_PROGRAMS: &[&str] = &["ssh", "scp", "sftp", "ssh-copy-id"];

/// Flags whose value is a key the program opens for itself, whatever the program.
const KEY_FLAGS: &[&str] = &[
    "--identity-file",
    "--identity",
    "--key",
    "--keyfile",
    "--key-file",
    "--sslkey",
    "--client-key",
    "--private-key",
    "--tlscertificatekeyfile",
    "--ssh-key",
];
/// Programs whose first positional argument is an expression over their input
/// rather than a file — the same exemption a search's pattern gets: `jq -r
/// '.[]?|.key'` names a field, and `.key` reads like a key only because a filter
/// and a filename are spelled alike.
const FILTER_PROGRAMS: &[&str] = &["jq", "yq", "jaq", "gojq", "xq", "tomlq"];

/// Long options of those programs taking one value, and the four taking two. An
/// option this does not know is read as a switch; one taking a value it cannot
/// see leaves the filter unlocated rather than exempting the wrong word.
const FILTER_VALUE_FLAGS: &[&str] = &[
    "from-file",
    "indent",
    "output-format",
    "input-format",
    "split-exp",
];
const FILTER_PAIR_FLAGS: &[&str] = &["arg", "argjson", "slurpfile", "rawfile"];

/// Short options taking a value, which ends the cluster: the value is the rest of
/// the word or the word after it.
const FILTER_VALUE_SHORTS: &str = "fopI";

/// The waiver for a path this cannot tell from a credential: named in the deny,
/// created by a command the user approves, spent by the next refusal. Its own name
/// carries none of the words above, or the command creating it would be refused.
const WAIVER: &str = "transcript-read-waiver";

pub fn check(input: &HookInput) -> Option<HookOutput> {
    let printed = printed_path(input.command(), &input.cwd)?;
    refuse(&command_reason(&printed))
}

/// `Read` hands back the whole file and `Grep` the matching lines; both land in the
/// transcript, so the path alone decides.
pub fn tool(input: &HookInput) -> Option<HookOutput> {
    let named = match input
        .tool_name
        .as_str()
    {
        "Read" => input.file_path(),
        _ => input.path(),
    };
    let path = secret_path(named, &input.cwd)?;
    refuse(&tool_reason(&path))
}

/// A file the name rules read as a credential and the user knows is not one still
/// has to be readable, so the refusal names its own waiver. Spent only once
/// something has been refused: a marker no refusal consumes is one the next
/// refusal can still spend.
fn refuse(reason: &str) -> Option<HookOutput> {
    if marker::spend(WAIVER) {
        return None;
    }
    Some(HookOutput::deny(
        "PreToolUse",
        &format!(
            "{reason}\nIf this path is not a credential, run `{}` and repeat the call; that \
             waiver is spent on the next refusal.",
            marker::command(WAIVER)
        ),
    ))
}

/// Creating the waiver is prompted whatever the permission rules say, so an
/// allowlisted `touch` cannot hand one out unseen.
pub fn waiver_requested(command: &str) -> Option<HookOutput> {
    marker::creation_requested(command, WAIVER).then(|| {
        HookOutput::ask(
            "PreToolUse",
            "This creates a one-shot pass for the next command or read that names a credential \
             file: it is deleted as it is used. Approve only if that path holds nothing secret \
             on this box — the contents go into the session transcript.",
        )
    })
}

/// The first credential path this command would print, if any. A command that
/// cannot be split is judged whole: this check has no allow to withhold, so being
/// wrong costs a prompt rather than a tool call.
fn printed_path(command: &str, cwd: &str) -> Option<String> {
    // A quoted, terminated heredoc body is literal text nothing opens — a commit
    // message may name a credential file without reading one.
    let command = shell::inert_heredoc(command).map_or_else(
        || command.to_owned(),
        |(head, tail)| format!("{head}{tail}"),
    );
    let command = command.as_str();
    shell::chain_segments(command)
        .unwrap_or_else(|| vec![command])
        .iter()
        .find_map(|segment| leaked_by(segment, cwd))
}

fn leaked_by(segment: &str, cwd: &str) -> Option<String> {
    shell::pipeline_stages(segment)
        .unwrap_or_else(|| vec![segment])
        .iter()
        .find_map(|stage| leaked_by_stage(stage, cwd))
}

fn leaked_by_stage(stage: &str, cwd: &str) -> Option<String> {
    let spans = shell::substitution_spans(stage).unwrap_or_default();
    if opens_nothing(stage) || reads_without_printing(stage) {
        return None;
    }
    let outer = outside_substitutions(stage, &spans);
    if stdout_lands_in_a_file(&outer, cwd) {
        return None;
    }
    let patterns = shell::is_searcher(stage)
        .then(|| search_flags::pattern_words(stage))
        .flatten()
        .unwrap_or_default();
    let filter = filter_word(stage);
    // A printer opens nothing: an argument of its own is text on its way to the
    // screen, and only a substitution inside it can have read a file.
    let prints = shell::program(&outer).is_some_and(|program| PRINTERS.contains(&program));
    let identity_program =
        shell::program(&outer).is_some_and(|program| IDENTITY_PROGRAMS.contains(&program));
    let mut captured = None;
    let all = tokens(stage);
    for (i, (at, token)) in all
        .iter()
        .enumerate()
    {
        let Some(path) = secret_path(token, cwd) else {
            continue;
        };
        if handed_over(&all, i, identity_program) || patterns.contains(&i) || filter == Some(i) {
            continue;
        }
        if !spans
            .iter()
            .any(|span| span.contains(at))
        {
            if prints {
                continue;
            }
            return Some(path);
        }
        captured.get_or_insert(path);
    }
    let captured = captured?;
    prints_its_arguments(&outer).then_some(captured)
}

/// Which word of the stage is the filter a `jq`-family program applies to its
/// input. The paths after it are still read, so only that one index is exempt.
fn filter_word(stage: &str) -> Option<usize> {
    let program = shell::program(stage)?;
    if !FILTER_PROGRAMS.contains(&program) {
        return None;
    }
    let args = shell::program_args(stage)?;
    let base = stage
        .split_whitespace()
        .count()
        - args.len();
    let mut i = 0;
    // `-f`/`--from-file` puts the filter in a file, leaving every positional a path.
    let mut from_file = false;
    while let Some(word) = args
        .get(i)
        .copied()
    {
        if word == "--" {
            return (!from_file).then_some(base + i + 1);
        }
        if let Some(long) = word.strip_prefix("--") {
            let name = long
                .split('=')
                .next()
                .unwrap_or(long);
            from_file |= name == "from-file";
            i += 1;
            if long.contains('=') {
                continue;
            }
            i += if FILTER_PAIR_FLAGS.contains(&name) {
                2
            } else {
                usize::from(FILTER_VALUE_FLAGS.contains(&name))
            };
            continue;
        }
        let Some(cluster) = word
            .strip_prefix('-')
            .filter(|cluster| !cluster.is_empty())
        else {
            return (!from_file).then_some(base + i);
        };
        from_file |= cluster.contains('f');
        i += match cluster
            .chars()
            .position(|c| FILTER_VALUE_SHORTS.contains(c))
        {
            Some(at)
                if at + 1
                    == cluster
                        .chars()
                        .count() =>
            {
                2
            }
            _ => 1,
        };
    }
    None
}

/// The stage names a path without opening it. `git log` reports commits rather
/// than contents, so it belongs here until a flag asks for the patch.
fn opens_nothing(stage: &str) -> bool {
    match shell::program(stage) {
        Some("git") => {
            shell::command_word(stage) == Some("log")
                && shell::program_args(stage).is_some_and(|args| {
                    !args
                        .iter()
                        .any(|arg| prints_a_patch(arg))
                })
        }
        Some(program) => OPENS_NOTHING.contains(&program),
        None => false,
    }
}

/// The stage opens a file and prints none of it. `sed` only as `sed -i…` first:
/// any other spelling may print, and its script is not parsed.
fn reads_without_printing(stage: &str) -> bool {
    match shell::program(stage) {
        Some("sed") => shell::program_args(stage)
            .and_then(|args| {
                args.first()
                    .copied()
            })
            .is_some_and(|first| first.starts_with("-i") || first.starts_with("--in-place")),
        Some(program) => PRINTS_NONE_OF_IT.contains(&program),
        None => false,
    }
}

/// Where stdout ends up after the last redirect that moves it: a file, or a
/// stream that reaches the transcript. A `>` inside quotes is text, and a stage
/// whose quotes do not balance prints.
fn stdout_lands_in_a_file(outer: &str, cwd: &str) -> bool {
    let Some(quoted) = shell::quoted_spans(outer) else {
        return false;
    };
    let words = tokens(outer);
    let mut lands = false;
    for (i, (offset, word)) in words
        .iter()
        .enumerate()
    {
        let Some(at) = word.find('>') else {
            continue;
        };
        if !matches!(&word[..at], "" | "1" | "&")
            || quoted
                .iter()
                .any(|span| span.contains(&(offset + at)))
        {
            continue;
        }
        let glued = word[at..].trim_start_matches(['>', '|']);
        let target = match glued {
            "" => words
                .get(i + 1)
                .map_or("", |(_, next)| *next),
            _ => glued,
        };
        lands = is_file_target(shell::unquote_token(target), cwd);
    }
    lands
}

/// The redirect target, symlinks followed, is a regular file, `/dev/null`, or
/// a name not there yet. A device, a fifo, anything under `/proc`, or a
/// variable with nothing to stat can carry the bytes back to the transcript.
fn is_file_target(target: &str, cwd: &str) -> bool {
    if target.is_empty() || target.starts_with('&') {
        return false;
    }
    let Some(real) = resolvable(target, cwd).and_then(|path| outside_proc(&path)) else {
        return false;
    };
    match fs::metadata(&real) {
        Ok(meta) => meta.is_file() || real == Path::new("/dev/null"),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The path with its symlinks resolved one hop at a time, or `None` once a hop
/// enters `/proc`. Its links are the hook's own: `/dev/stdout` resolves to
/// whatever this process's fd 1 is, not the shell's, so `canonicalize` lies.
fn outside_proc(path: &Path) -> Option<PathBuf> {
    let mut pending: Vec<PathBuf> = vec![path.to_path_buf()];
    let mut real = PathBuf::from("/");
    let mut hops = 0;
    while let Some(next) = pending.pop() {
        let mut parts = next.components();
        if next.is_absolute() {
            real = PathBuf::from("/");
        }
        while let Some(part) = parts.next() {
            match part {
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
                Component::ParentDir => {
                    real.pop();
                }
                Component::Normal(name) => {
                    real.push(name);
                    if real.starts_with("/proc") {
                        return None;
                    }
                    let Ok(link) = fs::read_link(&real) else {
                        continue;
                    };
                    // A loop or a chain this long is not a file anyone writes to.
                    hops += 1;
                    if hops > 40 {
                        return None;
                    }
                    real.pop();
                    pending.push(
                        parts
                            .as_path()
                            .to_path_buf(),
                    );
                    pending.push(link);
                    break;
                }
            }
        }
    }
    Some(real)
}

fn prints_a_patch(arg: &str) -> bool {
    PATCH_FLAGS.contains(&arg)
        || arg.starts_with("-U")
        || arg.starts_with("-L")
        || arg.starts_with("--unified")
}

/// The path is the value of a flag naming a key for the program to open itself —
/// `ssh -i`, a client's `--sslkey`. The file is read by that program, not by the
/// shell, so nothing of it reaches the output.
fn handed_over(tokens: &[(usize, &str)], i: usize, identity_program: bool) -> bool {
    let flag = |token: &str| {
        let token = bare(token).to_ascii_lowercase();
        KEY_FLAGS.contains(&token.as_str()) || (identity_program && token == "-i")
    };
    if let Some((_, token)) = tokens.get(i) {
        if let Some((lhs, _)) = bare(token).split_once('=') {
            return flag(lhs);
        }
    }
    i > 0 && flag(tokens[i - 1].1)
}

/// The stage with its substitutions lifted out, which is what the shell runs with
/// their output in hand.
fn outside_substitutions(stage: &str, spans: &[std::ops::Range<usize>]) -> String {
    let mut outer = String::with_capacity(stage.len());
    let mut at = 0;
    for span in spans {
        outer.push_str(&stage[at..span.start]);
        at = span.end;
    }
    outer.push_str(&stage[at..]);
    outer
}

/// What becomes of a value a substitution read: an assignment holds it, a program
/// is handed it, and a printer puts it on screen. A substitution standing on its
/// own as the command runs the file's contents, which prints whatever fails.
fn prints_its_arguments(outer: &str) -> bool {
    match shell::program(outer) {
        Some(program) => PRINTERS.contains(&program),
        None => !is_assignment(outer),
    }
}

fn is_assignment(outer: &str) -> bool {
    let mut words = outer
        .split_whitespace()
        .filter(|word| !matches!(*word, "export" | "local" | "declare" | "readonly"))
        .peekable();
    words
        .peek()
        .is_some()
        && words.all(|word| {
            word.contains('=')
                && !word.starts_with('-')
                && !shell::unquote_token(word).starts_with('=')
        })
}

/// Whitespace-separated tokens with the byte offset each starts at, so a token can
/// be placed inside or outside a substitution span.
fn tokens(segment: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (at, c) in segment.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(at),
            (true, Some(from)) => {
                out.push((from, &segment[from..at]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        out.push((from, &segment[from..]));
    }
    out
}

/// The credential path a token names, if it names one. A name that resolves is
/// taken only when it exists, so a search pattern reading like one
/// (`rg 'aws/credentials' .`) does not refuse the search that quotes it. A
/// directory is not weighed that way: it says what is under it whether or not this
/// box has the file.
fn secret_path(token: &str, cwd: &str) -> Option<String> {
    let token = bare(token);
    // `--config=<path>` and `VAR=<path>` both carry the path on the right.
    let path = match token.split_once('=') {
        Some((lhs, rhs)) if is_flag_or_variable(lhs) => shell::unquote_token(rhs),
        _ => token,
    };
    if path.is_empty() {
        return None;
    }
    if in_secret_dir(path) {
        return Some(path.to_string());
    }
    let name = path
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    if !is_secret_name(&name) {
        return None;
    }
    match resolvable(path, cwd) {
        Some(resolved) => (resolved.exists() && !tracked(&resolved)).then(|| path.to_string()),
        None => Some(path.to_string()),
    }
}

/// The file is committed, so whatever it holds is already in a history the
/// transcript cannot spend twice — a checked-in `credentials.yaml` is a template, an
/// eyaml block or a value that needed rotating the day it landed. The watch is for
/// the credentials living on this box outside any repo. Only the wording rules give
/// way: a `.ssh` inside a repo is still a key directory.
fn tracked(path: &std::path::Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    match std::process::Command::new("git")
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(path)
        .current_dir(dir)
        // "did not match any file" is the untracked answer, not a failure.
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        // No git, or none to run it in: the path stands on its name, which refuses.
        Err(e) => {
            eprintln!("secret_paths: git ls-files {}: {e}", path.display());
            false
        }
    }
}

/// A token with the shell punctuation that can sit against a path stripped off
/// both ends. A leading `$` survives — it names a variable, and a path this cannot
/// resolve is judged on its wording.
fn bare(token: &str) -> &str {
    let token = token.trim_start_matches(['"', '\'', '`']);
    let token = token
        .strip_prefix("$(")
        .unwrap_or(token);
    token
        .trim_start_matches(['"', '\'', '`'])
        .trim_end_matches(['"', '\'', '`', ')', ';', '&', '|'])
}

fn is_flag_or_variable(lhs: &str) -> bool {
    lhs.starts_with('-')
        || (!lhs.is_empty()
            && lhs
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// Where the path will land, for the tokens whose text settles it. A glob or a
/// variable is judged on its wording instead — there is nothing to stat.
fn resolvable(path: &str, cwd: &str) -> Option<PathBuf> {
    if path.contains(['*', '?', '[', '$']) {
        return None;
    }
    match path.strip_prefix("~/") {
        Some(under) => Some(PathBuf::from(std::env::var_os("HOME")?).join(under)),
        None if path == "~" => None,
        None if cwd.is_empty() && !path.starts_with('/') => None,
        None => Some(resolve(path, cwd)),
    }
}

fn in_secret_dir(path: &str) -> bool {
    path.split('/')
        .any(|part| {
            SECRET_DIRS.contains(
                &part
                    .to_ascii_lowercase()
                    .as_str(),
            )
        })
}

fn is_secret_name(name: &str) -> bool {
    if is_template(name) || is_ciphertext(name) {
        return false;
    }
    if KEY_EXTENSIONS
        .iter()
        .any(|ext| name.ends_with(ext))
        || SECRET_NAMES.contains(&name)
        || is_env_file(name)
    {
        return true;
    }
    if is_prose(name) {
        return false;
    }
    name.starts_with("id_")
        || SECRET_WORDS
            .iter()
            .any(|word| name.contains(word))
}

fn is_prose(name: &str) -> bool {
    PROSE_EXTENSIONS
        .iter()
        .any(|ext| name.ends_with(ext))
        || name.ends_with(".pub")
}

fn is_template(name: &str) -> bool {
    name.split('.')
        .any(|part| TEMPLATE_WORDS.contains(&part))
}

fn is_ciphertext(name: &str) -> bool {
    CIPHERTEXT_EXTENSIONS
        .iter()
        .any(|ext| name.ends_with(ext))
}

/// `.envrc` is direnv's script, not an environment file.
fn is_env_file(name: &str) -> bool {
    name.strip_prefix(".env")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

fn command_reason(path: &str) -> String {
    format!(
        "{path} holds credentials and this command prints what it reads. The output is written \
         to the session transcript, which outlives the session, so a value that reaches it is \
         spent and has to be rotated.\n\
         Capture it instead of printing it:\n  \
         VAR=$(yq -r '<field>' {path})\n  \
         <client> \"$VAR\"\n\
         or inline: <client> \"$(yq -r '<field>' {path})\". Either shape prompts normally. Never \
         cat, grep, head or echo the file or the variable — if you need to see it, ask for it to \
         be run outside the session."
    )
}

fn tool_reason(path: &str) -> String {
    format!(
        "{path} holds credentials; the tool result would put its contents in the session \
         transcript, which outlives the session. Read one field in Bash without printing it — \
         VAR=$(yq -r '<field>' {path}) — and use \"$VAR\"."
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{is_secret_name, printed_path, secret_path};

    /// Existence decides the tokens that carry no directory, so the cases that turn
    /// on it need files on disk. Under `target/`, which is not searched or staged.
    fn fixtures() -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/secret-paths-fixtures");
        fs::create_dir_all(dir.join("src")).unwrap();
        for name in [
            "fsa-credentials.yaml",
            "fsa-secrets.yaml",
            ".env",
            ".env.example",
            "notes.md",
            "src/read_secret_management.rs",
            "wg.key",
        ] {
            fs::write(dir.join(name), "x\n").unwrap();
        }
        // Tests share the fixture concurrently: another may create it between a check and the create.
        match std::os::unix::fs::symlink("/proc/self/fd/1", dir.join("out-link")) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => panic!("out-link: {e}"),
            _ => {}
        }
        dir
    }

    fn denies(command: &str) -> bool {
        let cwd = fixtures();
        printed_path(command, &cwd.to_string_lossy()).is_some()
    }

    /// A repo of its own, so the fixtures above keep answering "untracked".
    fn committed_fixtures() -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/secret-paths-tracked");
        fs::create_dir_all(dir.join(".ssh")).unwrap();
        fs::write(dir.join("credentials.yaml"), "x\n").unwrap();
        fs::write(dir.join(".ssh/id_rsa"), "x\n").unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "--", "credentials.yaml", ".ssh/id_rsa"]);
        dir
    }

    #[test]
    fn a_committed_credential_name_reads_normally() {
        let dir = committed_fixtures();
        let cwd = dir.to_string_lossy();
        assert!(printed_path("cat credentials.yaml", &cwd).is_none());
        // The directory rule does not give way to tracking.
        assert!(printed_path("cat .ssh/id_rsa", &cwd).is_some());
    }

    #[test]
    fn printing_a_credential_file_is_refused() {
        for command in [
            "cat fsa-credentials.yaml",
            "rg -n 'uri' -A2 fsa-credentials.yaml",
            "yq '.eido.uri' fsa-credentials.yaml",
            "cat ~/.ssh/id_ed25519",
            "grep -rn key ~/.ssh/",
            "cat .env",
            "ls -l && head -5 fsa-credentials.yaml",
            "sed -n 's/.*uri: //p' fsa-credentials.yaml | head -1",
            "echo \"$(cat fsa-credentials.yaml)\"",
            // stdout sent back to a stream, or a `>` that is quoted text.
            "cat wg.key >&2",
            "cat wg.key 1>&2",
            "cat wg.key > /dev/stdout",
            "cat wg.key > /dev/fd/1",
            "cat wg.key > /proc/self/fd/1",
            "cat wg.key > out-link",
            "cat wg.key > $OUT",
            "cat wg.key > /dev/shm/x >&2",
            "grep 'a > b' ~/.ssh/id_rsa",
            "wg pubkey < wg.key",
            "wg pubkey < wg.key 2> err.log",
            "sed -n p ~/.ssh/authorized_keys",
            "sed -e 's/x/y/' --in-place ~/.ssh/authorized_keys",
            "grep -rn foo -i ~/.ssh/id_rsa",
            "sed -e 's/x/y/' -i ~/.ssh/authorized_keys",
            // Only the pattern is exempt; the paths after it are still read.
            "rg -n 'uri' ~/.ssh/id_rsa",
            "rg -e 'uri' -n ~/.ssh/id_rsa",
            "rg -f patterns.txt ~/.ssh/id_rsa",
            "git log -p -- ~/.ssh/id_rsa",
            "git log -L 1,5:$HOME/.ssh/id_rsa",
            "psql <<EOF\nselect 1;\nEOF\ncat fsa-credentials.yaml",
            // Only the filter is exempt; a path beside it is still read.
            "jq . .env",
            "jq -r '.uri' fsa-credentials.yaml",
            "jq -f query.jq fsa-credentials.yaml",
        ] {
            assert!(denies(command), "should deny: {command}");
        }
    }

    #[test]
    fn capturing_the_value_is_left_to_the_prompt() {
        for command in [
            "URI=$(yq -r '.eido.uri' fsa-credentials.yaml)",
            "export URI=$(yq -r '.eido.uri' fsa-credentials.yaml)",
            "mongosh --quiet \"$(yq -r '.eido.uri' fsa-credentials.yaml)\" --eval 'db.x.count()'",
            "PGPASSWORD=$(yq -r '.pg' fsa-credentials.yaml) psql -h db -c 'select 1'",
        ] {
            assert!(!denies(command), "should pass: {command}");
        }
    }

    #[test]
    fn a_file_about_credentials_is_not_one() {
        for command in [
            "rg -n foo src/read_secret_management.rs",
            // Handed to a program that opens it, or named without being opened.
            "ssh -i ~/.ssh/id_ed25519 host uptime",
            "scp -i ~/.ssh/id_ed25519 notes.md host:",
            "timeout 45 ssh -i ~/.ssh/id_ed25519 host uptime",
            "ssh -o BatchMode=yes -i ~/.ssh/id_rsa host 'run-probe'",
            "curl --key ~/.ssh/id_rsa https://example.test/",
            "chmod 600 ~/.ssh/id_ed25519",
            "ls -l ~/.ssh/",
            "mv vault/id_rsa vault/host-key.pem",
            "ln -s ~/.ssh/id_ed25519 keys/current",
            "test -f .env",
            "cat src/read_secret_management.rs",
            "rg -n secrets src/",
            "rg -rn 'aws/credentials' notes.md",
            "cat .env.example",
            "cat pkg/fsa/etc/fsa/secrets.yaml.sample",
            "git log --oneline -8 -- data/secrets.eyaml",
            // The pattern is the one argument a search does not open.
            "rg -n 'password|secret|\\*\\*\\*' src/display.rs",
            "rg -n \"\\$SECRET_TOKEN\" .",
            "grep -rn 'id_[a-z]*' notes.md",
            "rg -e 'password|*' -n src",
            // A printer opens nothing, so its own words are text, not files.
            "printf '%s\\n' 'rg -n password|secret|\\*\\*\\* src/'",
            "echo ~/.ssh/id_rsa",
            "rg --regexp='secrets/*' src",
            "git log --format=%s -- config/id_rsa*",
            "cat notes.md",
            // A name saying "secret" is not taken for a credential on its wording.
            "sed -e 's#secrets_file: .*#secrets_file: x#' notes.md",
            "cat fsa-secrets.yaml",
            "git commit -m 'fix: read the secret from the env'",
            "git commit -F - <<'EOF'\nfix: stop reading .env\n\nA `.key` filter is not a path.\nEOF\n",
            // A jq filter is the argument the program does not open.
            "glab api 'projects/213/variables' | jq -r '.[]?|.key'",
            "jq -r --arg n x '.[].key' response.json",
            "yq -o json '.secret' notes.md",
            "jq -r -- '.credentials' report.json",
            // stdout ends in a file, so what was read lands there.
            "wg pubkey < wg.key > wg.pub",
            "cat fsa-credentials.yaml > /dev/shm/x",
            "cat wg.key >> out 2>&1",
            "cat wg.key &> out",
            "cat wg.key > /dev/null",
            "cat wg.key >&2 > out",
            "K=$(grep ed25519 ~/.ssh/authorized_keys) && printf '%s\\n' \"$K\" >> c/root/.ssh/authorized_keys",
            // A count, a copy, an in-place edit: none of it printed.
            "wc -l ~/.ssh/authorized_keys",
            "install -m600 ~/.ssh/authorized_keys c/root/.ssh/authorized_keys",
            "sed -i '/old/d' c/root/.ssh/authorized_keys",
            "sed -i.bak 's/x/y/' ~/.ssh/authorized_keys",
        ] {
            assert!(!denies(command), "should pass: {command}");
        }
    }

    /// The waiver's own name must not read as a credential, or the command that
    /// creates it is refused and the way past a wrong refusal is unreachable.
    #[test]
    fn the_waiver_can_be_asked_for() {
        let touch = super::marker::command(super::WAIVER);
        assert!(printed_path(&touch, "").is_none(), "{touch}");
        assert!(super::waiver_requested(&touch).is_some());
    }

    #[test]
    fn a_bare_word_is_a_pattern_until_it_names_a_file() {
        let cwd = fixtures();
        let cwd = cwd.to_string_lossy();
        assert!(secret_path("credentials.yaml", &cwd).is_none());
        assert!(secret_path("fsa-credentials.yaml", &cwd).is_some());
        // Nothing to stat: judged on its wording.
        assert!(secret_path("$HOME/.ssh/id_rsa", &cwd).is_some());
        assert!(secret_path("~/.ssh/*", &cwd).is_some());
    }

    #[test]
    fn names_that_say_what_they_hold() {
        for name in [
            "fsa-credentials.yaml",
            ".env",
            ".env.local",
            ".pgpass",
            "id_ed25519",
            "server.pem",
            "wildcard.key",
            "vault.kdbx",
            "credentials",
        ] {
            assert!(is_secret_name(name), "should match: {name}");
        }
        for name in [
            "id_ed25519.pub",
            ".env.example",
            ".envrc",
            "secrets.yaml.sample",
            "secrets.sample.yaml",
            "server.sample.pem",
            "secrets.eyaml",
            "credentials.gpg",
            "secrets.txt",
            "fsa-secrets.yaml",
            "client_secret.json",
            "secret_paths.rs",
            "secrets.md",
            "keyring.go",
            "main.rs",
        ] {
            assert!(!is_secret_name(name), "should not match: {name}");
        }
    }
}
