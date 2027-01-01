//! `builtin_objectmode`, the attribute git computes (attr.c:1270-1341), and the `builtin_` names an
//! attributes file may not set (attr.c:190-197, :295, :359).
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

#[test]
fn the_mode_comes_from_the_worktree_or_with_cached_from_the_index() {
    let out = same_as_stock(
        "attr-mode",
        "echo a >a; echo x >x; chmod +x x; ln -s a ln; mkdir d; echo b >d/b; git add .; git commit -qm c; chmod +x a; echo n >new
         git init -q sub; git -C sub commit -q --allow-empty -m s; git init -q unborn
         git check-attr builtin_objectmode a x ln d d/ d/b new sub unborn
         git check-attr --cached builtin_objectmode a x ln d d/b new sub
         git check-attr --source=HEAD builtin_objectmode a d/b
         git check-attr -a a; git check-attr -z foo builtin_objectmode -- a | tr '\\0' '|'
         cd d && git check-attr builtin_objectmode b ../a",
    );
    assert!(out.contains("a: builtin_objectmode: 100755\nx: builtin_objectmode: 100755\nln: builtin_objectmode: 120000\n"), "{out}");
}

#[test]
fn a_path_that_does_not_exist_is_fatal_after_the_ones_before_it() {
    let out = same_as_stock("attr-missing", "echo a >a; git check-attr builtin_objectmode a nope a; echo $?");
    assert!(out.contains("fatal: unable to stat 'nope': No such file or directory\n"), "{out}");
}

#[test]
fn an_attributes_file_cannot_set_a_builtin_name() {
    let out = same_as_stock(
        "attr-reserved",
        "printf 'a builtin_objectmode=1 text\\nb builtin_x\\nc !builtin_objectmode\\n[attr]builtin_m x\\na foo\\n' >.gitattributes
         echo a >a; echo c >c; git check-attr builtin_objectmode text foo -- a c; git check-attr -a a; git add a; git ls-files",
    );
    assert!(out.contains("builtin_objectmode is not a valid attribute name: .gitattributes:1\n"), "{out}");
}
