//! A path with a `required` filter driver never reads `core.bigFileThreshold`,
//! against stock git.
//!
//! `index_fd()` sends a blob whose path `would_convert_to_git_filter_fd()`
//! accepts — a `filter` attribute naming a configured driver with `required`
//! set (convert.c:1386-1403) — through `index_stream_convert_blob()`, ahead of
//! the branch that reads the threshold (object-file.c:952-957). So an
//! unparsable `core.bigFileThreshold` is no refusal for `git add`, `git stage`
//! or `git hash-object --path` of such a file; the first other regular file
//! still dies on it, and `hash-object` of a file without the driver does too.
//!
//! zvcs died on the first regular file `add` hashed, driver or not, and
//! `hash-object` never read the key at all.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn run(bin: &str, dir: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("LC_ALL", "C")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "C")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (text(&out.stdout), text(&out.stderr), out.status.code())
}

/// Copy the pristine fixture to `run_dir`, the same path for both sides, run
/// `args` there with `bin`, and return the output with the index and the loose
/// objects it left.
fn outcome(bin: &str, stock: &str, pristine: &Path, run_dir: &Path, args: &[&str]) -> String {
    let _ = std::fs::remove_dir_all(run_dir);
    let ok = Command::new("cp").arg("-Rp").arg(pristine).arg(run_dir).status().unwrap();
    assert!(ok.success());
    let got = run(bin, run_dir, args);
    let index = run(stock, run_dir, &["ls-files", "-s"]).0;
    let objects = run(stock, run_dir, &["cat-file", "--batch-all-objects", "--batch-check"]).0;
    format!("{got:?}\n{index}{objects}")
}

#[test]
fn a_required_filter_streams_past_the_threshold() {
    let Some(stock) = stock_git::stock_git() else { return };
    let base = std::env::temp_dir().join(format!("zvcs-add-required-filter-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let pristine = base.join("pristine");
    std::fs::create_dir_all(&pristine).unwrap();
    assert_eq!(run(stock, &pristine, &["init", "-q"]).2, Some(0));
    assert_eq!(run(stock, &pristine, &["config", "filter.up.clean", "tr a-z A-Z"]).2, Some(0));
    std::fs::write(pristine.join(".gitattributes"), "*.dat filter=up\n").unwrap();
    std::fs::write(pristine.join("big.dat"), "abc\n".repeat(1000)).unwrap();
    std::fs::write(pristine.join("plain.txt"), "plain\n").unwrap();
    let run_dir = base.join("run");

    const REQUIRED: [&str; 4] = ["-c", "core.bigFileThreshold=warn", "-c", "filter.up.required=true"];
    const OPTIONAL: [&str; 2] = ["-c", "core.bigFileThreshold=warn"];
    let cases: &[(&[&str], &[&str])] = &[
        (&REQUIRED, &["add", "big.dat"]),
        (&REQUIRED, &["stage", "big.dat"]),
        // The driver's file goes in, the next regular file dies.
        (&REQUIRED, &["add", "-v", "big.dat", "plain.txt"]),
        (&REQUIRED, &["hash-object", "-w", "--path", "big.dat", "big.dat"]),
        (&REQUIRED, &["hash-object", "--path", "big.dat", "plain.txt"]),
        // Without `required` the threshold is read for every regular file.
        (&OPTIONAL, &["add", "big.dat"]),
        (&OPTIONAL, &["hash-object", "-w", "--path", "big.dat", "big.dat"]),
    ];
    for (config, args) in cases {
        let args: Vec<&str> = config.iter().chain(args.iter()).copied().collect();
        assert_eq!(
            outcome(BIN, stock, &pristine, &run_dir, &args),
            outcome(stock, stock, &pristine, &run_dir, &args),
            "{args:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}
