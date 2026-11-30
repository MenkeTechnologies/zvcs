//! `git fast-import` edges a stream reaches without any error in its grammar.
//!
//! * `file_change_m()`/`file_change_cr()` refuse a path `verify_path()` rejects
//!   (builtin/fast-import.c:2490-2491, 2529-2530): `invalid path '../a'`.
//! * `strbuf_getline_lf()` empties `command_buf` at EOF, so a die that quotes it
//!   after the stream ran out quotes nothing; `vreportf()` shows a control
//!   character in the quoted line as `?`.
//! * `parse_data()` takes a byte count `strtoumax()` saturated and reports what
//!   is still missing at EOF instead of allocating it.
//! * `read_mark_file()` (:1828-1850) quotes a line that does not start with `:`
//!   with its newline.
//! * `dump_marks()` (:1769-1804) reports an unwritable marks file with
//!   `error()` and goes on, so the run exits 1.
//! * `cat_blob_write()` dies `write to frontend failed` (:3360-3364).
//! * `pack_report()` prints the window settings from `repo->settings`, which a run
//!   that never resolved a name or looked up an object leaves zeroed.
#![cfg(unix)]

use std::io::Write;
use std::process::{Command, Stdio};

#[path = "support/stock_git.rs"]
mod stock_git;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// Run `bin fast-import <args>` over `stream` in a fresh repository, which stock
/// makes and lists the refs of afterwards, with the pid in a crash report's name
/// normalised.
fn import(stock: &str, bin: &str, tag: &str, args: &[&str], stream: &[u8]) -> (i32, String, String) {
    let root = std::env::temp_dir().join(format!("zvcs-fi-paths-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    let git = |bin: &str, args: &[&str]| {
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .current_dir(&dir)
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("LC_ALL", "C");
        cmd
    };
    assert!(git(stock, &["init", "-q", "-b", "main"]).status().unwrap().success());
    let mut child = git(bin, &[&["fast-import"][..], args].concat())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stream).unwrap();
    let out = child.wait_with_output().unwrap();
    let refs = git(stock, &["for-each-ref"]).output().unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let mut err = String::from_utf8_lossy(&out.stderr).into_owned();
    if let Some(at) = err.find("fast_import_crash_") {
        let end = err[at..].find('\n').map_or(err.len(), |n| at + n);
        err.replace_range(at..end, "fast_import_crash_<pid>");
    }
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&refs.stdout);
    (out.status.code().unwrap_or(-1), stdout, err)
}

#[test]
fn path_eof_marks_and_report_edges_match_stock() {
    let Some(stock) = stock_git::stock_git() else { return };
    let commit = "commit refs/heads/main\ncommitter C <c@e> 1700000000 +0000\ndata 1\nx\n";
    let cases: Vec<(&str, Vec<&str>, Vec<u8>)> = vec![
        ("dotdot", vec!["--quiet"], format!("{commit}M 100644 inline ../a\ndata 1\nx\n").into_bytes()),
        ("dotgit", vec!["--quiet"], format!("{commit}M 100644 inline .git/a\ndata 1\nx\n").into_bytes()),
        (
            "rename",
            vec!["--quiet"],
            format!("{commit}M 100644 inline a\ndata 1\nx\nR a b/../c\n").into_bytes(),
        ),
        ("alias-eof", vec!["--quiet"], b"alias\nmark :1\n".to_vec()),
        ("blob-eof", vec!["--quiet"], b"blob\nmark :1\n".to_vec()),
        ("cr", vec!["--quiet"], b"blob\r\ndata 1\nx\n".to_vec()),
        ("huge", vec!["--quiet"], b"blob\ndata 99999999999999999999\n".to_vec()),
        ("stats-reset", vec![], b"reset refs/heads/x\n\nprogress p\n".to_vec()),
        (
            "stats-null",
            vec![],
            b"reset refs/heads/main\nfrom 0000000000000000000000000000000000000000\n".to_vec(),
        ),
        ("bad-fd", vec!["--quiet", "--cat-blob-fd=9"], b"blob\nmark :1\ndata 1\nx\ncat-blob :1\n".to_vec()),
        ("marks-dir", vec!["--quiet", "--export-marks=f/m"], b"blob\nmark :1\ndata 1\nx\n".to_vec()),
    ];
    for (tag, args, stream) in &cases {
        let want = import(stock, stock, &format!("s-{tag}"), args, stream);
        assert_eq!(import(stock, ZVCS, &format!("z-{tag}"), args, stream), want, "{tag}");
    }
    // A marks file that is not one, and one whose directory is a file.
    let dir = std::env::temp_dir().join(format!("zvcs-fi-paths-marks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("bad");
    std::fs::write(&bad, "feature done\n:1 0000000000000000000000000000000000000001\n").unwrap();
    let blocker = dir.join("file");
    std::fs::write(&blocker, "").unwrap();
    let import_arg = format!("--import-marks={}", bad.display());
    let export_arg = format!("--export-marks={}/m", blocker.display());
    for (tag, args) in [("import-bad", vec![import_arg.as_str()]), ("export-blocked", vec!["--quiet", export_arg.as_str()])] {
        let stream = b"blob\nmark :1\ndata 1\nx\n";
        let want = import(stock, stock, &format!("s-{tag}"), &args, stream);
        assert_eq!(import(stock, ZVCS, &format!("z-{tag}"), &args, stream), want, "{tag}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
