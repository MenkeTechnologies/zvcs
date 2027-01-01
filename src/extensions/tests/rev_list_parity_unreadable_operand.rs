//! Revision operands that resolve to, or navigate through, a commit git cannot
//! read, in every command that parses them with `handle_revision_arg()`.
//!
//! * `handle_dotdot_1()` reads both endpoints with `parse_object()` and ends in
//!   `dotdot_missing()`'s `Invalid revision range` (revision.c:2053-2129), after
//!   whatever the read printed: `hash mismatch` (object.c:378-385), `bogus commit
//!   object`, or the die of a corrupt loose object.
//! * `get_nth_ancestor()` parses every commit it steps over and not the one it
//!   lands on (object-name.c:857-880), so `HEAD~3` names a missing c3 while
//!   `HEAD~4` prints `Could not read` for it, and prints it again when
//!   `die_verify_filename()` resolves the operand a second time.
//! * `<tag>^{}` reports `missing object referenced by` (tag.c:70-90).
//! * `try_difference()` prints both ends of a range before it looks at either
//!   (builtin/rev-parse.c:276-340).
//! * `rewrite_one()` runs `process_parents()` ahead of the commit being shown
//!   (revision.c:3988-4010), so `--parents -- <path>` stops a commit earlier.
//!
//! Skipped when no stock git is available.

#[path = "support/damaged_history.rs"]
mod damaged_history;
#[path = "support/stock_git.rs"]
mod stock_git;

use damaged_history::{assert_same, differences, history, Damage};
use stock_git::stock_git_at_least;

const OPERANDS: [&str; 20] = [
    "l3..HEAD",
    "HEAD..l3",
    "HEAD...l3",
    "HEAD~3..HEAD",
    "HEAD~4..HEAD",
    "t3..HEAD",
    "HEAD...tt3",
    "blob..HEAD",
    "HEAD...blob",
    "main...side",
    "l3",
    "t3",
    "HEAD~3",
    "HEAD~4",
    "l3^0",
    "t3^{}",
    "l4^@",
    "l4^!",
    "t3^!",
    "old~1",
];

const DAMAGES: [Damage; 7] = [
    Damage::Missing,
    Damage::Corrupt,
    Damage::BogusTree,
    Damage::BogusParent,
    Damage::Mismatch,
    Damage::Cycle,
    Damage::GraphOnly,
];

/// `<command> <operand>` for every operand, over every damaged history.
fn compare(tag: &str, commands: &[&str]) {
    compare_over(tag, commands, &DAMAGES);
}

fn compare_over(tag: &str, commands: &[&str], damages: &[Damage]) {
    let Some(git) = stock_git_at_least((2, 56, 0)) else { return };
    for &damage in damages {
        let repo = history(git, damage, &format!("{tag}-{damage:?}"));
        let cases: Vec<String> =
            commands.iter().flat_map(|c| OPERANDS.iter().map(move |o| c.replace("{}", o))).collect();
        assert_same(&format!("{damage:?}"), differences(git, &repo.0, &cases));
    }
}

#[test]
fn rev_list_reads_operands_like_stock() {
    compare("rev-list", &["rev-list {}", "rev-list --no-walk {}"]);
}

#[test]
fn log_reads_operands_like_stock() {
    compare("log", &["log --oneline {}"]);
}

#[test]
fn show_reads_operands_like_stock() {
    compare("show", &["show -s --oneline {}"]);
}

#[test]
fn shortlog_reads_operands_like_stock() {
    compare("shortlog", &["shortlog {}"]);
}

#[test]
fn rev_parse_reads_operands_like_stock() {
    compare("rev-parse", &["rev-parse {}", "rev-parse --verify {}"]);
}

#[test]
fn cherry_reads_operands_like_stock() {
    compare("cherry", &["cherry {}", "cherry HEAD {}", "cherry side {}"]);
}

#[test]
fn format_patch_reads_operands_like_stock() {
    let damages: Vec<Damage> = DAMAGES.into_iter().filter(|d| !matches!(d, Damage::GraphOnly)).collect();
    compare_over("format-patch", &["format-patch --stdout {}"], &damages);
}

/// A damaged commit the walk would only come to later ends it while the parents of
/// an earlier one are rewritten.
#[test]
fn parents_are_rewritten_ahead_of_the_walk() {
    // `rewrite_one()` never returns from a replacement cycle, in stock git either.
    let damages: Vec<Damage> = DAMAGES.into_iter().filter(|d| !matches!(d, Damage::Cycle)).collect();
    compare_over(
        "parents",
        &["rev-list --parents {} -- f", "rev-list --parents {} -- g"],
        &damages,
    );
    compare_over(
        "log-parents",
        &["log --oneline --parents {} -- g"],
        &damages[..damages.len() - 1],
    );
}
