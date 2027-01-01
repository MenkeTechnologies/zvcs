//! `cat-file --filter` in a batch: what is excluded, and how it is named.
//!
//! `batch_object_write()` (builtin/cat-file.c:560-590) excludes a blob whose size is
//! `>=` the limit and reports it under the name it was asked for by; the filters a
//! batch cannot run are refused by name with a usage error (:1272-1284). zvcs let a
//! blob of exactly the limit through and printed its object id.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

#[test]
fn the_limit_itself_is_excluded_under_the_name_asked_for() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "cat-file-filter", "");
    // `src/f0` holds `7.0` and a newline.
    for limit in ["3", "4", "5", "1k"] {
        for mode in ["--batch", "--batch-check", "--batch-command"] {
            let input = match mode {
                "--batch-command" => "info HEAD:src/f0\\ncontents HEAD:src/f0\\ninfo HEAD\\n",
                _ => "HEAD:src/f0\\nHEAD:src\\nHEAD:src/main.c\\nHEAD\\n",
            };
            let out = w.same(&format!("printf '{input}' | \"$GIT\" cat-file --filter=blob:limit={limit} {mode}"));
            assert_eq!(out.1.contains("HEAD:src/f0 excluded\n"), limit == "3" || limit == "4", "{limit} {mode}");
        }
        w.same(&format!("\"$GIT\" cat-file --filter=blob:limit={limit} --batch-all-objects --batch-check"));
    }
    w.same("printf 'HEAD:src/f0\\nHEAD\\nv1\\n' | \"$GIT\" cat-file --filter=object:type=commit --batch-check");
    w.same("echo HEAD:src/f0 | \"$GIT\" cat-file --filter=blob:none --follow-symlinks --batch-check");
}

#[test]
fn a_filter_a_batch_cannot_run_is_a_usage_error() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "cat-file-filter-refused", "");
    for args in [
        "--filter=tree:1 --batch-check",
        "--filter=sparse:oid=HEAD:src --batch-check",
        "--filter=blob:none --filter=blob:limit=3 --batch-check",
        "--filter=combine:blob:none+tree:0 --batch-check",
        "--filter=tree:1 -p HEAD",
        "--filter=blob:none -p HEAD",
        "--filter=blob:none --buffer -p HEAD",
        "--filter=bogus --batch-check",
        "--filter=blob:limit=x --batch-check",
        "--filter=tree:1 --no-filter --batch-check",
    ] {
        w.same(&format!("echo HEAD | \"$GIT\" cat-file {args}"));
    }
}
