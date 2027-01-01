//! `git mv` of a directory that holds a submodule. Each expanded entry goes through the same
//! checks as a named source, so the submodule's `.gitmodules` path, its `.git` file and its
//! `core.worktree` follow it (builtin/mv.c:364-377, :595-602). zvcs moved the directory and
//! left all three naming the old place, which breaks the submodule.
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const NESTED: &str = r#"
git init -q -b main ../up; echo s >../up/s; git -C ../up add .; git -C ../up commit -qm s
git init -q -b main; echo a >a; mkdir -p dir/x; echo f >dir/f; echo g >dir/x/g
git submodule --quiet add ../up dir/sm 2>/dev/null; git submodule --quiet add ../up dir/x/deep 2>/dev/null
git add .; git commit -qm one
"#;

#[test]
fn submodules_below_a_moved_directory_follow_it() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "mv-dir-sub");
    for script in [
        "git mv dir dir2; cat .gitmodules; git submodule status; git -C dir2/sm status -sb",
        "mkdir n; git mv -v dir n; git -C n/dir/x/deep rev-parse --show-toplevel",
        "git mv -n dir dir2",
        "git mv dir/x x; git diff --cached --name-status",
    ] {
        cases.same(NESTED, script);
    }
}

#[test]
fn a_submodule_that_cannot_follow_stops_the_move() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "mv-dir-sub-refused");
    for script in [
        "echo '# edit' >>.gitmodules; git mv dir dir2",
        "rm -rf .git/modules/dir/sm; git mv dir dir2",
        "rm -rf .git/modules/dir/sm; git mv dir/sm sm",
    ] {
        cases.same(NESTED, script);
    }
}
