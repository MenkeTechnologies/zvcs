//! Two copies of one set of repositories, one driven by stock git and one by
//! zvcs, for the transport commands: every step runs on both and has to agree.
//!
//! Each file includes this next to `stock_git.rs`:
//!
//! ```ignore
//! #[path = "support/stock_git.rs"]
//! mod stock_git;
//! #[path = "support/transport_pair.rs"]
//! mod transport_pair;
//! ```

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

pub struct Pair {
    root: PathBuf,
    stock: &'static str,
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Exit code, stdout and stderr, with the side's directory spelled `ROOT`.
#[derive(Debug, PartialEq, Eq)]
pub struct Ran {
    pub code: i32,
    pub out: String,
    pub err: String,
}

#[allow(dead_code)]
impl Pair {
    /// `None` without a stock git that has the behaviour under test.
    pub fn new(name: &str) -> Option<Self> {
        let stock = crate::stock_git::stock_git_at_least((2, 56, 0))?;
        let root = std::env::temp_dir().join(format!("zvcs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for side in ["g", "z"] {
            std::fs::create_dir_all(root.join(side)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        Some(Pair { root, stock })
    }

    fn run(&self, bin: &str, side: &str, dir: &str, args: &[&str]) -> Ran {
        let base = self.root.join(side);
        let base_str = base.to_str().unwrap();
        let args: Vec<String> = args.iter().map(|a| a.replace("ROOT", base_str)).collect();
        let out = Command::new(bin)
            .args(&args)
            .current_dir(base.join(dir))
            .stdin(Stdio::null())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_NO_LAZY_FETCH")
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_0", "false")
            .env("GIT_CONFIG_KEY_1", "init.defaultBranch")
            .env("GIT_CONFIG_VALUE_1", "main")
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace(base_str, "ROOT");
        Ran {
            code: out.status.code().unwrap_or(-1),
            out: text(&out.stdout),
            err: text(&out.stderr),
        }
    }

    /// The directory of one side, `g` or `z`.
    pub fn side(&self, side: &str) -> PathBuf {
        self.root.join(side)
    }

    /// Build the fixture: stock git runs `args` in `dir` on both sides.
    pub fn setup(&self, dir: &str, args: &[&str]) {
        for side in ["g", "z"] {
            let ran = self.run(self.stock, side, dir, args);
            assert_eq!(ran.code, 0, "{args:?}: {}", ran.err);
        }
    }

    /// Write `content` to `path` on both sides.
    pub fn write(&self, path: &str, content: &str) {
        for side in ["g", "z"] {
            std::fs::write(self.root.join(side).join(path), content).unwrap();
        }
    }

    /// Create the directory `path` on both sides.
    pub fn make_dir(&self, path: &str) {
        for side in ["g", "z"] {
            std::fs::create_dir_all(self.root.join(side).join(path)).unwrap();
        }
    }

    /// Make `path` a symbolic link to the git of each side.
    #[cfg(unix)]
    pub fn link_git(&self, path: &str) {
        for (side, bin) in [("g", self.stock), ("z", ZVCS)] {
            std::os::unix::fs::symlink(bin, self.root.join(side).join(path)).unwrap();
        }
    }

    /// Commit `file` with `content` on both sides.
    pub fn commit(&self, dir: &str, file: &str, content: &str) {
        self.write(&format!("{dir}/{file}"), content);
        self.setup(dir, &["add", file]);
        self.setup(dir, &["commit", "-q", "-m", content.trim()]);
    }

    /// Run `args` in `dir` with stock git on one side and zvcs on the other, without comparing.
    pub fn both(&self, dir: &str, args: &[&str]) -> (Ran, Ran) {
        (self.run(self.stock, "g", dir, args), self.run(ZVCS, "z", dir, args))
    }

    /// Run `args` on both sides and require the same result, which is returned.
    pub fn same(&self, dir: &str, args: &[&str]) -> Ran {
        let (stock, zvcs) = self.both(dir, args);
        assert_eq!(zvcs, stock, "left is zvcs, right is stock: git {args:?}");
        stock
    }

    /// Like [`Pair::same`], but with the stderr lines sorted: a server and its client write to one
    /// terminal, and which of them comes first is a race in stock git as well.
    pub fn same_unordered(&self, dir: &str, args: &[&str]) -> Ran {
        let sorted = |mut ran: Ran| {
            let mut lines: Vec<&str> = ran.err.lines().collect();
            lines.sort_unstable();
            ran.err = lines.join("\n");
            ran
        };
        let (stock, zvcs) = self.both(dir, args);
        let (stock, zvcs) = (sorted(stock), sorted(zvcs));
        assert_eq!(zvcs, stock, "left is zvcs, right is stock: git {args:?}");
        stock
    }

    /// What stock git says about the repository `dir` on each side: its refs, and every object in it.
    pub fn same_repository(&self, dir: &str) {
        for args in [
            &["for-each-ref"][..],
            &["cat-file", "--batch-all-objects", "--batch-check"][..],
        ] {
            let (stock, zvcs) = (self.run(self.stock, "g", dir, args), self.run(self.stock, "z", dir, args));
            assert_eq!(zvcs, stock, "left is zvcs, right is stock: {args:?} in {dir}");
        }
    }

    /// The file `path` on the stock and the zvcs side, `None` where it does not exist.
    pub fn files(&self, path: &str) -> [Option<String>; 2] {
        ["g", "z"].map(|side| std::fs::read_to_string(self.root.join(side).join(path)).ok())
    }

    /// Whether `path` exists on the stock and the zvcs side.
    pub fn exists(&self, path: &str) -> [bool; 2] {
        ["g", "z"].map(|side| self.root.join(side).join(path).exists())
    }

    /// How many packs the object directory `dir` holds on the stock and the zvcs side.
    pub fn packs(&self, dir: &str) -> [usize; 2] {
        ["g", "z"].map(|side| {
            std::fs::read_dir(self.root.join(side).join(dir).join("pack"))
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter(|e| Path::new(&e.file_name()).extension().is_some_and(|x| x == "pack"))
                        .count()
                })
                .unwrap_or(0)
        })
    }
}
