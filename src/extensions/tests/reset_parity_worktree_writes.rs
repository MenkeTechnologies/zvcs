//! What `git reset` writes, and when: a clean file whose bytes differ from its blob is left
//! alone, a file standing where a directory belongs makes way for everything below it, and
//! nothing is written at all while the index is locked.
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const CONVERTED: &str = r#"
git init -q -b main
git config filter.up.clean 'tr A-Z a-z'; git config filter.up.smudge 'tr a-z A-Z'
printf '*.crlf text eol=crlf\n*.up filter=up\n' >.gitattributes
printf 'x\r\ny\r\n' >a.crlf; echo SHOUT >b.up; echo plain >c
git add . 2>/dev/null; git commit -qm one; age
echo changed >c
"#;

/// `oneway_merge()` sets `CE_UPDATE` only on an entry `ie_match_stat()` finds changed
/// (unpack-trees.c:2800-2825), whatever the filters made of the file.
#[test]
fn hard_leaves_clean_converted_files_alone() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "reset-converted");
    for script in ["git reset --hard", "git reset -q --hard; git status --short", "git checkout -f HEAD"] {
        cases.same(CONVERTED, script);
    }
    let after = cases.zvcs(CONVERTED, "git reset -q --hard");
    for name in ["r/a.crlf", "r/b.up"] {
        assert!(after.files[name].starts_with("kept"), "{name}: {}", after.files[name]);
    }
}

const FILE_FOR_DIRECTORY: &str = r#"
git init -q -b main
for d in d1 d2 d3 d4; do mkdir -p $d/s; for i in 1 2 3 4 5 6 7 8 9; do echo $d$i >$d/f$i; echo s$i >$d/s/g$i; done; done
git add .; git commit -qm one; age
rm -r d1 d2 d3 d4; echo file >d1; echo file >d2; ln -s nowhere d3; echo file >d4
"#;

/// `create_directories()` replaces the file once and goes on (entry.c:44-55). With the entries
/// of one directory spread over threads, the ones that lost the race were left out.
#[test]
fn every_file_below_a_replaced_directory_comes_back() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "reset-df");
    for _ in 0..3 {
        cases.same(FILE_FOR_DIRECTORY, "git reset -q --hard");
    }
    cases.same(FILE_FOR_DIRECTORY, "git restore -s HEAD -SW .");
    cases.same(FILE_FOR_DIRECTORY, "git checkout -q HEAD -- .");
}

const TWO_COMMITS: &str = r#"
git init -q -b main
echo one >a; git add a; git commit -qm one; git tag v1
echo two >a; echo b >b; git add .; git commit -qm two; age
echo local >a
log_hooks
"#;

/// The index is written ahead of `reset_refs()` and the lock is taken ahead of both
/// (builtin/reset.c:489-541).
#[test]
fn the_index_goes_first_and_a_held_lock_stops_everything() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "reset-order");
    cases.same(TWO_COMMITS, "git reset v1");
    cases.same(TWO_COMMITS, "git reset -N v1");
    for script in ["git reset --hard v1", "git reset v1", "git reset --keep v1", "git reset --soft v1"] {
        cases.same(TWO_COMMITS, &format!(": >.git/index.lock; {script}"));
    }
    cases.same(
        TWO_COMMITS,
        r#"printf '#!/bin/sh\n[ "$1" = prepared ] && git ls-files -s >&2; exit 0\n' >.git/hooks/reference-transaction
chmod +x .git/hooks/reference-transaction; git reset -q v1"#,
    );
}

const READ_ONLY: &str = r#"
git init -q -b main
mkdir d; echo one >a; echo one >d/f; echo one >z; git add .; git commit -qm one; git tag v1
echo two >a; echo two >d/f; echo two >z; git add .; git commit -qm two; age
rm d/f; chmod 555 d
"#;

/// A file that cannot be written is reported and the rest still go out; `reset --hard` then
/// dies before the index or `HEAD` move (unpack-trees.c:483-498, builtin/reset.c:522-526).
#[test]
fn an_unwritable_directory_costs_only_its_own_file() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "reset-ro");
    for script in [
        "git reset --hard v1",
        "git checkout -f v1",
        "git checkout -- .",
        "git restore .",
        "git restore -s v1 -SW .",
        "git checkout v1 -- .",
        "git checkout-index -f -a",
    ] {
        cases.same(READ_ONLY, script);
    }
}
