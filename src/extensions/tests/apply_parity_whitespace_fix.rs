//! `git apply --whitespace`: the fix, the report with its squelch limit and summary, blank lines at the
//! end of the file, and `whitespace` attributes (apply.c:1735-1990, :2530-2860, :3030-3320, ws.c:288-).
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

/// `patch` on stdin of `git apply` under every whitespace action, with what it leaves in `file`.
fn each_action(tag: &str, setup: &str, file: &str, patch: &str) -> String {
    same_as_stock(
        tag,
        &format!(
            "{setup}
             for m in warn error error-all fix nowarn; do for o in '' --check --index --3way --reject; do
             echo \"[$m $o]\"; echo \"[$m $o]\" >&2
             printf '{patch}' | git apply -v --whitespace=$m $o; echo $?; cat {file}; git reset -q --hard; git clean -fdq; done; done"
        ),
    )
}

#[test]
fn added_lines_are_fixed_by_the_path_attribute() {
    for name in ["z.w", "q.n", "q.s", "q.o"] {
        let patch = format!(
            "diff --git a/{name} b/{name}\\nnew file mode 100644\\n--- /dev/null\\n+++ b/{name}\\n@@ -0,0 +1,7 @@\\n+\\tx\\n+        y\\n+trail \\n+ \\tz\\n+w\\r\\n+\\n+\\n"
        );
        let out = each_action(
            &format!("ws-attr-{name}"),
            "printf '*.w whitespace=tab-in-indent,trailing-space\\nq.n -whitespace\\nq.s whitespace\\n' >.gitattributes; git add .; git commit -qm c",
            name,
            &patch,
        );
        assert!(name == "q.n" || out.contains("trailing whitespace"), "{out}");
    }
}

#[test]
fn blank_lines_added_at_the_end_are_dropped_by_the_fix() {
    let out = each_action(
        "ws-eof",
        "printf '1\\n2\\n3\\n' >e; git add e; git commit -qm c",
        "e",
        "diff --git a/e b/e\\n--- a/e\\n+++ b/e\\n@@ -1,3 +1,6 @@\\n 1\\n 2\\n 3\\n+4 \\n+\\n+\\n",
    );
    assert!(out.contains("new blank line at EOF"), "{out}");
}

#[test]
fn a_preimage_reaching_past_the_end_matches_blank_lines_only_under_fix() {
    each_action(
        "ws-beyond",
        "printf '1\\n2\\n3\\n' >e; git add e; git commit -qm c",
        "e",
        "diff --git a/e b/e\\n--- a/e\\n+++ b/e\\n@@ -2,4 +2,4 @@\\n 2\\n-3\\n+4\\n \\n \\n",
    );
}

#[test]
fn context_is_matched_with_whitespace_corrected() {
    each_action(
        "ws-context",
        "git config core.whitespace tab-in-indent; printf '\\ta \\nb\\nc\\n' >e; git add e; git commit -qm c",
        "e",
        "diff --git a/e b/e\\n--- a/e\\n+++ b/e\\n@@ -1,3 +1,3 @@\\n         a\\n-b\\n+\\tB \\n c\\n",
    );
}

#[test]
fn reports_stop_at_five_unless_every_error_is_asked_for() {
    let out = each_action(
        "ws-squelch",
        "echo 1 >a; git add a; git commit -qm c",
        "a",
        "diff --git a/a b/a\\n--- a/a\\n+++ b/a\\n@@ -1 +1,8 @@\\n 1\\n+a \\n+a \\n+a \\n+a \\n+a \\n+a \\n+a \\n",
    );
    assert!(out.contains("squelched 2 whitespace errors"), "{out}");
}
