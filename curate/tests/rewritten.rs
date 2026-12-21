//! A working line rewritten past its review's base, as an agent's rebase onto another branch
//! does: reading the review asks which base it has now, and everything else says so.

mod harness;

/// feature, from main, reviewed with main as its base, part of it approved. Then rebased onto
/// release, which main isn't in.
mod rewritten {
    use super::harness::Case;

    struct Fixture {
        t: Case,
        main: String,
        release: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        t.repo.write("a.txt", "a\n");
        let root = t.repo.commit_all("root");
        t.repo.git(&["switch", "-q", "-c", "release"]);
        t.repo.write("r.txt", "r\n");
        let release = t.repo.commit_all("release");
        t.repo.git(&["switch", "-q", "-c", "trunk", &root]);
        t.repo.write("m.txt", "m\n");
        let main = t.repo.commit_all("main");
        t.repo.git(&["switch", "-q", "-c", "feature"]);
        t.repo.write("b.txt", "B\n");
        t.repo.write("c.txt", "C\n");
        t.repo.commit_all("work on feature");
        t.start(&main);
        assert_eq!(t.repo.curate(&["read"]).code, 0);
        t.repo.git(&["add", "b.txt"]); // approved
        t.repo.curate(&["write"]);
        Fixture { t, main, release }
    }

    impl Fixture {
        fn approve_the_rest(&self) {
            self.t.repo.curate(&["read"]).ok();
            self.t.repo.git(&["add", "c.txt"]);
            self.t.repo.curate(&["write"]).ok();
        }

        fn rebase(&self) {
            self.t
                .repo
                .git(&["rebase", "-q", "--onto", "release", "trunk", "feature"]);
        }
    }

    // The guess is where the review's own commits went: under them, release.
    #[test]
    fn reading_it_asks_which_base_and_takes_the_answer() {
        let f = set_up();
        f.rebase();
        let out = f.t.on_a_terminal(&["read"], &["\r"]);
        assert!(
            out.contains("the review's base isn't in it any more"),
            "{out}"
        );
        assert!(out.contains("current base"), "{out}");
        assert!(
            out.contains("under the review's 1 commit(s), which were rebased onto it"),
            "{out}"
        );
        assert_eq!(f.t.repo.status_fields()["base"], f.release);
        assert_eq!(f.t.repo.status_fields()["mode"], "read");
        // What release has isn't unread, and what was approved still is.
        assert_eq!(f.t.repo.short_status(), ["A  b.txt", "?? c.txt"]);
    }

    #[test]
    fn so_does_reviewing_it_from_elsewhere() {
        let f = set_up();
        f.rebase();
        f.t.repo.git(&["switch", "-q", "trunk"]);
        let out = f.t.on_a_terminal(&["review", "feature"], &["\r"]);
        assert!(
            out.contains("the review's base isn't in it any more"),
            "{out}"
        );
        assert_eq!(f.t.repo.status_fields()["base"], f.release);
        assert_eq!(f.t.repo.short_status(), ["A  b.txt", "?? c.txt"]);
    }

    #[test]
    fn cancelling_leaves_you_where_you_were() {
        let f = set_up();
        f.rebase();
        let refs = ["for-each-ref", "refs/heads", "refs/curate"];
        let before = f.t.repo.git(&refs);
        f.t.on_a_terminal(&["read"], &["q"]);
        assert_eq!(f.t.repo.git(&refs), before);
        assert_eq!(f.t.repo.status_fields()["mode"], "write");
        assert_eq!(f.t.repo.status_fields()["base"], f.main);
    }

    #[test]
    fn off_a_terminal_it_says_so_and_reads() {
        let f = set_up();
        f.rebase();
        let ran = f.t.repo.curate(&["read"]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(
            ran.stderr.contains("isn't in it any more"),
            "{}",
            ran.stderr
        );
        assert!(ran.stderr.contains("curate update-base"), "{}", ran.stderr);
        assert_eq!(f.t.repo.status_fields()["mode"], "read");
        assert_eq!(f.t.repo.status_fields()["base"], f.main);
    }

    #[test]
    fn status_says_so() {
        let f = set_up();
        assert!(!f.t.repo.curate(&["status"]).ok().stdout.contains("WRONG"));
        f.rebase();
        let out = f.t.repo.curate(&["status"]).ok().stdout;
        assert!(out.contains("WRONG:   'feature' was rewritten"), "{out}");
        assert!(out.contains("`curate review feature`"), "{out}");
    }

    #[test]
    fn a_curate_git_that_rewrites_it_says_so() {
        let f = set_up();
        f.rebase();
        let rebased = f.t.repo.git(&["rev-parse", "feature"]);
        f.t.repo
            .git(&["update-ref", "refs/heads/feature", "HEAD@{1}"]);
        // As bottle brings an agent's force-push along: off a terminal, nothing asked.
        f.t.repo.curate(&["read"]).ok();
        let ran = f.t.repo.curate(&["git", "reset", "-q", "--keep", &rebased]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(
            ran.stderr.contains("isn't in it any more"),
            "{}",
            ran.stderr
        );
        assert_eq!(f.t.repo.status_fields()["mode"], "read");
    }

    #[test]
    fn a_line_that_still_has_its_base_is_asked_nothing() {
        let f = set_up();
        f.t.repo.write("d.txt", "D\n");
        f.t.repo.commit_all("more");
        let ran = f.t.repo.curate(&["read"]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert_eq!(ran.stderr, "");
    }

    #[test]
    fn commits_added_on_top_after_the_rebase_dont_hide_it() {
        let f = set_up();
        f.rebase();
        f.t.repo.write("d.txt", "D\n");
        f.t.repo.commit_all("more, after");
        f.t.on_a_terminal(&["read"], &["\r"]);
        assert_eq!(f.t.repo.status_fields()["base"], f.release);
    }

    #[test]
    fn integrating_it_off_a_terminal_is_refused() {
        let f = set_up();
        f.approve_the_rest();
        f.rebase();
        let refs = ["for-each-ref", "refs/heads", "refs/curate"];
        let before = f.t.repo.git(&refs);
        let ran = f.t.repo.curate(&["integrate", "--into", "shipped"]);
        assert_ne!(ran.code, 0);
        assert!(
            ran.stderr.contains("isn't in it any more"),
            "{}",
            ran.stderr
        );
        assert!(ran.stderr.contains("curate update-base"), "{}", ran.stderr);
        assert_eq!(f.t.repo.git(&refs), before);
    }

    #[test]
    fn integrating_it_asks_which_base_and_ships_from_there() {
        let f = set_up();
        f.approve_the_rest();
        f.rebase();
        let out =
            f.t.on_a_terminal(&["integrate", "--into", "shipped"], &["\r"]);
        assert!(
            out.contains("the review's base isn't in it any more"),
            "{out}"
        );
        assert!(out.contains("integrated 1 commit(s)"), "{out}");
        assert_eq!(f.t.repo.git(&["rev-parse", "shipped~1"]), f.release);
    }

    // What was approved was approved from the old base, and the new one doesn't change that.
    #[test]
    fn integrating_it_with_some_unreviewed_is_still_refused() {
        let f = set_up();
        f.rebase();
        let out =
            f.t.on_a_terminal(&["integrate", "--into", "shipped"], &["\r"]);
        assert!(out.contains("still unreviewed"), "{out}");
        assert!(out.contains("c.txt"), "{out}");
        assert_eq!(f.t.repo.status_fields()["base"], f.release);
        assert!(f.t.repo.git(&["branch", "--list", "shipped"]).is_empty());
    }

    #[test]
    fn integrating_it_cancelled_leaves_you_where_you_were() {
        let f = set_up();
        f.approve_the_rest();
        f.rebase();
        let refs = ["for-each-ref", "refs/heads", "refs/curate"];
        let before = f.t.repo.git(&refs);
        f.t.on_a_terminal(&["integrate", "--into", "shipped"], &["q"]);
        assert_eq!(f.t.repo.git(&refs), before);
        assert_eq!(f.t.repo.status_fields()["base"], f.main);
    }

    #[test]
    fn integrating_a_line_that_still_has_its_base_asks_nothing() {
        let f = set_up();
        f.approve_the_rest();
        let ran = f.t.repo.curate(&["integrate", "--into", "shipped"]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert_eq!(f.t.repo.git(&["rev-parse", "shipped~1"]), f.main);
    }

    // It would have everything the line has since read as undone, and the next read ask again.
    #[test]
    fn updating_the_base_to_one_the_line_doesnt_have_is_refused() {
        let f = set_up();
        let ran = f.t.repo.curate(&["update-base", "release"]);
        assert_ne!(ran.code, 0);
        assert!(
            ran.stderr.contains("doesn't have") && ran.stderr.contains("Rebase it onto that first"),
            "{}",
            ran.stderr
        );
        assert_eq!(f.t.repo.status_fields()["base"], f.main);
    }

    #[test]
    fn updating_the_base_to_the_one_it_was_rebased_onto_goes_through() {
        let f = set_up();
        f.rebase();
        let ran = f.t.repo.curate(&["update-base", "release"]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert_eq!(f.t.repo.status_fields()["base"], f.release);
    }

    // A squash makes the review's commits one diff no longer theirs, so the guess is what it was:
    // where the line left the old base's branch.
    #[test]
    fn a_squash_falls_back_to_the_old_guess() {
        let f = set_up();
        f.t.repo.write("e.txt", "E\n");
        f.t.repo.commit_all("second on feature");
        f.rebase();
        f.t.repo.git(&["reset", "-q", "--soft", "release"]);
        f.t.repo.git(&["commit", "-q", "-m", "squashed"]);
        let out = f.t.on_a_terminal(&["read"], &["\r"]);
        assert!(!out.contains("which were rebased onto it"), "{out}");
        assert_ne!(f.t.repo.status_fields()["base"], f.release);
    }
}
