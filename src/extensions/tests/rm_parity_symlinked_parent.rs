//! A directory of tracked files replaced by a symbolic link to another directory.
//!
//! The entries below it are gone as far as git is concerned (`has_symlink_leading_path()`,
//! read-cache.c:1392-1398, diff-lib.c:42-78) and `unlink_entry()` does not reach through the
//! link (entry.c:602-603). zvcs deleted the files the link led to, and exited 0.
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const LINKED: &str = r#"
git init -q -b main
echo one >a; git add a; git commit -qm one; git tag v1
mkdir -p d/sub e; echo g >d/sub/g; echo h >e/h; echo f >d/f; echo two >a
git add .; git commit -qm two; age
git checkout -q -b side v1; echo s >s; git add s; git commit -qm side; git checkout -q main; age
mkdir real; mv d/sub real/sub; ln -s ../real/sub d/sub; rm -r e; ln -s real e; echo precious >real/h
log_hooks
"#;

#[test]
fn no_command_deletes_the_file_behind_the_link() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "link-delete");
    for script in [
        "git rm -r .",
        "git rm d/sub/g e/h",
        "git rm -rf .",
        "git checkout -q v1",
        "git checkout -qf v1",
        "git checkout-index -f -a",
        "git checkout-index -f e/h",
        "git checkout-index -a",
        "git checkout -- e/h",
        "git restore .",
        "git reset -q --keep v1",
        "git sparse-checkout set --no-cone /a",
    ] {
        let zvcs = cases.zvcs(LINKED, script);
        let stock = cases.stock(LINKED, script);
        assert_eq!(
            zvcs.files.get("r/real/h"),
            stock.files.get("r/real/h"),
            "`{script}`: the file behind the link"
        );
        assert_eq!((&zvcs.files, &zvcs.index, zvcs.code), (&stock.files, &stock.index, stock.code), "`{script}`");
    }
}

#[test]
fn entries_behind_the_link_read_as_deleted_and_stay_as_they_are() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "link-read");
    for script in [
        "git status --short",
        "git ls-files -d; git ls-files -m; git ls-files -t -c -d -m",
        "git reset -q HEAD; git ls-files -s",
        "git update-index --refresh",
    ] {
        cases.same(LINKED, script);
    }
}

const FORCED: &str = r#"
git init -q -b main
mkdir e; echo h >e/h; echo a >a; git add .; git commit -qm two; age
rm -r e; mkdir real; echo precious >real/h; ln -s real e
"#;

#[test]
fn an_orphan_switch_leaves_the_file_behind_the_link() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "link-orphan");
    for script in ["git switch -q --orphan o", "git switch -q --discard-changes --orphan o"] {
        let zvcs = cases.zvcs(FORCED, script);
        assert!(
            zvcs.files.get("r/real/h").is_some_and(|f| f.contains("precious")),
            "`{script}` removed real/h"
        );
    }
    cases.same(FORCED, "git switch -q --discard-changes --orphan o");
}
