//! `git add` of a path that changed kind: a file that became a directory and the reverse, a
//! change of the executable bit alone, a submodule whose directory is gone, and a path behind
//! a symbolic link.
//!
//! `add_index_entry()` runs under `ADD_CACHE_OK_TO_REPLACE` and drops what the new path
//! collides with (read-cache.c:1225-1265). zvcs left `b` and `b/x` in one index, from which no
//! tree can be written.
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const REPLACED: &str = r#"
git init -q -b main
echo b >b; mkdir -p d/sub; echo f >d/f; echo g >d/sub/g; echo h >d.x; echo z >z
git add .; git commit -qm one; age
rm b; mkdir b; echo x >b/x; echo y >b/y
rm -r d; echo d >d
"#;

#[test]
fn a_new_path_replaces_the_entries_it_collides_with() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "add-df");
    for script in [
        "git add .",
        "git add -A && git write-tree",
        "git add -v b",
        "git add d",
        "git add b/x && git ls-files -s",
        "git add -N b/x && git ls-files -s",
        "git add -n .",
        "git add -u",
    ] {
        cases.same(REPLACED, script);
    }
}

const MODE_ONLY: &str = r#"
git init -q -b main
echo run >run; echo x >tool; chmod +x tool; git add .; git commit -qm one; age
chmod +x run; chmod -x tool
"#;

#[test]
fn a_change_of_mode_alone_is_staged() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "add-mode");
    for script in ["git add .", "git add -v run", "git add -u -v", "git -c core.fileMode=false add ."] {
        cases.same(MODE_ONLY, script);
    }
}

const SUBMODULE: &str = r#"
git init -q -b main ../up; echo s >../up/s; git -C ../up add .; git -C ../up commit -qm s
git init -q -b main; echo a >a
git submodule --quiet add ../up sm 2>/dev/null; git commit -qam one
"#;

#[test]
fn a_submodule_is_staged_when_it_moved_and_dropped_when_it_is_gone() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "add-sub");
    for script in [
        "rm -rf sm; git add -v .",
        "rm -rf sm; git add -u; git ls-files -s",
        "git -C sm commit -q --allow-empty -m two; git add -n .; git add -v .",
    ] {
        cases.same(SUBMODULE, script);
    }
}

const BEHIND_A_LINK: &str = r#"
git init -q -b main
mkdir e; echo h >e/h; echo a >a; git add .; git commit -qm one; age
mv e real; ln -s real e
"#;

#[test]
fn a_path_behind_a_symbolic_link_is_refused_by_name_and_removed_by_the_walk() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "add-link");
    for script in ["git add e/h", "git add a e/new", "git add -v .", "git add -u -v"] {
        cases.same(BEHIND_A_LINK, script);
    }
}
