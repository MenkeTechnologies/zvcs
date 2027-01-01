//! What `git apply` writes: submodule entries, additions merged with `--3way` and recorded by rerere,
//! SHA-256 binary patches, and paths it cannot create (apply.c:3590-3800, :4456-4872).
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

#[test]
fn submodule_patches_add_change_and_remove_the_entry() {
    let out = same_as_stock(
        "apply-gitlink",
        "echo 1 >a; git add a; git commit -qm c
i=1234567890123456789012345678901234567890; j=2234567890123456789012345678901234567890
add=\"diff --git a/sm b/sm\\nnew file mode 160000\\nindex 0000000..1234567\\n--- /dev/null\\n+++ b/sm\\n@@ -0,0 +1 @@\\n+Subproject commit $i\\n\"
mod=\"diff --git a/sm b/sm\\nindex 1234567..2234567 160000\\n--- a/sm\\n+++ b/sm\\n@@ -1 +1 @@\\n-Subproject commit $i\\n+Subproject commit $j\\n\"
for o in --index --cached '' --3way; do echo \"[$o]\"
printf \"$add\" | git apply $o; echo $?; git ls-files -s sm; ls
printf \"$mod\" | git apply $o; echo $?; git ls-files -s sm
printf \"$mod\" | git apply -R $o; echo $?; git ls-files -s sm
printf \"$add\" | git apply -R $o; echo $?; git ls-files -s sm; ls
git reset -q --hard; git clean -ffdqx; done
printf \"$mod\" | git apply --build-fake-ancestor=fa; echo $?; GIT_INDEX_FILE=fa git ls-files -s",
    );
    assert!(out.contains("160000 2234567890123456789012345678901234567890 0\tsm") || out.contains("0\\tsm"), "{out}");
}

#[test]
fn a_file_added_on_both_sides_is_merged_and_recorded() {
    let out = same_as_stock(
        "apply-threeway",
        "git config rerere.enabled true; echo x >n; git add n; git commit -qm n
p() { printf \"diff --git a/n b/n\\nnew file mode 100644\\n--- /dev/null\\n+++ b/n\\n@@ -0,0 +1 @@\\n+$1\\n\"; }
for v in '' --ours --theirs --union --cached; do for b in x y; do echo \"[$v $b]\"; echo \"[$v $b]\" >&2
p $b | git apply --3way $v; echo $?; cat n; git ls-files -s n; git reset -q --hard; git rerere clear; done; done
p y | git apply --3way; ls .git/rr-cache | wc -l | tr -d ' '; echo m >n; p y | git apply --3way; echo $?",
    );
    assert!(out.contains("U n\n"), "{out}");
}

#[test]
fn a_binary_patch_applies_in_a_sha256_repository() {
    same_as_stock(
        "apply-sha256",
        "git init -q --object-format=sha256 s; cd s; printf 'a\\0b' >bin; git add bin; git commit -qm b; printf 'a\\0c' >bin
         git diff --binary >../p; git checkout -q bin; git apply ../p; echo $?; git status --porcelain; git apply -R ../p; echo $?
         git apply --index ../p; echo $?; git status --porcelain",
    );
}

#[test]
fn a_file_in_the_way_of_a_directory_is_refused() {
    same_as_stock(
        "apply-clash",
        "echo 1 >a; git add a; git commit -qm c; mkdir zd; echo f >zd/f
         for o in '' --index --cached; do for n in a/x zd; do printf \"diff --git a/$n b/$n\\nnew file mode 100644\\n\" | git apply $o; echo $?; done; done
         mkdir a.rej; printf 'diff --git a/a b/a\\n--- a/a\\n+++ b/a\\n@@ -1 +1 @@\\n-no\\n+x\\n' | git apply --reject; echo $?; git status --porcelain",
    );
}
