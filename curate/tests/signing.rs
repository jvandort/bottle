//! Commits curate rebuilds are signed when `commit.gpgSign` says so.
//!
//! `git commit` reads that setting and `git commit-tree` does not, so without this every commit
//! a fixup or a copy rebuilt came out unsigned.

mod harness;

use harness::{Case, Repo};
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// Stands in for gpg, with what git needs back to call a commit signed.
const FAKE_GPG: &str = r#"#!/bin/sh
cat >/dev/null
echo "[GNUPG:] SIG_CREATED " >&2
printf -- '-----BEGIN PGP SIGNATURE-----\nfake\n-----END PGP SIGNATURE-----\n'
"#;

/// Signing that works without a key, for curate to be asked to do.
fn fake_gpg(t: &Case) {
    let gpg = t.tmp().join("fake-gpg");
    fs::write(&gpg, FAKE_GPG).unwrap();
    fs::set_permissions(&gpg, fs::Permissions::from_mode(0o755)).unwrap();
    t.repo
        .git(&["config", "gpg.program", gpg.to_str().unwrap()]);
    t.repo.git(&["config", "user.signingkey", "test"]);
}

fn signed(repo: &Repo, rev: &str) -> bool {
    repo.git(&["cat-file", "commit", rev]).contains("gpgsig ")
}

mod signing {
    use super::harness::Case;
    use super::{fake_gpg, signed};

    fn set_up() -> Case {
        let t = Case::new();
        fake_gpg(&t);
        t.repo.write("a.txt", "a\n");
        let base = t.repo.commit_all("base");
        t.repo.write("a.txt", "A\n");
        t.repo.write("b.txt", "B\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "b.txt"]);
        t.repo
            .git(&["commit", "-q", "--no-gpg-sign", "-m", "Add b"]);
        t.repo.git(&["add", "a.txt"]); // to fold into "Add b"
        t
    }

    #[test]
    fn a_rebuilt_clean_commit_is_signed_when_commits_are() {
        let t = set_up();
        t.repo.git(&["config", "commit.gpgsign", "true"]);
        let result = t.repo.curate(&["fixup", "curate/wip"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(signed(&t.repo, "curate/wip"));
    }

    #[test]
    fn and_not_when_they_are_not() {
        let t = set_up();
        let result = t.repo.curate(&["fixup", "curate/wip"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!signed(&t.repo, "curate/wip"));
    }

    /// It is recorded on every `git add`, which would be a passphrase prompt each time.
    #[test]
    fn the_approved_set_is_bookkeeping_and_never_signed() {
        let t = set_up();
        t.repo.git(&["config", "commit.gpgsign", "true"]);
        t.repo.write("a.txt", "AA\n");
        t.repo.git(&["add", "a.txt"]);
        assert!(!signed(&t.repo, "refs/curate/curate%2Fwip"));
    }

    #[test]
    fn a_fold_below_the_tip_signs_it_and_what_is_replayed_onto_it() {
        let t = set_up();
        t.repo.git(&["config", "commit.gpgsign", "true"]);
        let tip = t.repo.git(&["rev-parse", "curate/wip"]);
        let tree = t.repo.tree_of(&tip);
        let later = t.repo.git(&[
            "commit-tree",
            &tree,
            "-p",
            &tip,
            "--no-gpg-sign",
            "-m",
            "later",
        ]);
        t.repo.git(&["update-ref", "refs/heads/curate/wip", &later]);
        let result = t.repo.curate(&["fixup", &tip]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(t.repo.log("curate/wip"), ["later", "Add b", "base"]);
        assert!(signed(&t.repo, "curate/wip~1"), "the fold");
        assert!(signed(&t.repo, "curate/wip"), "the replay");
    }
}

/// The same, when the fold and the replay each stop on a conflict.
mod signed_conflicts {
    use super::harness::Case;
    use super::{fake_gpg, signed};
    use std::fs;

    #[test]
    fn both_resolutions_are_signed() {
        let t = Case::new();
        fake_gpg(&t);
        t.repo.write("f.txt", "one\n");
        let base = t.repo.commit_all("base");
        t.repo.write("f.txt", "four\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.stage_hunk("f.txt", "four\n", "two\n");
        t.repo.git(&["commit", "-q", "--no-gpg-sign", "-m", "A"]);
        t.repo.stage_hunk("f.txt", "four\n", "three\n");
        t.repo.git(&["commit", "-q", "--no-gpg-sign", "-m", "B"]);
        t.repo.git(&["add", "f.txt"]);
        t.repo.git(&["config", "commit.gpgsign", "true"]);
        t.repo.curate(&["fixup", "curate/wip~1"]);
        // The fold, then the replay.
        for code in [2, 0] {
            t.repo.curate(&["resolve"]);
            fs::write(t.repo.stage_file("f.txt"), "by hand\n").unwrap();
            assert_eq!(t.repo.curate(&["fixup", "--continue"]).code, code);
        }
        assert_eq!(t.repo.log("curate/wip"), ["B", "A", "base"]);
        assert!(signed(&t.repo, "curate/wip~1"), "the fold");
        assert!(signed(&t.repo, "curate/wip"), "the replay");
    }
}
