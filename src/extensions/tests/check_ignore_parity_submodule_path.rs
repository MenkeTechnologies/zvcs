//! `git check-ignore` of a path inside a submodule dies before it answers for any other
//! (`die_path_inside_submodule()`, builtin/check-ignore.c:98), and `git init ''` is refused
//! rather than taken for the current directory (builtin/init-db.c:129-160).
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const SUBMODULE: &str = r#"
git init -q -b main ../up; echo s >../up/s; git -C ../up add .; git -C ../up commit -qm s
git init -q -b main; echo '*.o' >.gitignore
git submodule --quiet add ../up sm 2>/dev/null; git add .; git commit -qm one
"#;

#[test]
fn a_path_in_a_submodule_is_fatal() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "check-ignore-sub");
    for script in [
        "git check-ignore -v x.o sm/x",
        "git check-ignore sm/x.o",
        "git check-ignore -v x.o sm sm/",
        "printf 'x.o\\nsm/x\\ny.o\\n' | git check-ignore --stdin",
        "git init ''",
    ] {
        cases.same(SUBMODULE, script);
    }
}
