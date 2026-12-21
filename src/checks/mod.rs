//! Routes a hook event to its checks. Each returns `Option<HookOutput>` and the
//! first to object wins, so the order in `dispatch` is part of each decision.
//!
//! For a Bash call: `secret_paths` first, since everything after it can allow and
//! a command printing a credential must never reach an allow; then the denies,
//! each waiver's creation prompt ahead of the deny it overrules; then, last, the
//! allows, so every objection gets first say. `forge_write` is called twice, its
//! refusals early and its prompt after every other refusal.
//!
//! Every check that can allow sits behind one gate in `allows`: a command
//! carrying a `$( )` or a backtick gets no allow from any of them, and neither
//! does one `shell` cannot scan. The substitution runs before the program a check
//! classified, so a read-only verb in front of it vouches for nothing, and telling
//! an inert `$(pwd)` from a live one is the classification these checks exist to
//! avoid needing. Only a check that denies looks inside a substitution.

mod attribution;
mod blind_edit;
mod broad_walk;
mod cargo_tools;
mod comment_cap;
pub mod design_rationale;
mod edited;
mod forge_write;
mod git_bypass;
mod glab_read_only;
mod glab_skill;
pub(crate) mod grep_fold;
mod idle_burn;
mod literal_assignment;
/// Path resolution every check needs, not git's alone.
mod location;
mod lone_echo;
mod marker;
mod pr_body;
mod remote_session;
mod search_flags;
mod search_stderr;
mod secret_paths;
mod shell;
mod sudo_journal;
mod systemd_read;
mod vouch;

use crate::input::HookInput;
use crate::output::HookOutput;

/// Route a hook event to the applicable checks. The first check to object wins;
/// `None` means every check allowed the action.
pub fn dispatch(input: &HookInput) -> Option<HookOutput> {
    match input
        .hook_event_name
        .as_str()
    {
        "PreToolUse" if input.tool_name == "Bash" => {
            let cmd = input.command();
            // First: the checks below can allow a command outright, and one that
            // prints a credential must never reach an allow.
            secret_paths::waiver_requested(cmd)
                .or_else(|| secret_paths::check(input))
                .or_else(|| glab_skill::check(input))
                .or_else(|| forge_write::deny(input))
                .or_else(|| design_rationale::disabled::requested(cmd))
                .or_else(|| design_rationale::shell_write::waiver_requested(cmd))
                .or_else(|| design_rationale::shell_write::check(cmd))
                .or_else(|| blind_edit::waiver_requested(cmd))
                .or_else(|| blind_edit::check(cmd))
                .or_else(|| git_bypass::check(input))
                .or_else(|| attribution::check(cmd))
                .or_else(|| broad_walk::check(cmd, &input.cwd))
                .or_else(|| idle_burn::check(cmd))
                .or_else(|| literal_assignment::check(cmd, &input.permission_mode))
                .or_else(|| sudo_journal::check(cmd))
                .or_else(|| remote_session::check(cmd))
                .or_else(|| search_stderr::check(cmd))
                .or_else(|| search_flags::check(cmd))
                .or_else(|| forge_write::ask(input))
                // Last, in order: an allow ends the chain, so every objection gets
                // first say — and a `git grep` still reaches the fold.
                .or_else(|| allows(input))
        }
        // Both hand file contents back as a tool result. Edit and Write do not, so
        // they are not asked here.
        "PreToolUse" if input.tool_name == "Read" || input.tool_name == "Grep" => {
            secret_paths::tool(input).or_else(|| {
                design_rationale::read_whole::record(input);
                None
            })
        }
        // MultiEdit is vestigial — Claude Code no longer emits it — so it is not matched.
        "PreToolUse" if input.tool_name == "Edit" || input.tool_name == "Write" => {
            design_rationale::pre_tool_use(input)
                .or_else(|| pr_body::pre_tool_use(input))
                .or_else(|| attribution::write(input))
                .or_else(|| comment_cap::pre_tool_use(input))
        }
        // The gate already reviewed it; this only says so, where the writer can read
        // it. A permission prompt's reason cannot: it is addressed to the reader.
        "PostToolUse" if input.tool_name == "Edit" || input.tool_name == "Write" => {
            design_rationale::post_tool_use(input)
        }
        "SessionStart" if input.source == "compact" => {
            design_rationale::read_whole::forget(input);
            None
        }
        _ => None,
    }
}

/// The checks that can end the permission decision outright. A command substitution
/// bars all of them: it runs before the program the check classified, so a `git log`
/// or a `cargo test` vouches for nothing once `$( )` is in its arguments. The
/// substitution is refused as a whole — telling an inert `$(pwd)` from a `$(curl | sh)`
/// is the classification the check itself was written to avoid needing.
fn allows(input: &HookInput) -> Option<HookOutput> {
    let cmd = input.command();
    // Ahead of the gate, and the only thing that goes there: a quote-delimited
    // heredoc body is literal, so a `$( )` or an apostrophe in a commit message is
    // text. This check applies the same gate to the head, which is what runs.
    if let Some(allowed) = vouch::allow_heredoc_commit(input) {
        return Some(allowed);
    }
    if shell::has_substitution(cmd) {
        return None;
    }
    grep_fold::check(input)
        .or_else(|| vouch::allow_chain(input))
        .or_else(|| vouch::allow_correction(input))
        .or_else(|| glab_read_only::allow(cmd))
        .or_else(|| systemd_read::allow(cmd))
        .or_else(|| cargo_tools::allow(cmd))
        .or_else(|| lone_echo::allow(cmd))
}
