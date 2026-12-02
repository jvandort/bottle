//! Copying a review onto a branch an agent rebased into.

mod harness;

use harness::{Case, Repo};
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// Stands in for gpg, with what git needs back to call a commit signed.
const FAKE_GPG: &str = "#!/bin/sh
cat >/dev/null
echo \"[GNUPG:] SIG_CREATED \" >&2
printf -- '-----BEGIN PGP SIGNATURE-----\\nfake\\n-----END PGP SIGNATURE-----\\n'
";

/// Signing that works without a key, for curate to be asked to do.
fn fake_gpg(repo: &Repo) {
    let gpg = repo.path.parent().unwrap().join("fake-gpg");
    fs::write(&gpg, FAKE_GPG).unwrap();
    fs::set_permissions(&gpg, fs::Permissions::from_mode(0o755)).unwrap();
    repo.git(&["config", "gpg.program", gpg.to_str().unwrap()]);
    repo.git(&["config", "user.signingkey", "test"]);
}

fn signed(repo: &Repo, rev: &str) -> bool {
    repo.git(&["cat-file", "commit", rev]).contains("gpgsig ")
}

/// A review of feature-1, part committed to the clean line, part approved.
struct Copying {
    t: Case,
    base: String,
    old: String,
}

impl Copying {
    fn set_up() -> Copying {
        let t = Case::new();
        t.repo.write("a.txt", "a1\na2\na3\n");
        t.repo.write("g.txt", "g\n");
        let base = t.repo.commit_all("base");
        t.repo.git(&["branch", "main"]);
        let mut c = Copying {
            t,
            base,
            old: String::new(),
        };
        c.branch(
            "feature-1",
            &c.base.clone(),
            &[("a.txt", "A1\na2\na3\n"), ("b.txt", "B\n")],
        );
        c.t.start(&c.base);
        c.t.repo.curate(&["read"]);
        c.t.repo.git(&["add", "a.txt"]);
        c.t.repo.git(&["commit", "-q", "-m", "Change a"]);
        c.t.repo.git(&["add", "b.txt"]); // approved, not committed
        c.t.repo.curate(&["write"]);
        c.old = c.refs();
        c
    }

    fn branch(&self, name: &str, start: &str, files: &[(&str, &str)]) -> String {
        self.t.repo.git(&["switch", "-q", "-c", name, start]);
        for (path, text) in files {
            self.t.repo.write(path, text);
        }
        self.t.repo.commit_all(&format!("work on {name}"))
    }

    /// Move main on, as someone else would.
    fn upstream(&self, files: &[(&str, &str)]) -> String {
        self.t.repo.git(&["switch", "-q", "main"]);
        for (path, text) in files {
            self.t.repo.write(path, text);
        }
        self.t.repo.commit_all("upstream")
    }

    fn refs(&self) -> String {
        self.t
            .repo
            .git(&["for-each-ref", "refs/heads/curate", "refs/curate"])
    }

    fn old_refs(&self) -> String {
        feature_1(&self.refs())
    }

    fn copy(&self, args: &[&str]) -> String {
        let mut all = vec!["start", "--copy", "feature-1"];
        all.extend_from_slice(args);
        let result = self.t.repo.curate(&all);
        assert_eq!(result.code, 0, "{}", result.stderr);
        result.stdout
    }

    fn reviewing(&self) -> Vec<String> {
        self.t.repo.curate(&["read"]);
        self.t.repo.short_status()
    }
}

/// The lines of `refs` about feature-1.
fn feature_1(refs: &str) -> String {
    refs.lines()
        .filter(|line| line.contains("feature-1"))
        .collect::<Vec<_>>()
        .join("\n")
}

mod same_base {
    use super::*;

    fn set_up() -> Copying {
        let c = Copying::set_up();
        c.branch(
            "feature-2",
            &c.base,
            &[
                ("a.txt", "A1\na2\na3\n"),
                ("b.txt", "B\n"),
                ("c.txt", "C\n"),
            ],
        );
        c
    }

    #[test]
    fn the_clean_line_and_the_approvals_come_across() {
        let c = set_up();
        c.copy(&[]);
        assert_eq!(
            c.t.repo.git(&["rev-parse", "curate/feature-2"]),
            c.t.repo.git(&["rev-parse", "curate/feature-1"])
        );
        assert_eq!(c.reviewing(), ["A  b.txt", "?? c.txt"]);
    }

    /// The index files are a cache. A copy's approvals must survive losing them.
    #[test]
    fn the_approvals_it_carried_are_recorded_not_only_cached() {
        let c = set_up();
        c.copy(&[]);
        remove_caches(&c.t.repo.path.join(".git/curate"));
        assert_eq!(c.reviewing(), ["A  b.txt", "?? c.txt"]);
    }

    fn remove_caches(dir: &std::path::Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                remove_caches(&entry.path());
            } else if entry.file_name().to_string_lossy().starts_with("index.") {
                fs::remove_file(entry.path()).unwrap();
            }
        }
    }

    #[test]
    fn the_old_review_is_untouched() {
        let c = set_up();
        c.copy(&[]);
        c.reviewing();
        c.t.repo.git(&["add", "c.txt"]);
        c.t.repo.git(&["commit", "-q", "-m", "Add c"]);
        assert_eq!(c.old_refs(), feature_1(&c.old));
        assert!(c.t.repo.curate(&["list"]).stdout.contains("feature-1"));
    }

    #[test]
    fn it_says_how_to_undo_it_and_when_the_old_one_ends() {
        let c = set_up();
        let out = c.copy(&[]);
        assert!(
            out.contains("curate drop feature-2` undoes the copy"),
            "{out}"
        );
        assert!(
            out.contains("'feature-1' is untouched, and ends when this one is integrated"),
            "{out}"
        );
    }

    /// Every commit on it is still on the old one, so nothing is lost.
    #[test]
    fn dropping_the_copy_deletes_its_clean_line_and_nothing_else() {
        let c = set_up();
        c.copy(&[]);
        let result = c.t.repo.curate(&["drop", "feature-2"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(c.t.repo.git(&["branch", "--list", "curate/feature-2"]), "");
        assert_eq!(c.refs(), c.old);
    }

    #[test]
    fn review_copy_begins_it_and_switches_in() {
        let c = set_up();
        let result = c.t.repo.curate(&["read", "--copy", "feature-1"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(c.t.repo.status_fields()["mode"], "read");
        assert_eq!(c.t.repo.short_status(), ["A  b.txt", "?? c.txt"]);
    }

    #[test]
    fn review_copy_refuses_where_there_is_already_a_review() {
        let c = set_up();
        c.copy(&[]);
        let result = c.t.repo.curate(&["read", "--copy", "feature-1"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("already has one"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn a_review_that_does_not_exist_is_refused() {
        let c = set_up();
        let result = c.t.repo.curate(&["start", "--copy", "nonsense"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("no review of nonsense"),
            "{}",
            result.stderr
        );
        assert_eq!(c.t.repo.git(&["branch", "--list", "curate/feature-2"]), "");
    }

    #[test]
    fn a_review_whose_clean_line_is_gone_is_refused() {
        let c = set_up();
        c.t.repo.git(&["branch", "-D", "curate/feature-1"]);
        let result = c.t.repo.curate(&["start", "--copy", "feature-1"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("'curate/feature-1' does not exist"),
            "{}",
            result.stderr
        );
    }

    /// Half a fixup is not a review anyone meant to copy.
    #[test]
    fn a_paused_fixup_is_finished_first() {
        let c = set_up();
        let session =
            c.t.repo
                .path
                .join(".git/curate/sessions/curate%2Ffeature-1");
        fs::create_dir(session.join("fixup")).unwrap();
        let result = c.t.repo.curate(&["start", "--copy", "feature-1"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("fixup"), "{}", result.stderr);
    }
}

mod new_base {
    use super::*;

    const WORK: &[(&str, &str)] = &[("a.txt", "A1\na2\na3\n"), ("b.txt", "B\n")];

    #[test]
    fn off_a_terminal_a_new_base_is_refused_rather_than_guessed() {
        let c = Copying::set_up();
        let new = c.upstream(&[("g.txt", "G\n")]);
        c.branch("feature-2", &new, WORK);
        let result = c.t.repo.curate(&["start", "--copy", "feature-1"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains(&new[..8]), "{}", result.stderr);
        assert!(result.stderr.contains("--from"), "{}", result.stderr);
    }

    #[test]
    fn the_clean_line_is_replayed_and_upstream_is_not_to_review() {
        let c = Copying::set_up();
        let new = c.upstream(&[("g.txt", "G\n")]);
        c.branch("feature-2", &new, WORK);
        let out = c.copy(&["--from", "main"]);
        assert!(out.contains("1 clean commit(s) replayed"), "{out}");
        assert_eq!(
            c.t.repo.log("curate/feature-2"),
            ["Change a", "upstream", "base"]
        );
        assert_eq!(c.reviewing(), ["A  b.txt"]);
        assert_eq!(c.old_refs(), feature_1(&c.old));
    }

    #[test]
    fn a_replayed_clean_commit_is_signed_when_commits_are() {
        let c = Copying::set_up();
        fake_gpg(&c.t.repo);
        c.t.repo.git(&["config", "commit.gpgsign", "true"]);
        let new = c.upstream(&[("g.txt", "G\n")]);
        c.branch("feature-2", &new, WORK);
        c.copy(&["--from", "main"]);
        assert!(signed(&c.t.repo, "curate/feature-2"));
    }

    #[test]
    fn a_clean_commit_upstream_already_made_is_dropped() {
        let c = Copying::set_up();
        let new = c.upstream(&[("a.txt", "A1\na2\na3\n")]);
        c.branch("feature-2", &new, &[("b.txt", "B\n")]);
        let out = c.copy(&["--from", "main"]);
        assert!(out.contains("already in the new base: Change a"), "{out}");
        assert_eq!(c.t.repo.git(&["rev-parse", "curate/feature-2"]), new);
        assert_eq!(c.reviewing(), ["A  b.txt"]);
    }

    /// Its change was approved, but not of what the agent made of it.
    #[test]
    fn a_clean_commit_that_conflicts_ends_the_replay_without_stopping() {
        let c = Copying::set_up();
        let new = c.upstream(&[("a.txt", "X1\na2\na3\n")]);
        c.branch("feature-2", &new, WORK);
        let out = c.copy(&["--from", "main"]);
        assert!(out.contains("were not replayed"), "{out}");
        assert!(out.contains("Change a"), "{out}");
        assert!(out.contains("a.txt"), "{out}"); // and so unreviewed
        assert_eq!(c.t.repo.git(&["rev-parse", "curate/feature-2"]), new);
        assert_eq!(c.reviewing(), [" M a.txt", "A  b.txt"]);
    }

    #[test]
    fn an_approval_that_conflicts_is_unreviewed_again() {
        let c = Copying::set_up();
        let new = c.upstream(&[("b.txt", "upstream's b\n")]);
        c.branch("feature-2", &new, WORK);
        let out = c.copy(&["--from", "main"]);
        assert!(out.contains("now unreviewed again"), "{out}");
        assert_eq!(c.reviewing(), [" M b.txt"]);
    }

    /// Nothing on the new clean line to fall back on. The file is simply not approved, rather
    /// than approved as merge-tree left it.
    #[test]
    fn an_approval_of_a_file_upstream_deleted_is_unreviewed_again() {
        let c = Copying::set_up();
        let r = &c.t.repo;
        r.git(&["switch", "-q", "feature-1"]);
        r.write("g.txt", "g, changed\n");
        r.commit_all("change g");
        r.curate(&["read"]);
        r.git(&["add", "g.txt"]);
        r.curate(&["write"]);
        r.git(&["switch", "-q", "main"]);
        r.git(&["rm", "-q", "g.txt"]);
        r.git(&["commit", "-q", "-m", "drop g"]);
        c.branch(
            "feature-2",
            "main",
            &[
                ("a.txt", "A1\na2\na3\n"),
                ("b.txt", "B\n"),
                ("g.txt", "g, changed\n"),
            ],
        );
        let out = c.copy(&["--from", "main"]);
        assert!(out.contains("now unreviewed again"), "{out}");
        assert!(c.reviewing().contains(&"?? g.txt".to_string()));
    }

    #[test]
    fn a_clean_line_with_a_merge_on_it_is_not_replayed() {
        let c = Copying::set_up();
        let r = &c.t.repo;
        let tip = r.git(&["rev-parse", "curate/feature-1"]);
        let merge = r.git(&[
            "commit-tree",
            &r.tree_of(&tip),
            "-p",
            &tip,
            "-p",
            &c.base,
            "-m",
            "a merge",
        ]);
        r.git(&["update-ref", "refs/heads/curate/feature-1", &merge]);
        c.upstream(&[("g.txt", "G\n")]);
        c.branch("feature-2", "main", WORK);
        let result = r.curate(&["start", "--copy", "feature-1", "--from", "main"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("has a merge on it"),
            "{}",
            result.stderr
        );
        assert_eq!(r.git(&["branch", "--list", "curate/feature-2"]), "");
    }

    /// Your main has not moved. The agent rebased onto origin/main.
    #[test]
    fn the_guess_follows_the_old_bases_branch_to_its_upstream() {
        let c = Copying::set_up();
        let r = &c.t.repo;
        r.git(&["switch", "-q", "--detach", "main"]);
        r.write("g.txt", "G\n");
        let new = r.commit_all("upstream");
        r.git(&["update-ref", "refs/remotes/origin/main", &new]);
        r.git(&["config", "branch.main.remote", "origin"]);
        r.git(&["config", "branch.main.merge", "refs/heads/main"]);
        c.branch("feature-2", &new, WORK);
        let result = r.curate(&["start", "--copy", "feature-1"]);
        assert!(
            result.stderr.contains(&format!("based on {}", &new[..8])),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn on_a_terminal_the_list_names_the_old_base() {
        let c = Copying::set_up();
        let new = c.upstream(&[("g.txt", "G\n")]);
        c.branch("feature-2", &new, WORK);
        let out =
            c.t.on_a_terminal(&["start", "--copy", "feature-1"], &["\r"]);
        assert!(out.contains("Copying the review of 'feature-1'"), "{out}");
        assert!(
            out.contains(&format!("old base  {}  (wip, main~1)", &c.base[..8])),
            "{out}"
        );
        assert!(out.contains("best guess"), "{out}");
        assert_eq!(
            c.t.repo.log("curate/feature-2"),
            ["Change a", "upstream", "base"]
        );
    }
}
