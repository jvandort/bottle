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
        fn rebase(&self) {
            self.t
                .repo
                .git(&["rebase", "-q", "--onto", "release", "trunk", "feature"]);
        }
    }

    // The guess goes by what the old base was called, which is where the line left trunk: root,
    // with release above it. Which line it was rebased onto is the user's to say.
    #[test]
    fn reading_it_asks_which_base_and_takes_the_answer() {
        let f = set_up();
        f.rebase();
        let out = f.t.on_a_terminal(&["read"], &["k", "\r"]);
        assert!(
            out.contains("the review's base isn't in it any more"),
            "{out}"
        );
        assert!(out.contains("current base"), "{out}");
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
        let out = f.t.on_a_terminal(&["review", "feature"], &["k", "\r"]);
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
        // As folio brings an agent's force-push along: off a terminal, nothing asked.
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
}
