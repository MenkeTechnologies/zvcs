//! `git fast-export` over commits that carry signatures or their own encoding,
//! signed tags in any armor format, and the option handling around them.
//!
//! * `handle_commit()` (builtin/fast-export.c:716-842) reads the `encoding` header
//!   after `committer` and the `gpgsig`/`gpgsig-sha256` headers after that.
//!   `--signed-commits=verbatim|warn-verbatim` writes each as a
//!   `gpgsig <hash> <format>` data block, `abort` dies once the idents are out,
//!   `--reencode=yes` converts the message to UTF-8 and drops the header, `no`
//!   keeps an `encoding` line, and `--anonymize` never consults the mode.
//! * `handle_tag()` (:944-974) finds the signature with `parse_signed_buffer()`,
//!   any format, in the message after `--anonymize` replaced it.
//! * `-C -C` diffs unmodified files too (tree-diff.c:517-533), so an untouched
//!   file is a copy source; `-n <n>` limits the walk; `--stdin` reads revisions;
//!   `--anonymize-map` keeps a token's last mapping; the two `--import-marks`
//!   forms refuse each other; the marks file is written whenever any mark was
//!   handed out (:1433-1434); `--tag-of-filtered-object=rewrite` moves a tag to
//!   the ancestor the path limit kept.
#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "support/stock_git.rs"]
mod stock_git;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

fn git(bin: &str, dir: &Path, args: &[&str], stdin: &[u8]) -> (i32, String, String) {
    let mut child = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code().unwrap_or(-1), text(&out.stdout), text(&out.stderr))
}

/// The fixture, written by stock `fast-import` into `dir`: commits adding `a`, then
/// `b` and `c` with the same content; an SSH-signed tag of the first and a plain tag
/// of the last; a PGP-signed commit; and an SSH-signed one whose Latin-1 message
/// declares `encoding ISO-8859-1`.
fn fixture(stock: &str, dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    assert_eq!(git(stock, dir, &["init", "-q", "-b", "main"], b"").0, 0);
    let id = "author A U Thor <author@example.com> 1700000000 +0000\n\
              committer C O Mitter <committer@example.com> 1700000000 +0000\n";
    let pgp = "-----BEGIN PGP SIGNATURE-----\n\nxyz\n-----END PGP SIGNATURE-----";
    let ssh = "-----BEGIN SSH SIGNATURE-----\nabc\n-----END SSH SIGNATURE-----";
    let tag = format!("note\n{ssh}\n");
    let mut stream = format!(
        "blob\nmark :1\ndata 2\n1\n\n\
         commit refs/heads/main\nmark :2\n{id}data 4\none\nM 100644 :1 a\n\n\
         commit refs/heads/main\nmark :3\n{id}data 4\ntwo\nM 100644 :1 b\n\n\
         commit refs/heads/signed\nmark :4\n{id}gpgsig sha1 openpgp\ndata {}\n{pgp}\ndata 7\nsigned\nfrom :3\n\n\
         tag vs\nfrom :2\ntagger C O Mitter <committer@example.com> 1700000000 +0000\ndata {}\n{tag}\n\
         commit refs/heads/main\nmark :6\n{id}data 6\nthree\nfrom :3\nM 100644 :1 c\n\n\
         tag vt\nfrom :6\ntagger C O Mitter <committer@example.com> 1700000000 +0000\ndata 3\nvt\n\n\
         commit refs/heads/enc\nmark :5\n{id}gpgsig sha1 ssh\ndata {}\n{ssh}\nencoding ISO-8859-1\ndata 8\n",
        pgp.len(),
        tag.len(),
        ssh.len(),
    )
    .into_bytes();
    stream.extend_from_slice(b"m\xe9ssage\nfrom :4\n");
    let imported = git(stock, dir, &["fast-import", "--quiet"], &stream);
    assert_eq!(imported.0, 0, "{imported:?}");
}

#[test]
fn signatures_encodings_copies_and_option_forms_match_stock() {
    let Some(stock) = stock_git::stock_git() else { return };
    let base = std::env::temp_dir().join(format!("zvcs-fe-signatures-{}", std::process::id()));
    let (s, z): (PathBuf, PathBuf) = (base.join("stock"), base.join("zvcs"));
    fixture(stock, &s);
    fixture(stock, &z);
    for args in [
        &["fast-export", "--signed-commits=verbatim", "--reencode=no", "enc"][..],
        &["fast-export", "--signed-commits=warn", "--reencode=yes", "enc"],
        &["fast-export", "--signed-commits=warn-strip", "--reencode=no", "enc"],
        &["fast-export", "--signed-commits=abort", "signed"],
        &["fast-export", "--anonymize", "enc"],
        &["fast-export", "vs"],
        &["fast-export", "--anonymize", "vs"],
        &["fast-export", "-C", "-C", "main~1..main"],
        &["fast-export", "-n", "1", "main"],
        &["fast-export", "-n"],
        &["fast-export", "--anonymize", "--anonymize-map=main:a", "--anonymize-map=main:b", "main"],
        &["fast-export", "--import-marks=m", "--import-marks-if-exists=m", "--use-done-feature", "main"],
        &["fast-export", "--mark-tags", "--export-marks=marks", "main^{tree}", "main:a"],
        &["fast-export", "--tag-of-filtered-object=rewrite", "--signed-tags=strip", "vs", "vt", "main", "--", "b"],
    ] {
        let want = git(stock, &s, args, b"");
        assert_eq!(git(ZVCS, &z, args, b""), want, "{args:?}");
        assert_eq!(std::fs::read(z.join("marks")).ok(), std::fs::read(s.join("marks")).ok(), "{args:?}");
    }
    let args = &["fast-export", "--stdin"];
    let revs = b"main\n--not\nmain~1\n\nignored\n";
    let want = git(stock, &s, args, revs);
    assert_eq!(want.0, 0, "{want:?}");
    assert_eq!(git(ZVCS, &z, args, revs), want);
    let _ = std::fs::remove_dir_all(&base);
}
