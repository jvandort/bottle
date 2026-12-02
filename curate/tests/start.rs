//! Starting a review, and undoing a start.

mod harness;

mod start {
    use super::harness::Case;

    #[test]
    fn creates_a_clean_line_at_the_base() {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        let fields = t.repo.status_fields();
        assert_eq!(fields["mode"], "write");
        assert_eq!(t.repo.git(&["rev-parse", &fields["clean"]]), base);
    }

    #[test]
    fn status_says_where_the_clean_line_starts() {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        assert_eq!(t.repo.status_fields()["base"], base);
        let out = t.repo.curate(&["status"]).stdout;
        let pattern = format!(r"(?m)^base: +{} .*base$", &base[..8]);
        let found = regex::Regex::new(&pattern).unwrap().is_match(&out);
        assert!(found, "{out}");
    }

    #[test]
    fn refuses_on_a_detached_head() {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["checkout", "-q", "--detach"]);
        let result = t.repo.curate(&["start", "--from", &base]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("HEAD is detached"),
            "{}",
            result.stderr
        );
    }

    /// Refs are paths. That branch rules out every curate/* clean line.
    #[test]
    fn refuses_when_a_branch_named_curate_exists() {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["branch", "curate", &base]);
        let result = t.repo.curate(&["start", "--from", &base]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("git branch -m curate"),
            "{}",
            result.stderr
        );
    }

    /// One rule, not one rule with an escape hatch nobody will remember.
    #[test]
    fn and_naming_the_clean_line_yourself_does_not_excuse_it() {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["branch", "curate", &base]);
        let result = t
            .repo
            .curate(&["start", "--from", &base, "--clean", "wip-clean"]);
        assert_eq!(result.code, 1);
        assert_eq!(t.repo.git(&["branch", "--list", "wip-clean"]), "");
    }

    #[test]
    fn refuses_to_start_twice() {
        let t = Case::new();
        let base = t.make_base();
        t.start(&base);
        assert_eq!(t.repo.curate(&["start", "--from", &base]).code, 1);
    }

    /// Not even from an upstream. What the review contains is not a guess.
    #[test]
    fn off_a_terminal_it_takes_from_rather_than_guessing() {
        let t = Case::new();
        t.make_base();
        t.repo.git(&["branch", "main"]);
        t.repo.git(&["branch", "--set-upstream-to", "main"]);
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        let result = t.repo.curate(&["start"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("curate start --from <base>"),
            "{}",
            result.stderr
        );
        assert_eq!(t.repo.git(&["branch", "--list", "curate/wip"]), "");
    }

    #[test]
    fn a_base_that_does_not_resolve_is_refused() {
        let t = Case::new();
        t.make_base();
        let result = t.repo.curate(&["start", "--from", "no-such-base"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("cannot resolve no-such-base"),
            "{}",
            result.stderr
        );
    }

    /// An unmerged live index cannot seed the review's. It is built without the stat cache
    /// instead.
    #[test]
    fn starts_in_the_middle_of_a_conflicted_merge() {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["switch", "-q", "-c", "other"]);
        t.repo.write("f.txt", "OTHER\ntwo\nthree\n");
        t.repo.commit_all("other");
        t.repo.git(&["switch", "-q", "wip"]);
        t.repo.write("f.txt", "WIP\ntwo\nthree\n");
        t.repo.commit_all("wip");
        t.repo.git_ran(&["merge", "-q", "other"]);
        assert!(t.repo.short_status().contains(&"UU f.txt".to_string()));
        t.start(&base);
        let index = t
            .repo
            .path
            .join(".git/curate/sessions/curate%2Fwip/index.review");
        assert_eq!(
            t.repo.index_tree(Some(index.to_str().unwrap())),
            t.repo.tree_of(&base)
        );
    }

    #[test]
    fn refuses_from_review_mode() {
        let t = Case::new();
        let base = t.make_base();
        t.start(&base);
        t.repo.curate(&["read"]);
        let result = t
            .repo
            .curate(&["start", "--from", &base, "--clean", "another"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("finish the current review first"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn a_clean_line_named_after_an_existing_branch_is_refused() {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["branch", "taken", &base]);
        let result = t
            .repo
            .curate(&["start", "--from", &base, "--clean", "taken"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("branch taken already exists"),
            "{}",
            result.stderr
        );
    }
}

/// The mistake you cannot see until read mode shows you the list.
///
/// By then `start` has made a branch, so undoing it has to be one command that leaves the
/// repository able to start again.
mod wrong_base {
    use super::harness::Case;

    struct Fixture {
        t: Case,
        base: String,
        wrong: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        let wrong = t.repo.commit_all("their work");
        Fixture { t, base, wrong }
    }

    impl Fixture {
        fn branch_exists(&self, name: &str) -> bool {
            let ran = self.t.repo.git_ran(&[
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{name}"),
            ]);
            !ran.stdout.trim().is_empty()
        }
    }

    /// At the moment the base is chosen, which is when undoing is free.
    #[test]
    fn start_says_how_to_undo_itself() {
        let f = set_up();
        let result = f.t.repo.curate(&["start", "--from", &f.wrong]);
        assert!(
            result.stdout.contains("curate drop wip"),
            "{}",
            result.stdout
        );
    }

    #[test]
    fn drop_deletes_a_clean_branch_nothing_was_approved_onto() {
        let f = set_up();
        f.t.start(&f.wrong);
        assert_eq!(f.t.repo.curate(&["drop", "wip"]).code, 0);
        assert!(!f.branch_exists("curate/wip"));
    }

    /// The whole point. Leaving the branch behind made start refuse.
    #[test]
    fn and_so_the_same_review_can_be_started_again() {
        let f = set_up();
        f.t.start(&f.wrong);
        f.t.repo.curate(&["drop", "wip"]);
        let result = f.t.repo.curate(&["start", "--from", &f.base]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["rev-parse", "curate/wip"]), f.base);
    }

    /// Once something is approved onto it, it is work, and work stays.
    #[test]
    fn drop_keeps_a_clean_branch_with_work_on_it() {
        let f = set_up();
        f.t.start(&f.base);
        f.t.repo.curate(&["read"]);
        f.t.repo.git(&["add", "f.txt"]);
        f.t.repo.git(&["commit", "-q", "-m", "Rename the thing"]);
        f.t.repo.curate(&["write"]);
        assert_eq!(f.t.repo.curate(&["drop", "wip"]).code, 0);
        assert!(f.branch_exists("curate/wip"), "approved work was deleted");
    }

    /// The approved set is a commit on top of the clean line, so it reaches every commit there.
    /// It goes with the review, so it cannot vouch for them.
    #[test]
    fn the_reviews_own_approvals_do_not_count_as_another_branch() {
        let f = set_up();
        f.t.start(&f.base);
        f.t.repo.curate(&["read"]);
        f.t.repo.git(&["add", "f.txt"]);
        f.t.repo.git(&["commit", "-q", "-m", "Rename the thing"]);
        f.t.repo.write("f.txt", "ONE\nTWO\nthree\n");
        f.t.repo.git(&["add", "f.txt"]); // approved, not committed
        f.t.repo.curate(&["write"]);
        f.t.repo.curate(&["drop", "wip"]);
        assert!(f.branch_exists("curate/wip"), "approved work was deleted");
    }

    /// Pushed, or copied into another review. Deleting it loses nothing.
    #[test]
    fn drop_deletes_a_clean_branch_whose_commits_another_branch_has() {
        let f = set_up();
        f.t.start(&f.base);
        f.t.repo.curate(&["read"]);
        f.t.repo.git(&["add", "f.txt"]);
        f.t.repo.git(&["commit", "-q", "-m", "Rename the thing"]);
        f.t.repo.curate(&["write"]);
        f.t.repo.git(&["branch", "elsewhere", "curate/wip"]);
        let result = f.t.repo.curate(&["drop", "wip"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!f.branch_exists("curate/wip"));
        assert!(
            result.stdout.contains("on another branch too"),
            "{}",
            result.stdout
        );
    }

    /// Realising the base is wrong happens in read mode, not out of it.
    #[test]
    fn dropping_the_review_you_are_in_leaves_review_mode_first() {
        let f = set_up();
        f.t.start(&f.wrong);
        f.t.repo.curate(&["read"]);
        let result = f.t.repo.curate(&["drop", "wip"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
        assert!(f.t.repo.short_status().is_empty(), "left in read mode");
        assert!(
            result
                .stdout
                .contains("left read mode; HEAD is 'wip' again"),
            "{}",
            result.stdout
        );
    }

    /// You are standing on it. Naming it again is busywork.
    #[test]
    fn drop_with_no_branch_drops_the_review_you_are_in() {
        let f = set_up();
        f.t.start(&f.wrong);
        f.t.repo.curate(&["read"]);
        let result = f.t.repo.curate(&["drop"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!f.branch_exists("curate/wip"));
        assert_eq!(f.t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
    }

    #[test]
    fn drop_leaves_a_clean_line_checked_out_elsewhere_and_its_review() {
        let f = set_up();
        f.t.start(&f.wrong);
        let other = f.t.repo.path.parent().unwrap().join("other");
        f.t.repo.git(&[
            "worktree",
            "add",
            "-q",
            other.to_str().unwrap(),
            "curate/wip",
        ]);
        let result = f.t.repo.curate(&["drop", "wip"]);
        assert_eq!(result.code, 1);
        assert!(f.branch_exists("curate/wip"));
        assert!(f.t.repo.curate(&["list"]).stdout.contains("wip"));
    }

    #[test]
    fn drop_says_so_when_the_clean_line_was_already_gone() {
        let f = set_up();
        f.t.start(&f.wrong);
        f.t.repo.git(&["branch", "-D", "curate/wip"]);
        let result = f.t.repo.curate(&["drop", "wip"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(
            result.stdout.contains("was already gone"),
            "{}",
            result.stdout
        );
        assert!(!result.stdout.contains("deleted"), "{}", result.stdout);
    }

    #[test]
    fn drop_with_no_branch_works_from_write_mode_too() {
        let f = set_up();
        f.t.start(&f.wrong);
        let result = f.t.repo.curate(&["drop"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!f.branch_exists("curate/wip"));
        assert_eq!(f.t.repo.status_fields()["mode"], "none");
    }

    /// HEAD moved behind curate's back still names the review to drop.
    #[test]
    fn drop_with_no_branch_follows_head_moved_by_git() {
        let f = set_up();
        f.t.start(&f.wrong);
        f.t.repo.curate(&["read"]);
        f.t.repo.curate(&["write"]);
        f.t.repo.git(&["switch", "-q", "curate/wip"]);
        let result = f.t.repo.curate(&["drop"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["branch", "--list", "curate/wip"]), "");
    }

    #[test]
    fn drop_with_no_branch_refuses_off_any_review() {
        let f = set_up();
        f.t.start(&f.wrong);
        f.t.repo.git(&["switch", "-q", "-c", "elsewhere"]);
        let result = f.t.repo.curate(&["drop"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("curate drop <branch>"),
            "{}",
            result.stderr
        );
        assert!(
            f.branch_exists("curate/wip"),
            "dropped a review HEAD is not in"
        );
    }
}
