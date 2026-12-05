//! One review per branch, kept separately.

mod harness;

mod sessions {
    use super::harness::{Case, files_named};
    use std::fs;

    fn set_up() -> (Case, String) {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("work on wip");
        t.repo.git(&["branch", "second", &base]);
        (t, base)
    }

    #[test]
    fn two_branches_keep_separate_reviews() {
        let (t, base) = set_up();
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "second"]);
        t.repo.write("g.txt", "other work\n");
        t.repo.commit_all("work on second");
        t.repo.curate(&["start", "--from", &base]);
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.short_status(), ["?? g.txt"]);
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "wip"]);
        t.repo.curate(&["read"]);
        assert_eq!(
            t.repo.index_tree(None),
            approved,
            "the first review was lost"
        );
    }

    #[test]
    fn list_shows_every_session_and_drop_removes_one() {
        let (t, base) = set_up();
        t.start(&base);
        let listed = t.repo.curate(&["list"]);
        assert!(listed.stdout.contains("wip"), "{}", listed.stdout);
        assert_eq!(t.repo.curate(&["drop", "wip"]).code, 0);
        assert!(!t.repo.curate(&["list"]).stdout.contains("wip"));
    }

    #[test]
    fn list_porcelain_gives_each_review_for_a_program_and_drop_takes_its_id() {
        let (t, base) = set_up();
        t.start(&base);
        t.repo.git(&["switch", "-q", "-c", "other", &base]);
        t.repo.write("g.txt", "g\n");
        t.repo.commit_all("other work");
        t.start(&base);
        let listed = t.repo.curate(&["list", "--porcelain"]).stdout;
        let rows: Vec<Vec<&str>> = listed.lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(rows.len(), 2, "{listed}");
        let other = &rows[0];
        assert_eq!(
            other[1..],
            [
                "refs/heads/other",
                "refs/heads/curate/other",
                &base,
                "refs/curate/curate%2Fother",
                "yes",
                "none"
            ]
        );
        assert_eq!(rows[1][1], "refs/heads/wip");
        assert_eq!(rows[1][5], "no");
        // By its id, whatever its branch is called now.
        t.repo.git(&["branch", "-m", "wip", "renamed"]);
        let id = rows[1][0];
        assert!(!id.is_empty());
        assert_eq!(t.repo.curate(&["drop", "--id", id]).code, 0);
        let left = t.repo.curate(&["list", "--porcelain"]).stdout;
        assert_eq!(left.lines().count(), 1, "{left}");
        assert!(left.starts_with(other[0]), "{left}");
        // Not both, and not one that isn't there.
        assert_ne!(t.repo.curate(&["drop", "--id", id]).code, 0);
        assert_ne!(t.repo.curate(&["drop", "--id", id, "other"]).code, 0);
        // None: nothing.
        t.repo.curate(&["drop", "other"]);
        assert_eq!(t.repo.curate(&["list", "--porcelain"]).stdout, "");
    }

    #[test]
    fn list_marks_the_review_you_are_in() {
        let (t, base) = set_up();
        t.start(&base);
        t.repo.git(&["switch", "-q", "-c", "other", &base]);
        t.repo.write("g.txt", "g\n");
        t.repo.commit_all("other work");
        t.start(&base);
        assert_eq!(
            t.repo.curate(&["list"]).stdout.lines().collect::<Vec<_>>(),
            ["* other -> curate/other", "  wip -> curate/wip"]
        );
    }

    /// A slash must survive into the session name and the review ref.
    ///
    /// Not `agent/foo` and `agent` together. refs/heads has the same restriction refs/curate
    /// does, so git refuses the second branch. The collision itself is pinned by
    /// GitAssumptions.
    #[test]
    fn a_branch_name_with_slashes_works() {
        let (t, base) = set_up();
        t.repo.git(&["switch", "-q", "-c", "agent/foo", &base]);
        t.repo.write("h.txt", "x\n");
        t.repo.commit_all("work");
        assert_eq!(t.repo.curate(&["start", "--from", &base]).code, 0);
        t.repo.git(&["switch", "-q", "-c", "other/bar", &base]);
        t.repo.write("i.txt", "y\n");
        t.repo.commit_all("work");
        assert_eq!(t.repo.curate(&["start", "--from", &base]).code, 0);
    }

    /// Deleting it must cost a re-stat, not the approvals.
    #[test]
    fn an_index_file_is_only_a_cache() {
        let (t, base) = set_up();
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        t.repo.curate(&["write"]);
        for stale in files_named(&t.repo.path.join(".git/curate"), |n| n == "index.review") {
            fs::remove_file(stale).unwrap();
        }
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.index_tree(None), approved);
    }
}

/// A branch with no review of its own is somewhere curate still works.
///
/// Write mode is what the README asks you to leave in, so arriving on an unrelated branch there
/// is the ordinary case, not a yank. The live index is git's own and moves with HEAD, while the
/// approved set stays parked and in the ref. HEAD is what says which review you are in, so
/// coming back picks it up again.
mod leaving_in_write_mode {
    use super::harness::Case;

    struct Fixture {
        t: Case,
        base: String,
        approved: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("work on wip");
        t.repo.git(&["branch", "unrelated", &base]);
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "unrelated"]);
        Fixture { t, base, approved }
    }

    #[test]
    fn a_branch_without_a_review_says_so_rather_than_refusing() {
        let f = set_up();
        let fields = f.t.repo.status_fields();
        assert_eq!(fields["consistent"], "yes");
        assert!(
            !fields.contains_key("clean"),
            "still claiming a review of another branch"
        );
    }

    /// The reported bug: every mode verb refused, on every branch.
    #[test]
    fn review_there_offers_a_review_instead_of_refusing() {
        let f = set_up();
        let result = f.t.repo.curate(&["read"]);
        assert!(
            !result.stderr.contains("moved it out from under"),
            "{}",
            result.stderr
        );
        assert!(
            result.stderr.contains("no review here"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn starting_a_second_review_there_needs_nothing_undone() {
        let f = set_up();
        f.t.repo.write("g.txt", "other work\n");
        f.t.repo.commit_all("work on unrelated");
        f.t.repo.curate(&["start", "--from", &f.base]).ok();
        assert_eq!(f.t.repo.curate(&["read"]).code, 0);
        assert_eq!(f.t.repo.short_status(), ["?? g.txt"]);
    }

    #[test]
    fn coming_back_finds_the_review_where_it_was() {
        let f = set_up();
        f.t.repo.git(&["switch", "-q", "wip"]);
        f.t.repo.curate(&["read"]).ok();
        assert_eq!(
            f.t.repo.index_tree(None),
            f.approved,
            "the approvals did not come back"
        );
    }
}
