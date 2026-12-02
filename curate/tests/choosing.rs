//! `curate start` and `curate read` with nothing to go on: which branch?
//!
//! On a terminal they fetch, list every branch newest first with the one you are on as the
//! default, and only then ask where the clean line starts.

mod harness;

/// 2096, newer than anything committed today.
const LATER: &str = "@4000000000 +0000";

/// Whether `pattern` matches somewhere in `text`, as the Python's assertRegex did.
fn matches(text: &str, pattern: &str) -> bool {
    regex::Regex::new(pattern).unwrap().is_match(text)
}

/// wip checked out, with an older main, and a remote to fetch from.
mod choosing {
    use super::harness::Case;
    use super::{LATER, matches};
    use std::fs;

    fn set_up() -> (Case, String) {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["branch", "main", &base]);
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        let remote = t.repo.path.parent().unwrap().join("up.git");
        t.repo
            .git(&["init", "-q", "--bare", remote.to_str().unwrap()]);
        t.repo
            .git(&["remote", "add", "up", remote.to_str().unwrap()]);
        (t, base)
    }

    /// A branch whose tip is newer than wip's, so it is listed first.
    fn newer_branch(t: &Case, base: &str, name: &str, subject: &str) -> String {
        let tip = t.repo.git_env(
            &[
                "commit-tree",
                &t.repo.tree_of("wip"),
                "-p",
                base,
                "-m",
                subject,
            ],
            &[("GIT_COMMITTER_DATE", LATER)],
        );
        t.repo.git(&["branch", name, &tip]);
        tip
    }

    #[test]
    fn the_current_branch_is_the_default() {
        let (t, base) = set_up();
        newer_branch(&t, &base, "other", "elsewhere");
        let out = t.on_a_terminal(&["start"], &["\r", "\r"]);
        assert!(out.contains("Review which branch?"), "{out}");
        assert!(out.contains("current"), "{out}");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
        assert_eq!(t.repo.git(&["rev-parse", "curate/wip"]), base);
    }

    #[test]
    fn another_local_branch_is_switched_to_and_started() {
        let (t, base) = set_up();
        let tip = newer_branch(&t, &base, "other", "elsewhere");
        t.on_a_terminal(&["start"], &["g", "\r", "\r"]);
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/other");
        assert_eq!(t.repo.status_fields()["working"], "refs/heads/other");
        assert_eq!(t.repo.git(&["rev-parse", "other"]), tip);
    }

    #[test]
    fn review_asks_too_and_ends_up_reviewing_the_choice() {
        let (t, base) = set_up();
        newer_branch(&t, &base, "other", "elsewhere");
        t.on_a_terminal(&["read"], &["g", "\r", "\r"]);
        let fields = t.repo.status_fields();
        assert_eq!(
            (fields["mode"].as_str(), fields["working"].as_str()),
            ("read", "refs/heads/other")
        );
    }

    #[test]
    fn a_branch_only_on_the_remote_is_fetched_and_made_local() {
        let (t, base) = set_up();
        let tip = newer_branch(&t, &base, "pushed", "from somebody else");
        t.repo.git(&["push", "-q", "up", "pushed"]);
        t.repo.git(&["branch", "-D", "pushed"]);
        t.repo.git(&["update-ref", "-d", "refs/remotes/up/pushed"]); // not fetched yet
        let out = t.on_a_terminal(&["start"], &["g", "\r", "\r"]);
        assert!(out.contains("up/pushed"), "{out}");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/pushed");
        assert_eq!(t.repo.git(&["rev-parse", "pushed"]), tip);
        assert_eq!(
            t.repo
                .git(&["rev-parse", "--abbrev-ref", "pushed@{upstream}"]),
            "up/pushed"
        );
    }

    #[test]
    fn a_remote_branch_you_have_locally_is_listed_once() {
        let (t, _) = set_up();
        t.repo.git(&["push", "-q", "up", "wip"]);
        let out = t.on_a_terminal(&["start"], &["q"]);
        assert!(!out.contains("up/wip"), "{out}");
    }

    #[test]
    fn cancelling_the_base_leaves_you_where_you_were() {
        let (t, base) = set_up();
        newer_branch(&t, &base, "pushed", "from somebody else");
        t.repo.git(&["push", "-q", "up", "pushed"]);
        t.repo.git(&["branch", "-D", "pushed"]);
        let out = t.on_a_terminal(&["start"], &["g", "\r", "q"]);
        assert!(out.contains("cancelled"), "{out}");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
        assert_eq!(t.repo.git(&["branch", "--list", "pushed"]), "");
        assert!(!t.repo.path.join(".git/curate/sessions").exists());
    }

    #[test]
    fn a_branch_with_a_review_is_gone_back_to_rather_than_started() {
        let (t, base) = set_up();
        newer_branch(&t, &base, "other", "elsewhere");
        t.repo.git(&["switch", "-q", "other"]);
        t.start(&base);
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "wip"]);
        let out = t.on_a_terminal(&["read"], &["g", "\r"]); // other is newest
        assert!(out.contains("has a review"), "{out}");
        let fields = t.repo.status_fields();
        assert_eq!(
            (fields["mode"].as_str(), fields["working"].as_str()),
            ("read", "refs/heads/other")
        );
    }

    #[test]
    fn with_arguments_it_does_not_ask() {
        let (t, base) = set_up();
        newer_branch(&t, &base, "other", "elsewhere");
        let out = t.on_a_terminal(&["start", "--from", &base], &[]);
        assert!(!out.contains("Review which branch?"), "{out}");
        assert_eq!(t.repo.status_fields()["working"], "refs/heads/wip");
    }

    /// `up` and `up/x` both remotes, as `bottle` and `bottle/rebase` are. up/x/feature is
    /// up/x's feature, and git will not say so by itself.
    #[test]
    fn a_remote_named_inside_another_is_told_apart() {
        let (t, base) = set_up();
        let nested = t.repo.path.parent().unwrap().join("x.git");
        t.repo
            .git(&["init", "-q", "--bare", nested.to_str().unwrap()]);
        t.repo
            .git(&["remote", "add", "up/x", nested.to_str().unwrap()]);
        newer_branch(&t, &base, "feature", "theirs");
        t.repo.git(&["push", "-q", "up/x", "feature"]);
        t.repo.git(&["branch", "-D", "feature"]);
        t.on_a_terminal(&["start"], &["g", "\r", "\r"]);
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/feature");
        assert_eq!(
            t.repo
                .git(&["rev-parse", "--symbolic-full-name", "feature@{upstream}"]),
            "refs/remotes/up/x/feature"
        );
    }

    /// Two remotes' `genie/x`, one a branch here. The other's is still work to see, so it's
    /// listed, with the name it would be read as. The one here is its own remote's, listed
    /// once.
    #[test]
    fn another_branch_of_a_name_taken_here_is_listed_as_its_name_here() {
        let (t, base) = set_up();
        for remote in ["up/a", "up/b"] {
            t.repo.git(&["remote", "add", remote, "unused"]);
        }
        let tree = format!("{base}^{{tree}}");
        let mine = t
            .repo
            .git(&["commit-tree", &tree, "-p", &base, "-m", "a's"]);
        let theirs = t
            .repo
            .git(&["commit-tree", &tree, "-p", &base, "-m", "b's"]);
        t.repo
            .git(&["update-ref", "refs/remotes/up/a/genie/x", &mine]);
        t.repo
            .git(&["update-ref", "refs/remotes/up/b/genie/x", &theirs]);
        t.repo
            .git(&["branch", "-q", "--no-track", "genie/x", &mine]);
        t.repo.git(&["config", "branch.genie/x.remote", "up/a"]);
        t.repo
            .git(&["config", "branch.genie/x.merge", "refs/heads/genie/x"]);
        let out = t.on_a_terminal(&["start"], &["q"]);
        assert!(matches(&out, r"up/b/genie/x +as genie/x@up/b"), "{out}");
        assert!(!out.contains("up/a/genie/x"), "{out}");
    }

    /// 1,600 remote branches once cost 1,600 `git remote`s, half a minute before the list
    /// appeared.
    #[test]
    fn listing_asks_for_the_remotes_once_not_once_a_branch() {
        let (t, base) = set_up();
        for i in 0..30 {
            t.repo
                .git(&["update-ref", &format!("refs/remotes/up/b{i}"), &base]);
        }
        t.on_a_terminal_with(
            &["start"],
            &["\r", "\r"],
            "xterm-256color",
            &[("CURATE_SLOW", "0")],
        );
        let log = fs::read_to_string(t.repo.path.join(".git/curate/log")).unwrap();
        let asked = log
            .lines()
            .filter(|line| line.ends_with(" git remote"))
            .count();
        assert!(asked <= 2, "{log}");
    }

    #[test]
    fn each_tag_is_on_its_own_row() {
        let (t, base) = set_up();
        newer_branch(&t, &base, "other", "elsewhere");
        t.repo.git(&["switch", "-q", "other"]);
        t.start(&base);
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "wip"]);
        let out = t.on_a_terminal(&["start"], &["q"]);
        assert!(matches(&out, r"other +has a review"), "{out}");
        assert!(matches(&out, r"wip +current"), "{out}");
        assert!(!matches(&out, r"main +(current|has a review)"), "{out}");
    }
}
