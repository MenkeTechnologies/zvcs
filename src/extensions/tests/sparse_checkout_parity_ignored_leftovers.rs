//! A directory that leaves the cone is removed with the ignored files left in it, and kept with
//! a warning when it holds an untracked file (`clean_tracked_sparse_directories()`,
//! builtin/sparse-checkout.c:168-200).
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const LEFTOVERS: &str = r#"
git init -q -b main
mkdir -p d/s e; echo '*.o' >.gitignore; echo a >a; echo f >d/f; echo g >d/s/g; echo h >e/h
git add .; git commit -qm one; age
"#;

#[test]
fn only_an_untracked_file_keeps_the_directory() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "sparse-leftovers");
    for make in [
        ":",
        "echo o >d/y.o",
        "mkdir d/s/t; echo o >d/s/t/y.o",
        "echo u >d/u",
        "echo u >d/s/u; echo o >d/y.o",
        "mkdir -p d/only/empty",
        "printf '!keep.o\\n' >d/s/.gitignore; echo k >d/s/keep.o",
    ] {
        cases.same(LEFTOVERS, &format!("{make}; git sparse-checkout set e"));
    }
}
