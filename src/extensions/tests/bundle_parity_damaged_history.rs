//! `bundle create`, which runs `pack-objects --revs`, over a history with an object missing.
//!
//! git refuses (revision.c:1194-1205, :4381-4384, list-objects.c:173-189) and leaves no bundle.
//! zvcs wrote one without the missing history and exited 0. An operand that cannot be read is a
//! `bad object`, not an ambiguous argument (revision.c:`get_reference()`).

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

/// Six commits on `main` with the object `spec` names taken away.
fn damaged(name: &str, spec: &str) -> Option<(Pair, String)> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    p.make_dir("src/d");
    for n in 1..=6 {
        p.commit("src", "d/f", &format!("line {n}\n"));
        p.setup("src", &["tag", &format!("c{n}")]);
    }
    let id = p.same("src", &["rev-parse", spec]).out.trim().to_string();
    let rm = format!("alias.damage=!rm -f .git/objects/{}/{}", &id[..2], &id[2..]);
    p.setup("src", &["-c", &rm, "damage"]);
    Some((p, id))
}

fn refused(name: &str, spec: &str, operands: &[&[&str]]) {
    let Some((p, _)) = damaged(name, spec) else { return };
    for revs in operands {
        let args: Vec<&str> = ["bundle", "create", "-q", "../out.bundle"].iter().chain(*revs).copied().collect();
        let ran = p.same("src", &args);
        assert_ne!(ran.code, 0, "{revs:?}");
        assert_eq!(p.exists("out.bundle"), [false, false], "{revs:?}");
    }
}

#[test]
fn a_missing_parent_ends_the_bundle() {
    refused("bundle-no-parent", "c3", &[&["main"], &["--all"], &["main", "^c1"], &["c1..main"], &["c4"]]);
}

#[test]
fn a_missing_tree_ends_the_bundle() {
    refused("bundle-no-tree", "c3^{tree}", &[&["main"], &["--all"], &["main", "^c1"], &["c3"]]);
}

#[test]
fn a_missing_blob_ends_the_bundle() {
    refused("bundle-no-blob", "c3:d/f", &[&["main"], &["main", "^c1"]]);
}

#[test]
fn an_operand_that_cannot_be_read_is_a_bad_object() {
    let Some((p, id)) = damaged("bundle-bad-operand", "c3") else { return };
    for revs in [vec!["c3"], vec![id.as_str()], vec!["main", "^c3"], vec!["c3..main"]] {
        let args: Vec<&str> = ["bundle", "create", "-q", "../out.bundle"].into_iter().chain(revs).collect();
        assert_ne!(p.same("src", &args).code, 0);
        assert_eq!(p.exists("out.bundle"), [false, false]);
    }
}

/// What lies behind the excluded side is not needed.
#[test]
fn a_bundle_of_what_is_there_is_still_written() {
    let Some((p, _)) = damaged("bundle-past-damage", "c2") else { return };
    assert_eq!(p.same("src", &["bundle", "create", "-q", "../out.bundle", "main", "^c4"]).code, 0);
    assert_eq!(p.exists("out.bundle"), [true, true]);
    p.same("src", &["bundle", "list-heads", "../out.bundle"]);
}
