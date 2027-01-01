//! How `git apply` reads a patch (apply.c:414-2130): headers that disagree, creation and deletion told
//! from an epoch timestamp, a broken patch after good ones, and patches that cannot be read at all.
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

const REPO: &str = "printf '1\\n' >a; mkdir d; echo b >d/b; git add .; git commit -qm c
t() { printf \"$1\" >../p; for o in '' --check '--stat --summary --numstat' --index --cached -R --3way; do echo \"[$o]\"; echo \"[$o]\" >&2; git apply $o ../p; echo $?; git status --porcelain; git reset -q --hard; git clean -fdq; done; }
";

fn patches(tag: &str, list: &[&str]) -> String {
    let calls: String = list.iter().map(|p| format!("t '{p}'\n")).collect();
    same_as_stock(tag, &format!("{REPO}{calls}"))
}

#[test]
fn headers_that_disagree() {
    patches(
        "apply-headers",
        &[
            "diff --git a/a b/a\\nnew file mode 100644\\ndeleted file mode 100644\\n",
            "diff --git a/a b/b\\nrename from a\\ncopy to b\\n",
            "diff --git a/a b/zz\\nsimilarity index 100%%\\nrename old a\\nrename new zz\\n",
            "diff --git a/a b/a\\nold mode 100644\\nnew mode 100755\\njunk\\ndiff --git a/d/b b/d/b\\nold mode 100644\\nnew mode 100755\\n",
        ],
    );
}

#[test]
fn a_traditional_patch_creates_or_deletes_by_its_hunks_and_timestamps() {
    patches(
        "apply-traditional",
        &[
            "--- a/nope\\n+++ b/nope\\n@@ -0,0 +1 @@\\n+x\\n",
            "--- a/nope\\n+++ b/nope\\n@@ -1 +1 @@\\n+x\\n",
            "--- a/nope\\t1970-01-01 00:00:00.000000000 +0000\\n+++ b/nope\\t2020-01-01 00:00:00.000000000 +0000\\n@@ -0,0 +1 @@\\n+x\\n",
            "--- a/a\\t2020-01-01 00:00:00.000000000 +0000\\n+++ b/a\\t1970-01-01 00:00:00.000000000 +0000\\n@@ -1 +0,0 @@\\n-1\\n",
        ],
    );
}

#[test]
fn a_bad_binary_patch_ends_the_input_and_a_corrupt_hunk_refuses_it() {
    let out = patches(
        "apply-broken",
        &[
            "diff --git a/a b/a\\nold mode 100644\\nnew mode 100755\\ndiff --git a/new b/new\\nindex 1..2\\nGIT binary patch\\nliteral 3\\nKcmZ\\n\\n",
            "diff --git a/a b/a\\n--- a/a\\n+++ b/a\\n@@ -1 +1 @@\\n-1\\n+x \\n@@ junk\\n",
            "diff --git a/a b/a\\n--- a/a\\n+++ b/a\\n@@ -1,2 +1,3 @@\\n 1\\n+x \\nfoo\\n",
        ],
    );
    assert!(out.contains("corrupt"), "{out}");
}

#[test]
fn a_patch_file_that_cannot_be_read_is_an_error() {
    let out = same_as_stock(
        "apply-unreadable",
        &format!("{REPO}git apply d; echo $?; git apply nosuch; echo $?; git -C d apply ../d; echo $?; git apply --stat d a; echo $?"),
    );
    assert!(out.contains("error: can't open patch 'nosuch': No such file or directory\n"), "{out}");
}
